// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One task for each machine. It keeps the connection while the app is in front, sends what was
//! asked, and puts what the machine says into the model.

use crate::calls::{Calls, Done, Waiting};
use crate::machines::MachineLink;
use crate::model::now;
use crate::shared::Shared;
use crate::trouble::Trouble;
use kr_net::iroh::endpoint::{Connection, SendStream};
use kr_net::iroh::{Endpoint, EndpointId};
use kr_net::{FrameError, Frames, send};
use kr_wire::{Call, Event, Failure, Hello, Open, Why, closed};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, interval, sleep_until, timeout};

/// For each step of connecting.
const STEP: Duration = Duration::from_secs(8);
/// A try sends its first packets further and further apart, so one that began while the computer
/// slept can be slow to see that it woke. This long into a try, a second one starts beside it.
const SECOND: Duration = Duration::from_secs(4);
/// How long a reply may take before the connection is asked whether it still works.
const QUIET: Duration = Duration::from_secs(4);
/// The longest pause between two tries, short enough that a computer which woke up is there again
/// in a moment. There are tries only while the app is in front.
const PAUSE: Duration = Duration::from_secs(1);
/// A connection that breaks sooner than this counts as a try that failed.
const SETTLED: Duration = Duration::from_secs(5);
/// A try this old gives way to a new one when there is something to send.
const OLD_TRY: Duration = Duration::from_secs(2);
/// The connection is kept open with a packet that the computer answers, so something arrives at
/// least this often. After this long with nothing at all, the computer is asked whether it is still
/// there: one that went to sleep says no goodbye, and the connection would look fine for half a
/// minute more.
const SILENT: Duration = kr_net::KEEP_ALIVE.saturating_add(Duration::from_secs(2));

pub(crate) enum Tell {
    Call(Waiting),
    /// Take back something the person said.
    Cancel(String),
    /// Does the connection still work? True when the machine replies.
    Probe(oneshot::Sender<bool>),
    /// Follow a conversation that a screen now shows.
    Follow(String),
    Unfollow(String),
    /// Try to connect now.
    Hurry,
    /// The connection says nothing any more: make a new one.
    Stale,
    /// The machine was removed from this phone, or paired again.
    Forget,
}

#[derive(Clone)]
pub(crate) struct Remote {
    pub tell: mpsc::UnboundedSender<Tell>,
    /// The connection, while there is one, for terminals, files and ports.
    pub connection: watch::Receiver<Option<Connection>>,
    pub link: watch::Receiver<MachineLink>,
}

pub(crate) fn start(shared: Arc<Shared>, id: String) -> Option<Remote> {
    let machine: EndpointId = id.parse().ok()?;
    let (tell, inbox) = mpsc::unbounded_channel();
    let (connection, connections) = watch::channel(None);
    let (link, links) = watch::channel(MachineLink::Connecting { since: 0 });
    let actor = Actor {
        active: shared.active.subscribe(),
        generation: shared.net.generations(),
        shared: shared.clone(),
        id,
        machine,
        inbox,
        connection,
        link,
        calls: Calls::default(),
        hurried: false,
    };
    shared.handle.spawn(actor.run());
    Some(Remote { tell, connection: connections, link: links })
}

struct Actor {
    shared: Arc<Shared>,
    id: String,
    machine: EndpointId,
    inbox: mpsc::UnboundedReceiver<Tell>,
    connection: watch::Sender<Option<Connection>>,
    link: watch::Sender<MachineLink>,
    active: watch::Receiver<bool>,
    generation: watch::Receiver<u64>,
    calls: Calls,
    /// The try before this one gave way to it.
    hurried: bool,
}

/// Why a connection, or a try at one, ended.
enum End {
    Forget,
    /// The app went to the back.
    Back,
    /// The network changed.
    Restart,
    Lost,
    /// The machine closed it with a code of `kr_wire::closed`.
    Closed(u32),
}

enum Told {
    Gone,
    Hurry,
    Kept,
}

struct Line {
    /// The one that the connection is on.
    endpoint: Endpoint,
    connection: Connection,
    to: SendStream,
    events: Frames,
    welcome: Event,
}

