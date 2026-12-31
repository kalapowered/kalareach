// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One task for each machine. It keeps the connection while the app is in front, sends what was
//! asked, and puts what the machine says into the model.

use crate::calls::{Calls, Done, Waiting};
use crate::machines::MachineLink;
use crate::model::now;
use crate::net::{Bound, Connected, GROWN};
use crate::shared::Shared;
use crate::trouble::Trouble;
use kr_net::iroh::endpoint::{Connection, SendStream};
use kr_net::iroh::{Endpoint, EndpointId};
use kr_net::{FrameError, Frames, send};
use kr_wire::{Call, Event, Failure, Hello, Open, Why, closed};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, interval, sleep_until, timeout};

/// For each step of connecting.
pub(crate) const STEP: Duration = Duration::from_secs(8);
/// A try sends its first packets further and further apart, so one that began while the computer
/// slept can be slow to see that it woke. This long into a try, a second one starts beside it.
const SECOND: Duration = Duration::from_secs(4);
/// How long a reply may take before the connection is asked whether it still works.
const QUIET: Duration = Duration::from_secs(4);
/// More bytes than what only keeps a connection open brings in that time or in a step: two packets
/// that are filled up to find out how large one can be.
const BUSY: u64 = 3_000;
/// For how long a reply may stand behind what others get. After that nobody works on it.
const BEHIND: Duration = Duration::from_secs(60);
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
/// How long after a change of the network a connection has to reply, which is twice its round trip
/// but no less and no more than this, before a new one is dialled beside it.
const GRACE: Duration = Duration::from_millis(300);
const GRACE_LONGEST: Duration = Duration::from_secs(1);
/// How often it is looked whether another computer has answered.
const LOOK: Duration = Duration::from_millis(100);

pub(crate) enum Tell {
    Call(Waiting),
    /// Take back something the person said.
    Cancel(String),
    /// Follow a conversation that a screen now shows.
    Follow(String),
    Unfollow(String),
    /// Try to connect now.
    Hurry,
    /// The network changed, or the phone woke: the connection may no longer work.
    Moved,
    /// The machine was removed from this phone, or paired again.
    Forget,
}

#[derive(Clone)]
pub(crate) struct Remote {
    pub tell: mpsc::UnboundedSender<Tell>,
    /// The connection, while there is one, for terminals, files and ports.
    pub connection: watch::Receiver<Option<Connection>>,
    /// How this phone stands with it, as it is shown.
    pub link: watch::Sender<MachineLink>,
    /// How many tries have reached the computer and are reading its first message.
    pub answering: Arc<AtomicUsize>,
}

pub(crate) fn start(shared: Arc<Shared>, id: String) -> Option<Remote> {
    let machine: EndpointId = id.parse().ok()?;
    let (tell, inbox) = mpsc::unbounded_channel();
    let (connection, connections) = watch::channel(None);
    let link = shared.model().machine(&id).map(|record| record.link());
    let link = watch::Sender::new(link.unwrap_or(MachineLink::Connecting { since: 0 }));
    let actor = Actor {
        active: shared.active.subscribe(),
        shared: shared.clone(),
        id,
        machine,
        inbox,
        connection,
        link: link.clone(),
        calls: Calls::default(),
        hurried: false,
        changed: Instant::now(),
        answering: Arc::default(),
    };
    let answering = actor.answering.clone();
    shared.handle.spawn(actor.run());
    Some(Remote { tell, connection: connections, link, answering })
}

struct Actor {
    shared: Arc<Shared>,
    id: String,
    machine: EndpointId,
    inbox: mpsc::UnboundedReceiver<Tell>,
    connection: watch::Sender<Option<Connection>>,
    link: watch::Sender<MachineLink>,
    active: watch::Receiver<bool>,
    calls: Calls,
    /// The try before this one gave way to it.
    hurried: bool,
    /// When the network last changed.
    changed: Instant,
    answering: Arc<AtomicUsize>,
}

/// Why a connection, or a try at one, ended.
enum End {
    Forget,
    /// The app went to the back.
    Back,
    /// The network changed while the machine was being dialled.
    Restart,
    Lost,
    /// A new connection is there to take over from one that stopped replying.
    Moved(Box<Line>),
    /// The machine closed it with a code of `kr_wire::closed`.
    Closed(u32),
}