impl Actor {
    async fn run(mut self) {
        let mut pause = Duration::ZERO;
        loop {
            while !*self.active.borrow_and_update() {
                let deadline = self.calls.next_deadline();
                tokio::select! {
                    changed = self.active.changed() => if changed.is_err() { return },
                    tell = self.inbox.recv() => if let Told::Gone = self.offline(tell) { return },
                    () = until(deadline) => self.expire(),
                }
                pause = Duration::ZERO;
            }
            if !pause.is_zero() && !self.pause(pause).await {
                return;
            }
            // The app may have gone to the back during the pause.
            if !*self.active.borrow() {
                continue;
            }
            self.generation.mark_unchanged();
            let longer = |pause: Duration| (pause * 2).clamp(Duration::from_millis(250), PAUSE);
            let end = match self.dial().await {
                Ok(open) => {
                    let began = Instant::now();
                    let end = self.serve(open).await;
                    pause = match end {
                        End::Lost if began.elapsed() < SETTLED => longer(pause),
                        _ => Duration::ZERO,
                    };
                    end
                }
                Err(end) => {
                    if matches!(end, End::Lost) {
                        pause = longer(pause);
                        self.set_link(MachineLink::Away { since: self.seen() });
                    }
                    end
                }
            };
            match end {
                End::Forget => return,
                End::Back | End::Restart => {
                    pause = Duration::ZERO;
                    self.set_link(MachineLink::Connecting { since: self.seen() });
                }
                End::Lost => {}
                End::Closed(closed::NOT_PAIRED) => return self.removed().await,
                End::Closed(closed::APP_TOO_OLD) => {
                    pause = Duration::from_secs(60);
                    self.set_link(MachineLink::UpdateApp);
                }
                // It updates itself or stops.
                End::Closed(_) => pause = Duration::from_secs(1),
            }
        }
    }

    /// Waits out a pause. False when the task has to end.
    async fn pause(&mut self, pause: Duration) -> bool {
        let over = Instant::now() + pause;
        loop {
            let deadline = self.calls.next_deadline();
            tokio::select! {
                () = sleep_until(over) => return true,
                _ = self.generation.changed() => return true,
                _ = self.active.changed() => return true,
                tell = self.inbox.recv() => match self.offline(tell) {
                    Told::Gone => return false,
                    Told::Hurry => return true,
                    Told::Kept => {}
                },
                () = until(deadline) => self.expire(),
            }
        }
    }

    /// What to do with a message while there is no connection.
    fn offline(&mut self, tell: Option<Tell>) -> Told {
        match tell {
            None | Some(Tell::Forget) => {
                self.fail_all(Trouble::stopped);
                Told::Gone
            }
            Some(Tell::Call(waiting)) => {
                self.calls.add(waiting);
                Told::Hurry
            }
            Some(Tell::Cancel(sending)) => {
                self.calls.cancel(&sending);
                Told::Kept
            }
            Some(Tell::Probe(answer)) => {
                let _ = answer.send(false);
                Told::Kept
            }
            Some(Tell::Hurry | Tell::Follow(_)) => Told::Hurry,
            Some(Tell::Unfollow(_) | Tell::Stale) => Told::Kept,
        }
    }

    async fn dial(&mut self) -> Result<Line, End> {
        let began = Instant::now();
        let attempt = connect(self.shared.clone(), self.machine);
        tokio::pin!(attempt);
        loop {
            let deadline = self.calls.next_deadline();
            tokio::select! {
                open = &mut attempt => {
                    self.hurried = false;
                    return open;
                }
                _ = self.generation.changed() => return Err(End::Restart),
                _ = self.active.changed() => if !*self.active.borrow() { return Err(End::Back) },
                tell = self.inbox.recv() => match self.offline(tell) {
                    Told::Gone => return Err(End::Forget),
                    // Once: on a slow link the next try needs all the time it takes.
                    Told::Hurry if !self.hurried && began.elapsed() > OLD_TRY => {
                        self.hurried = true;
                        return Err(End::Restart);
                    }
                    Told::Hurry | Told::Kept => {}
                },
                () = until(deadline) => self.expire(),
            }
        }
    }