enum Told {
    Gone,
    Hurry,
    Kept,
}

/// Asked of the other computers that are connected when a connection falls silent: one that
/// answers shows that the line works.
struct Elsewhere {
    /// How much had arrived from the silent one.
    had: u64,
    /// The others, and how much had arrived from each.
    others: Vec<(Connection, u64)>,
    /// By when they have had time to answer.
    by: Instant,
}

impl Elsewhere {
    /// Nothing when no other computer is connected, or when the silent one is so far away that in
    /// the time there is a slow answer can't be told from none.
    fn ask(silent: &Connection, had: u64, shared: &Shared) -> Option<Elsewhere> {
        if grace(silent) == GRACE_LONGEST {
            return None;
        }
        let others: Vec<(Connection, u64)> = shared
            .remotes()
            .into_iter()
            .filter_map(|remote| remote.connection.borrow().clone())
            .filter(|other| other.stable_id() != silent.stable_id())
            .filter_map(|other| {
                let had = other.stats().udp_rx.datagrams;
                // Its acknowledgement is the answer: nobody has to read what is sent.
                other.send_datagram(vec![0].into()).ok()?;
                Some((other, had))
            })
            .collect();
        let by = Instant::now() + GRACE_LONGEST;
        (!others.is_empty()).then_some(Elsewhere { had, others, by })
    }

    fn still_silent(&self, silent: &Connection) -> bool {
        silent.stats().udp_rx.datagrams == self.had
    }

    fn answered(&self) -> bool {
        self.others.iter().any(|(other, had)| other.stats().udp_rx.datagrams > *had)
    }
}

/// A ping that has to be answered by then, or another connection is dialled beside this one.
struct Doubt {
    ping: u64,
    /// When that was asked.
    at: Instant,
    by: Instant,
    /// The network changed, so the endpoint may be no good any more either.
    moved: bool,
    /// What the other computers were asked when this one fell silent.
    elsewhere: Option<Elsewhere>,
}

struct Line {
    /// The one that the connection is on, kept open while the connection is used.
    endpoint: Arc<Bound>,
    connection: Connection,
    to: SendStream,
    events: Frames,
    welcome: Event,
    /// When it was dialled.
    dialled: Instant,
    /// The connection that this one takes over from.
    replaces: Option<(Arc<Bound>, Connection)>,
    /// Kept until the connection is where those who wait for it look.
    answering: Answering,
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
            let longer = |pause: Duration| (pause * 2).clamp(Duration::from_millis(250), PAUSE);
            let end = match self.dial().await {
                Ok(mut open) => loop {
                    let began = Instant::now();
                    match self.serve(open).await {
                        End::Moved(next) => open = *next,
                        end => {
                            pause = match end {
                                End::Lost if began.elapsed() < SETTLED => longer(pause),
                                _ => Duration::ZERO,
                            };
                            break end;
                        }
                    }
                },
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
                End::Lost | End::Moved(_) => {}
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
            Some(Tell::Hurry | Tell::Moved | Tell::Follow(_)) => Told::Hurry,
            Some(Tell::Unfollow(session)) => {
                self.calls.left(&session);
                Told::Kept
            }
        }
    }

    async fn dial(&mut self) -> Result<Line, End> {
        // After a change of the network it goes by a new endpoint, if none is in use.
        self.shared.net.renew_unused(self.shared.online()).await;
        let mut renewals = self.shared.net.renewals();
        let began = Instant::now();
        // Set by a change of the network that this try outlives.
        let mut doubtful = None;
        let attempt = connect(self.shared.clone(), self.machine, self.answering.clone());
        tokio::pin!(attempt);
        loop {
            let deadline = self.calls.next_deadline();
            tokio::select! {
                open = &mut attempt => {
                    self.hurried = false;
                    return open;
                }
                _ = self.active.changed() => if !*self.active.borrow() { return Err(End::Back) },
                // Another computer didn't reply, and the relay knows only the new endpoint now.
                Ok(()) = renewals.changed() => return Err(End::Restart),
                tell = self.inbox.recv() => match tell {
                    // What is being tried may be on a network that is gone. A try that has reached
                    // the computer is left to show that: it ends by itself once nothing arrives.
                    Some(Tell::Moved) => {
                        self.changed = Instant::now();
                        if self.shared.net.is_old() && self.answering.load(Ordering::SeqCst) == 0 {
                            return Err(End::Restart);
                        }
                        doubtful = Some(self.changed + GROWN);
                    }
                    tell => match self.offline(tell) {
                        Told::Gone => return Err(End::Forget),
                        // Once: on a slow link the next try needs all the time it takes.
                        // Not one that reached the computer: what has arrived would be lost.
                        Told::Hurry
                            if !self.hurried
                                && began.elapsed() > OLD_TRY
                                && self.answering.load(Ordering::SeqCst) == 0 =>
                        {
                            self.hurried = true;
                            return Err(End::Restart);
                        }
                        Told::Hurry | Told::Kept => {}
                    },
                },
                () = until(doubtful) => {
                    doubtful = None;
                    if self.shared.net.is_old()
                        && self.shared.net.off_relay()
                        && self.answering.load(Ordering::SeqCst) == 0
                    {
                        return Err(End::Restart);
                    }
                }
                () = until(deadline) => self.expire(),
            }
        }
    }

    async fn serve(&mut self, open: Line) -> End {
        let Line {
            endpoint,
            connection,
            mut to,
            mut events,
            welcome,
            dialled,
            replaces,
            answering,
        } = open;
        self.calls.lost();
        if let Event::Welcome { wire, .. } = &welcome {
            self.calls.welcomed(*wire);
        }
        self.shared.welcomed(&self.id, welcome);
        let _counted = self.shared.net.connected();
        self.set_link(MachineLink::Connected);
        self.shared.reached(&self.id, dialled);
        self.connection.send_replace(Some(connection.clone()));
        drop(answering);
        // Only now, so that what reads the old one finds the new one, with its welcome applied.
        if let Some((_endpoint, old)) = replaces {
            old.close(0u32.into(), b"");
        }
        for follow in self.shared.follows(&self.id) {
            self.calls.add(Waiting::new(follow, None, Done::Nothing));
        }
        // What waited while there was no connection may be too late by now.
        self.expire();

        let mut heard = Instant::now();
        let mut asked: Option<Instant> = None;
        // How much had come by then, and until when that counts as a sign of life.
        let (mut before, mut by) = (0, Instant::now());
        let mut arrived = 0;
        let mut beat = interval(Duration::from_secs(1));
        let mut received = (0, Instant::now());
        let mut end = None;
        // The machine moves to another relay then, and a new connection finds it there.
        let (carrier, relay) = (endpoint.clone(), connection.clone());
        let gone = kr_net::lost_relay(&carrier, &relay);
        tokio::pin!(gone);
        // Set from a change of the network, or a silence, until this connection replies.
        let mut doubt: Option<Doubt> = None;
        let mut beside: Option<Pin<Box<_>>> = None;
        // What this one says of the machine while another is dialled. The new welcome has it all,
        // and would undo what is newer than it, so this is only taken up if the dial fails.
        let mut meanwhile = Vec::new();
        let mut renewals = self.shared.net.renewals();
        // Its endpoint may have been replaced while it was dialled.
        renewals.mark_changed();
        // And the network may have changed.
        if dialled < self.changed {
            let (ping, at, sent) = self.ping(&mut to).await;
            let by = Instant::now() + grace(&connection);
            doubt = Some(Doubt { ping, at, by, moved: true, elsewhere: None });
            if !sent {
                end = Some(End::Lost);
            }
        }
        if !self.write_unsent(&mut to).await {
            end = Some(End::Lost);
        }
        while end.is_none() {
            let deadline = self.calls.next_deadline();
            let quiet = match asked {
                Some(at) => Some(at + QUIET),
                None => self.calls.waiting_since().map(|since| since.max(heard) + QUIET),
            };
            tokio::select! {
                event = events.next::<Event>() => match event {
                    Ok(Some(event))
                        if beside.is_some()
                            && !matches!(event, Event::Reply { .. } | Event::Welcome { .. }) =>
                    {
                        (heard, arrived) = (Instant::now(), 0);
                        asked = None;
                        meanwhile.push(event);
                    }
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
                        // A reply to something sent since the change: it goes both ways.
                        if let (Some(doubted), Event::Reply { id, .. }) = (&doubt, &event)
                            && *id >= doubted.ping
                        {
                            self.shared.reached(&self.id, doubted.at);
                            doubt = None;
                            // It stays, unless its endpoint has given way to another. That one has
                            // its place at the relay, so what was sent this way through the relay
                            // stays lost for half a minute or more.
                            if endpoint.number() == *renewals.borrow() {
                                beside = None;
                                meanwhile.drain(..).for_each(|event| self.hear(event));
                            } else if beside.is_none() {
                                // The dial from there failed a moment ago.
                                let (ping, by) = (u64::MAX, Instant::now());
                                let at = by;
                                doubt = Some(Doubt { ping, at, by, moved: true, elsewhere: None });
                            }
                        }
                        let reply = matches!(event, Event::Reply { .. });
                        self.hear(event);
                        // A line may have waited for that one.
                        if reply && !self.write_unsent(&mut to).await {
                            end = Some(End::Lost);
                        }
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
                        Some(Tell::Follow(session)) => {
                            let call = self.shared.follow(&self.id, session);
                            Some(Waiting::new(call, None, Done::Nothing))
                        }
                        Some(Tell::Unfollow(session)) => {
                            self.calls.left(&session);
                            Some(Waiting::new(Call::Unfollow { session }, None, Done::Nothing))
                        }
                        Some(Tell::Hurry) => None,
                        Some(Tell::Moved) => {
                            self.changed = Instant::now();
                            // A late reply to an earlier ping says nothing of this change.
                            let (ping, at, sent) = self.ping(&mut to).await;
                            let by = self.changed + grace(&connection);
                            let by = doubt.filter(|first| first.moved).map_or(by, |first| first.by);
                            doubt = Some(Doubt { ping, at, by, moved: true, elsewhere: None });
                            // As in `dial`: what is tried beside this one may be on a network that
                            // is gone. Without a reply in time the next try begins.
                            if self.shared.net.is_old()
                                && self.answering.load(Ordering::SeqCst) == 0
                                && beside.take().is_some()
                            {
                                meanwhile.drain(..).for_each(|event| self.hear(event));
                            }
                            if !sent {
                                end = Some(End::Lost);
                            }
                            None
                        }
                    };
                    if let Some(waiting) = waiting {
                        self.calls.add(waiting);
                        if !self.write_unsent(&mut to).await {
                            end = Some(End::Lost);
                        }
                    }
                }
                _ = self.active.changed() => if !*self.active.borrow() { end = Some(End::Back) },
                // No reply yet. This one stays in use, as what the machine sends may still arrive.
                () = until(doubt.as_ref().map(|doubt| doubt.by)),
                    if beside.is_none() && *self.active.borrow() =>
                {
                    let silence = doubt.as_ref().is_some_and(|doubt| !doubt.moved);
                    let asked = doubt.as_ref().and_then(|doubt| doubt.elsewhere.as_ref());
                    match asked.filter(|asked| asked.still_silent(&connection)) {
                        // The line works, and this computer has started again or is gone. A new
                        // connection's first packets go where this one's went for as long as this
                        // one stands, so it goes, and the next one looks for the computer anew.
                        Some(asked) if asked.answered() => end = Some(End::Lost),
                        // Another's answer may take longer than this one's would have.
                        Some(asked) if Instant::now() < asked.by => {
                            let by = asked.by.min(Instant::now() + LOOK);
                            if let Some(doubt) = &mut doubt {
                                doubt.by = by;
                            }
                        }
                        _ => {
                            if let Some(doubt) = &mut doubt {
                                doubt.elsewhere = None;
                            }
                            if silence {
                                self.shared.net.silent();
                            }
                            self.shared.net.renew().await;
                            beside = Some(Box::pin(connect(
                                self.shared.clone(),
                                self.machine,
                                self.answering.clone(),
                            )));
                        }
                    }
                }
                // The endpoint was replaced, here or for another machine. The relay knows only the
                // newest one, so this connection goes over to it too.
                renewed = renewals.changed(), if *self.active.borrow() => {
                    if renewed.is_ok() && *renewals.borrow_and_update() != endpoint.number() {
                        beside = Some(Box::pin(connect(
                            self.shared.clone(),
                            self.machine,
                            self.answering.clone(),
                        )));
                    }
                }
                open = async { beside.as_mut().expect("being dialled").await },
                    if beside.is_some() =>
                {
                    beside = None;
                    match open {
                        Ok(next) => end = Some(End::Moved(Box::new(next))),
                        // The computer doesn't have this phone any more. It may say so here only,
                        // as the connection in use can be dead by now, and it says so once.
                        Err(End::Closed(closed::NOT_PAIRED)) => {
                            end = Some(End::Closed(closed::NOT_PAIRED));
                        }
                        // Neither gets through yet.
                        Err(_) => {
                            meanwhile.drain(..).for_each(|event| self.hear(event));
                            let again = Instant::now() + PAUSE;
                            if let Some(doubt) = &mut doubt {
                                doubt.by = again;
                            } else if endpoint.number() != *renewals.borrow() {
                                let (ping, moved) = (u64::MAX, true);
                                doubt = Some(Doubt { ping, at: again, by: again, moved, elsewhere: None });
                            }
                        }
                    }
                }
                () = until(deadline) => self.expire(),
                // The relay is gone. A dial under way beside this one finds the other by itself.
                _ = &mut gone, if beside.is_none() => end = Some(End::Lost),
                _ = beat.tick() => {
                    let datagrams = connection.stats().udp_rx.datagrams;
                    if datagrams != received.0 {
                        received = (datagrams, Instant::now());
                    } else if self.calls.waiting_since().is_none()
                        && received.1.elapsed() >= SILENT
                    {
                        // From here a late reply has another connection dialled beside this one, or
                        // ends this one when another computer answers meanwhile. So a silence of
                        // about eight seconds moves to a new connection, and what the web door
                        // carries over this one is cut.
                        let (ping, at, sent) = self.ping(&mut to).await;
                        if doubt.is_none() {
                            let by = Instant::now() + grace(&connection);
                            let elsewhere = Elsewhere::ask(&connection, received.0, &self.shared);
                            doubt = Some(Doubt { ping, at, by, moved: false, elsewhere });
                        }
                        if !sent {
                            end = Some(End::Lost);
                        }
                    }
                }
                // After a change of the network, a dial beside this one gets the time it needs
                // before this one is given up.
                () = until(quiet),
                    if beside.is_none() || doubt.as_ref().is_some_and(|doubt| !doubt.moved) =>
                {
                    // A long reply that is still on its way is a sign of life too.
                    if events.arrived() != arrived {
                        arrived = events.arrived();
                        heard = Instant::now();
                        asked = None;
                    } else if asked.is_some()
                        && (bytes_in(&connection) <= before + BUSY || Instant::now() >= by)
                    {
                        end = Some(End::Lost);
                    } else if asked.is_some() {
                        // The reply stands behind what the terminals get.
                        (asked, before) = (Some(Instant::now()), bytes_in(&connection));
                    } else {
                        (asked, before) = (Some(Instant::now()), bytes_in(&connection));
                        by = Instant::now() + BEHIND;
                        let (ping, at, sent) = self.ping(&mut to).await;
                        // While anything arrives, the computer is there and only slow.
                        if received.1.elapsed() + PAUSE >= QUIET {
                            let by = Instant::now() + grace(&connection);
                            // Only the longer silence asks the others: a call is under way here,
                            // and a transfer starts again from nothing on a new connection.
                            doubt.get_or_insert(Doubt { ping, at, by, moved: false, elsewhere: None });
                        }
                        if !sent {
                            end = Some(End::Lost);
                        }
                    }
                }
            }
        }

        let end = end.unwrap_or(End::Lost);
        if let End::Moved(mut next) = end {
            next.replaces = Some((endpoint, connection));
            return End::Moved(next);
        }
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

    /// Asks the machine whether the connection still works: the number of the question, when that
    /// was, and whether it could be asked at all.
    async fn ping(&mut self, to: &mut SendStream) -> (u64, Instant, bool) {
        let (id, at) =
            (self.calls.add(Waiting::new(Call::Ping, None, Done::Nothing)), Instant::now());
        (id, at, self.write(to, id).await)
    }

    async fn write_unsent(&mut self, to: &mut SendStream) -> bool {
        for id in self.calls.unsent() {
            if !self.write(to, id).await {
                return false;
            }
        }
        true
    }

    async fn write(&mut self, to: &mut SendStream, id: u64) -> bool {
        if let Some((said, key)) = self.calls.said(id) {
            match self.shared.going(&said, &key) {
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
                    let _ = answer.send(Err(Trouble::no_answer(&name, sent)));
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
        self.shared.set_link(&self.id, link, &self.link);
    }
}

/// How long this connection has to reply after a change of the network.
fn grace(connection: &Connection) -> Duration {
    let round = connection.paths().iter().find(|path| path.is_selected()).map(|path| path.rtt());
    (round.unwrap_or_default() * 2).clamp(GRACE, GRACE_LONGEST)
}

/// Sleeps until then, or for ever.
async fn until(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// The next message, waited for as long as more of it arrives, or nothing once no more does. The
/// first one holds all that the computer has: on a slow line it takes longer than any step, and a
/// line on which bytes still arrive isn't a dead one.
pub(crate) async fn arriving(events: &mut Frames) -> Option<Event> {
    loop {
        let arrived = events.arrived();
        match timeout(STEP, events.next::<Event>()).await {
            Ok(next) => return next.ok().flatten(),
            Err(_) if events.arrived() > arrived => {}
            Err(_) => return None,
        }
    }
}

/// What a piece of work on this connection comes to, waited for as long as the connection is busy: on
/// a slow line an answer stands behind all that was sent before it, and to ask again would only have
/// that sent twice. Nothing once a step has passed without it, or a minute of what others get.
pub(crate) async fn unless_idle<T>(
    connection: &Connection,
    work: impl Future<Output = Option<T>>,
) -> Option<T> {
    tokio::pin!(work);
    let by = Instant::now() + BEHIND;
    loop {
        let before = bytes_in(connection);
        match timeout(STEP, &mut work).await {
            Ok(done) => return done,
            Err(_) if bytes_in(connection) > before + BUSY && Instant::now() < by => {}
            Err(_) => return None,
        }
    }
}

fn bytes_in(connection: &Connection) -> u64 {
    connection.stats().udp_rx.bytes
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

/// One more try that has reached the computer, for as long as this lives. It counts as a
/// connection in use too, so that the dial of another computer doesn't throw its endpoint away.
struct Answering {
    count: Arc<AtomicUsize>,
    _line: Connected,
}

impl Answering {
    fn new(count: Arc<AtomicUsize>, line: Connected) -> Answering {
        count.fetch_add(1, Ordering::SeqCst);
        Answering { count, _line: line }
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn connect(
    shared: Arc<Shared>,
    machine: EndpointId,
    answering: Arc<AtomicUsize>,
) -> Result<Line, End> {
    let dialled = Instant::now();
    let endpoint = shared.net.endpoint().await.map_err(|_| End::Lost)?;
    let connection = reach(&endpoint, machine).await.ok_or(End::Lost)?;
    let answering = Answering::new(answering, shared.net.connected());
    let hello = Hello {
        wire: kr_wire::WIRE,
        app: shared.setup.version.clone(),
        name: shared.setup.phone.clone(),
        system: shared.setup.system.clone(),
    };
    let control = async {
        let opened = async {
            let (mut to, from) = connection.open_bi().await.ok()?;
            send(&mut to, &Open::Control { hello }).await.ok()?;
            Some((to, Frames::new(from)))
        };
        let (to, mut events) = timeout(STEP, opened).await.ok()??;
        let welcome = arriving(&mut events).await?;
        matches!(welcome, Event::Welcome { .. }).then_some((to, events, welcome))
    };
    match control.await {
        Some((to, events, welcome)) => {
            let replaces = None;
            Ok(Line { endpoint, connection, to, events, welcome, dialled, replaces, answering })
        }
        None => {
            // A machine that won't have this phone closes with a reason.
            let reason = timeout(Duration::from_secs(1), connection.closed()).await.ok();
            let code = reason.as_ref().and_then(kr_net::closed_with);
            connection.close(0u32.into(), b"");
            Err(code.map_or(End::Lost, End::Closed))
        }
    }
}