    async fn serve(&mut self, open: Line) -> End {
        let Line { endpoint, connection, mut to, mut events, welcome } = open;
        self.calls.lost();
        self.shared.welcomed(&self.id, welcome);
        self.set_link(MachineLink::Connected);
        self.connection.send_replace(Some(connection.clone()));
        for follow in self.shared.follows(&self.id) {
            self.calls.add(Waiting::new(follow, None, Done::Nothing));
        }
        // What waited while there was no connection may be too late by now.
        self.expire();

        let mut heard = Instant::now();
        let mut asked: Option<Instant> = None;
        let mut arrived = 0;
        let mut beat = interval(Duration::from_secs(1));
        let mut received = (0, Instant::now());
        let mut end = None;
        // The machine moves to another relay then, and a new connection finds it there.
        let relay = connection.clone();
        let gone = kr_net::lost_relay(&endpoint, &relay);
        tokio::pin!(gone);
        for id in self.calls.unsent() {
            if !self.write(&mut to, id).await {
                end = Some(End::Lost);
                break;
            }
        }
        while end.is_none() {
            let deadline = self.calls.next_deadline();
            let quiet = match asked {
                Some(at) => Some(at + QUIET),
                None => self.calls.waiting_since().map(|since| since.max(heard) + QUIET),
            };
            tokio::select! {
                event = events.next::<Event>() => match event {
                    // The machine lost track of what it had told us: it starts over.
                    Ok(Some(welcome @ Event::Welcome { .. })) => {
                        (heard, arrived) = (Instant::now(), 0);
                        if !self.welcomed_again(&mut to, welcome).await {
                            end = Some(End::Lost);
                        }
                    }
                    Ok(Some(event)) => {
                        (heard, arrived) = (Instant::now(), 0);
                        asked = None;
                        self.hear(event);
                    }
                    // A message that can't be read is skipped, as one of a later kind is.
                    Err(FrameError::Bad) => (heard, arrived) = (Instant::now(), 0),
                    _ => end = Some(End::Lost),
                },
                tell = self.inbox.recv() => {
                    let waiting = match tell {
                        None | Some(Tell::Forget) => {
                            end = Some(End::Forget);
                            None
                        }
                        Some(Tell::Call(waiting)) => Some(waiting),
                        Some(Tell::Cancel(sending)) => {
                            self.calls.cancel(&sending);
                            None
                        }
                        Some(Tell::Probe(answer)) => {
                            Some(Waiting::new(Call::Ping, None, Done::Probe(answer)))
                        }
                        Some(Tell::Follow(session)) => {
                            let call = self.shared.follow(&self.id, session);
                            Some(Waiting::new(call, None, Done::Nothing))
                        }
                        Some(Tell::Unfollow(session)) => {
                            Some(Waiting::new(Call::Unfollow { session }, None, Done::Nothing))
                        }
                        Some(Tell::Hurry) => None,
                        Some(Tell::Stale) => {
                            end = Some(End::Restart);
                            None
                        }
                    };
                    if let Some(waiting) = waiting {
                        let id = self.calls.add(waiting);
                        if !self.write(&mut to, id).await {
                            end = Some(End::Lost);
                        }
                    }
                }
                _ = self.active.changed() => if !*self.active.borrow() { end = Some(End::Back) },
                _ = self.generation.changed() => end = Some(End::Restart),
                () = until(deadline) => self.expire(),
                _ = &mut gone => end = Some(End::Lost),
                _ = beat.tick() => {
                    let datagrams = connection.stats().udp_rx.datagrams;
                    if datagrams != received.0 {
                        received = (datagrams, Instant::now());
                    } else if self.calls.waiting_since().is_none()
                        && received.1.elapsed() >= SILENT
                        // From here the rule for a late reply takes over, which asks once more
                        // before it gives up: a network that is gone for ten seconds drops nothing.
                        && !self.ping(&mut to).await
                    {
                        end = Some(End::Lost);
                    }
                }
                () = until(quiet) => {
                    // A long reply that is still on its way is a sign of life too.
                    if events.arrived() != arrived {
                        arrived = events.arrived();
                        heard = Instant::now();
                        asked = None;
                    } else if asked.is_some() {
                        end = Some(End::Lost);
                    } else {
                        asked = Some(Instant::now());
                        if !self.ping(&mut to).await {
                            end = Some(End::Lost);
                        }
                    }
                }
            }
        }

        let end = end.unwrap_or(End::Lost);
        self.connection.send_replace(None);
        self.calls.lost();
        if matches!(end, End::Forget) {
            connection.close(0u32.into(), b"");
            return end;
        }
        self.set_link(MachineLink::Connecting { since: now() });
        if let Some(code) = connection.close_reason().as_ref().and_then(kr_net::closed_with) {
            return End::Closed(code);
        }
        connection.close(0u32.into(), b"");
        end
    }

    /// Takes a second welcome, and asks again for the conversations that are on screen.
    async fn welcomed_again(&mut self, to: &mut SendStream, welcome: Event) -> bool {
        self.shared.welcomed(&self.id, welcome);
        for call in self.shared.follows(&self.id) {
            let id = self.calls.add(Waiting::new(call, None, Done::Nothing));
            if !self.write(to, id).await {
                return false;
            }
        }
        true
    }

    /// Asks the machine whether the connection still works. False if it can't even be asked.
    async fn ping(&mut self, to: &mut SendStream) -> bool {
        let id = self.calls.add(Waiting::new(Call::Ping, None, Done::Nothing));
        self.write(to, id).await
    }

    async fn write(&mut self, to: &mut SendStream, id: u64) -> bool {
        if let Some(said) = self.calls.said(id) {
            match self.shared.going(&said) {
                Some(until) => self.calls.until(id, until),
                None => self.calls.drop_call(id),
            }
        }
        match self.calls.request(id) {
            // A machine that takes nothing for this long is gone.
            Some(request) => matches!(timeout(STEP, send(to, &request)).await, Ok(Ok(()))),
            None => true,
        }
    }

    fn hear(&mut self, event: Event) {
        match event {
            Event::Reply { id, got } => {
                if let Some(waiting) = self.calls.answered(id) {
                    self.shared.replied(&self.id, waiting, got);
                }
            }
            event => self.shared.heard(&self.id, event),
        }
    }

    fn expire(&mut self) {
        for (waiting, sent) in self.calls.expired() {
            match waiting.done {
                Done::Reply(answer) => {
                    let name = self.shared.model().name_of(&self.id);
                    let trouble = if sent {
                        Trouble::NoAnswer {
                            text: format!("{name} didn't answer. It may still have done it."),
                        }
                    } else {
                        Trouble::unreachable(&name)
                    };
                    let _ = answer.send(Err(trouble));
                }
                Done::Say(said) => self.shared.gave_up(&said),
                _ => {}
            }
        }
    }

    fn fail_all(&mut self, trouble: impl Fn() -> Trouble) {
        for waiting in self.calls.drain() {
            if let Done::Reply(answer) = waiting.done {
                let _ = answer.send(Err(trouble()));
            }
        }
    }

    /// The machine doesn't know this phone any more. Nothing gets done there from now on.
    async fn removed(mut self) {
        self.set_link(MachineLink::Removed);
        self.shared.removed_there(&self.id);
        let name = self.shared.model().name_of(&self.id);
        let not_paired = || Trouble::not_paired(&name);
        for waiting in self.calls.drain() {
            self.refuse(waiting, &not_paired);
        }
        while let Some(tell) = self.inbox.recv().await {
            match tell {
                Tell::Call(waiting) => self.refuse(waiting, &not_paired),
                Tell::Probe(answer) => {
                    let _ = answer.send(false);
                }
                Tell::Forget => return,
                _ => {}
            }
        }
    }

    /// Nothing gets done on a machine that doesn't know this phone.
    fn refuse(&self, waiting: Waiting, why: &impl Fn() -> Trouble) {
        match waiting.done {
            Done::Reply(answer) => {
                let _ = answer.send(Err(why()));
            }
            Done::Say(said) => {
                let failure = Failure { why: Why::Gone, text: why().to_string() };
                self.shared.failed(&said, failure);
            }
            _ => {}
        }
    }

    fn seen(&self) -> u64 {
        self.shared.model().machine(&self.id).map_or(0, |record| record.seen)
    }

    fn set_link(&self, link: MachineLink) {
        self.link.send_replace(link.clone());
        self.shared.set_link(&self.id, link);
    }
}

/// Sleeps until then, or for ever.
async fn until(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// A connection to the machine. The first try keeps its full time for a slow network.
async fn reach(endpoint: &Endpoint, machine: EndpointId) -> Option<Connection> {
    let knock = || endpoint.connect(kr_net::address(machine), kr_wire::ALPN);
    let first = knock();
    tokio::pin!(first);
    if let Ok(done) = timeout(SECOND, &mut first).await {
        return done.ok();
    }
    let both = async {
        tokio::select! {
            Ok(connection) = &mut first => Some(connection),
            Ok(connection) = knock() => Some(connection),
            else => None,
        }
    };
    timeout(STEP - SECOND, both).await.ok().flatten()
}

async fn connect(shared: Arc<Shared>, machine: EndpointId) -> Result<Line, End> {
    let endpoint = shared.net.endpoint().await.map_err(|_| End::Lost)?;
    let connection = reach(&endpoint, machine).await.ok_or(End::Lost)?;
    let hello = Hello {
        wire: kr_wire::WIRE,
        app: shared.setup.version.clone(),
        name: shared.setup.phone.clone(),
        system: shared.setup.system.clone(),
    };
    let control = async {
        let (mut to, from) = connection.open_bi().await.ok()?;
        send(&mut to, &Open::Control { hello }).await.ok()?;
        let mut events = Frames::new(from);
        let welcome = events.next::<Event>().await.ok()??;
        matches!(welcome, Event::Welcome { .. }).then_some((to, events, welcome))
    };
    match timeout(STEP, control).await {
        Ok(Some((to, events, welcome))) => Ok(Line { endpoint, connection, to, events, welcome }),
        _ => {
            // A machine that won't have this phone closes with a reason.
            let reason = timeout(Duration::from_secs(1), connection.closed()).await.ok();
            let code = reason.as_ref().and_then(kr_net::closed_with);
            connection.close(0u32.into(), b"");
            Err(code.map_or(End::Lost, End::Closed))
        }
    }
}
