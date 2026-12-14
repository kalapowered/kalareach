//! The raw terminal view: its own link to its session, and the screen it draws.
//!
//! A raw terminal view is a projected attachment of the session it shows. The control daemon on this
//! machine carries none of an attachment's methods, so each view opens a link of its own to the
//! session's worker, the way `kr attach` does: it reads the worker's descriptor from the host's
//! runtime directory, has the worker prove it holds the descriptor's key, and only then attaches.
//!
//! The screen is held here, by the client library's projection, and the page is sent the part of it
//! the view shows, as cells, on the view's own channel. The page never receives a protocol event and
//! never writes a host byte into its renderer, so nothing a session printed can make the page's
//! terminal answer a query.
//!
//! | Module | What it holds |
//! | --- | --- |
//! | [`self`] | The views each page holds open, and the rule that ends them when the page loads again |
//! | [`screen`] | The shape the page draws: a view's state, its screen, lines and pieces |
//! | `view` | One view's task: the link, the attachment, the projection and the reports |
//! | `window` | Where a view's window is, the moves the page makes and the reports they owe |
//! | `input` | Control of the program, and the wheel turns, keys, text and pastes the view writes to it |
//! | `keys` | The keys the page names, and the encoding the view spells them in |

mod anchor;
mod input;
mod keys;
pub mod screen;
mod view;
mod window;
mod wire;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use kr_ipc::paths::EnvironmentPaths;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::SessionId;
use kr_protocol::root::ShellLaunchResult;
use kr_protocol::session::Dimensions;

use crate::launch::{LaunchSurfaceAnswer, Press};

pub use anchor::{Anchor, Note};
pub use input::{Input, Refused};
pub use screen::TerminalViewState;
pub use window::Move;

/// What a launch surface read or a launch says when the view it was for has ended, or was never
/// open.
const VIEW_ENDED: &str = "This view has ended.";

/// Where the host's session descriptors are, found when a view opens.
///
/// A function rather than a path, because the host on this machine can be started after the
/// application: each open looks again.
pub type Locate = Arc<dyn Fn() -> Result<EnvironmentPaths, String> + Send + Sync>;

/// Where one view's states go: the page's channel for it.
pub type Publish = Arc<dyn Fn(TerminalViewState) + Send + Sync>;

/// What a view of a paired host's session is opened with.
pub struct Paired {
    /// The host and the device it is reached as.
    pub dial: crate::standing::Dial,
    /// The share the screen runs under, or none for the pairing.
    pub grant: Option<kr_protocol::ids::GrantId>,
    /// Runs when the view ends because its own connection went, and for no other reason.
    pub on_lost: Box<dyn FnOnce() + Send>,
}

/// Where a view's session is reached from, owned by the view's task.
enum Source {
    Local(Locate),
    Paired(
        Box<crate::standing::Dial>,
        Option<kr_protocol::ids::GrantId>,
    ),
}

/// One view whose task is running, as the registry holds it.
///
/// A view is held until its task has ended, whether or not it has been told to close, so every
/// close can wait for the same end.
struct Held {
    /// The label of the web view whose page opened it.
    page: String,
    /// How the page's commands reach the view's task.
    commands: tokio::sync::mpsc::UnboundedSender<view::Command>,
    control: Arc<Mutex<Requested>>,
    /// Becomes true once the view's task has ended.
    ended: tokio::sync::watch::Receiver<bool>,
}

// Admission and the first writer poll can run on different threads.
#[derive(Debug, Default)]
struct Requested {
    number: u64,
    /// A restore cannot start or settle ahead of a return the page has already submitted.
    live: u64,
    end: Option<view::Cause>,
    changed: Arc<tokio::sync::Notify>,
    contact: Option<crate::launch::contact::Contact>,
    cancelled_through: u64,
    latest: Option<crate::launch::Shortcut>,
    #[cfg(all(test, feature = "testing"))]
    at_mark: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
}

struct Changes {
    paused: tokio::sync::watch::Receiver<()>,
    control: Arc<tokio::sync::Notify>,
    contact: Option<crate::launch::contact::Contact>,
}

impl Changes {
    async fn wait(&mut self) {
        tokio::select! {
            _ = self.paused.changed() => {},
            () = self.control.notified() => {},
            () = async {
                if let Some(contact)=&mut self.contact {
                    contact.changed().await;
                }
            }, if self.contact.is_some() => {},
        }
    }
}

impl Requested {
    fn changes(&self) -> Changes {
        Changes {
            paused: crate::launch::pauses(),
            control: Arc::clone(&self.changed),
            contact: self
                .contact
                .as_ref()
                .map(crate::launch::contact::Contact::observe),
        }
    }

    fn during<T>(&self, guard: crate::launch::Shortcut, run: impl FnOnce(bool) -> T) -> T {
        if self.superseded(guard) || self.end.is_some() {
            return run(false);
        }
        match &self.contact {
            Some(contact) => contact.during(|current| run(current == Some(guard.contact))),
            None => run(guard.contact == kr_protocol::scalars::Uuid::NIL),
        }
    }

    fn superseded(&self, guard: crate::launch::Shortcut) -> bool {
        self.cancelled_through >= guard.number
            || self
                .latest
                .is_some_and(|last| last.number >= guard.number && last != guard)
    }

    fn admit(&mut self, command: &view::Command) -> bool {
        if self.end.is_some() {
            return false;
        }
        let shortcut = match command {
            view::Command::Input(Input::Take { shortcut, .. }, _) => *shortcut,
            view::Command::Launch(press, _) => press.shortcut.map(|(guard, _)| guard),
            _ => None,
        };
        if let Some(guard) = shortcut
            && self.latest.is_none_or(|last| last.number < guard.number)
        {
            self.latest = Some(guard);
        }
        match command {
            view::Command::Move(Move::Live { number }) => self.live = self.live.max(*number),
            view::Command::Input(Input::Take { number, .. } | Input::Release { number }, _) => {
                self.number = self.number.max(*number);
            }
            view::Command::Close => {
                self.end = Some(view::Cause::Closed);
                #[cfg(all(test, feature = "testing"))]
                if let Some((reached, proceed)) = self.at_mark.take() {
                    reached.send(()).expect("the reload observer is waiting");
                    proceed
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .expect("the observer let the reload proceed");
                }
            }
            view::Command::Lose => self.end = Some(view::Cause::Lost),
            _ => {}
        }
        true
    }
}

impl Held {
    fn requested(&self) -> std::sync::MutexGuard<'_, Requested> {
        self.control.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, command: view::Command) -> bool {
        let (wake, sent) = {
            let mut request = self.requested();
            let number = request.number;
            let prior = request.latest;
            if !request.admit(&command) {
                return false;
            }
            let wake =
                (prior != request.latest || number != request.number || request.end.is_some())
                    .then(|| Arc::clone(&request.changed));
            // The actor must find the command in its queue as soon as it sees the mark.
            (wake, self.commands.send(command))
        };
        // A change of control must also wake a blocked guarded write.
        if let Some(changed) = wake {
            changed.notify_one();
        }
        sent.is_ok()
    }
}

fn notify_loss(cause: view::Cause, on_lost: Option<Box<dyn FnOnce() + Send>>) {
    if cause == view::Cause::Lost
        && let Some(on_lost) = on_lost
    {
        on_lost();
    }
}

/// The raw terminal views this application holds open.
pub struct TerminalViews {
    locate: Locate,
    held: Arc<Mutex<BTreeMap<u64, Arc<Held>>>>,
    next: AtomicU64,
}

impl TerminalViews {
    /// The views of the host on this machine, whose descriptors are found the way the local
    /// connection finds its control daemon.
    #[must_use]
    pub fn local() -> Self {
        Self::with(Arc::new(crate::worker::this_machine))
    }

    /// The views of the host whose environment `paths` names.
    #[must_use]
    pub fn at(paths: EnvironmentPaths) -> Self {
        Self::with(Arc::new(move || Ok(paths.clone())))
    }

    fn with(locate: Locate) -> Self {
        Self {
            locate,
            held: Arc::default(),
            next: AtomicU64::new(1),
        }
    }

    /// Opens a view of `session_id` for the page `page`, `dimensions` in size, whose states go to
    /// `publish`, and returns its handle at once: everything after this arrives on `publish`. With
    /// an `anchor` the view asks the host for that place before it shows anything.
    pub fn open(
        &self,
        page: &str,
        session_id: SessionId,
        dimensions: Dimensions,
        anchor: Option<Anchor>,
        publish: Publish,
    ) -> String {
        self.start(
            page,
            Source::Local(Arc::clone(&self.locate)),
            session_id,
            dimensions,
            anchor,
            publish,
            None,
        )
    }

    /// Opens a view of `session_id` of a host this device is paired with, on a connection of its
    /// own opened under `grant` (the pairing when none), for the page `page`.
    ///
    /// `on_lost` runs when the view ends because its own connection went, and for that reason
    /// alone: not when the page closed it, and not when the session or the host ended or refused
    /// it, which the page was told.
    pub fn open_paired(
        &self,
        page: &str,
        paired: Paired,
        session_id: SessionId,
        dimensions: Dimensions,
        anchor: Option<Anchor>,
        publish: Publish,
    ) -> String {
        self.start(
            page,
            Source::Paired(Box::new(paired.dial), paired.grant),
            session_id,
            dimensions,
            anchor,
            publish,
            Some(paired.on_lost),
        )
    }

    #[allow(clippy::too_many_arguments)] // The open's own parts: the page, the reach, the size, the place.
    fn start(
        &self,
        page: &str,
        source: Source,
        session_id: SessionId,
        dimensions: Dimensions,
        anchor: Option<Anchor>,
        publish: Publish,
        on_lost: Option<Box<dyn FnOnce() + Send>>,
    ) -> String {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
        let (ending, ended) = tokio::sync::watch::channel(false);
        let control = Arc::new(Mutex::new(Requested::default()));
        // Held before the task starts, so a close that arrives at once finds it.
        self.lock().insert(
            id,
            Arc::new(Held {
                page: page.to_owned(),
                control: Arc::clone(&control),
                commands,
                ended,
            }),
        );
        let held = Arc::clone(&self.held);
        tauri::async_runtime::spawn(async move {
            let reach = match &source {
                Source::Local(locate) => view::Reach::Local(locate),
                Source::Paired(dial, grant) => view::Reach::Paired(dial, *grant),
            };
            let cause = view::run(
                reach, session_id, dimensions, anchor, receiver, control, &publish,
            )
            .await;
            // Before the view is told over, so whoever waits for its end finds it done.
            notify_loss(cause, on_lost);
            // Not held once it has ended, and only then is every close waiting for it told.
            held.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
            let _ = ending.send(true);
        });
        id.to_string()
    }

    /// What closes a view without waiting for it: the same close the page's own makes, for a holder
    /// that cannot wait. Closing a view that has ended does nothing.
    #[must_use]
    pub fn closer(&self, view: &str) -> Box<dyn FnOnce() + Send> {
        let held = Arc::clone(&self.held);
        let id = view.parse::<u64>().ok();
        Box::new(move || {
            let Some(id) = id else {
                return;
            };
            let entry = held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&id)
                .cloned();
            if let Some(entry) = entry {
                entry.send(view::Command::Close);
            }
        })
    }

    /// Ends a view's connection as a lost network would, without telling it to close. For a test of
    /// what follows a view's connection ending alone.
    #[doc(hidden)]
    pub fn lose_connection(&self, view: &str) {
        let Ok(id) = view.parse::<u64>() else {
            return;
        };
        if let Some(entry) = self.entry(id) {
            entry.send(view::Command::Lose);
        }
    }

    /// Tells a view the page's grid is now `dimensions`. A view that has ended takes nothing.
    pub fn resize(&self, view: &str, dimensions: Dimensions) {
        let Ok(id) = view.parse::<u64>() else {
            return;
        };
        if let Some(entry) = self.entry(id) {
            entry.send(view::Command::Resize(dimensions));
        }
    }

    /// Tells a view the page moved its window. A view that has ended takes nothing.
    pub fn move_window(&self, view: &str, asked: Move) {
        let Ok(id) = view.parse::<u64>() else {
            return;
        };
        if let Some(entry) = self.entry(id) {
            entry.send(view::Command::Move(asked));
        }
    }

    /// Hands a view the person's `input`, and answers once its task has taken it: a take or a
    /// release at once, and a wheel turn, a key, text or a paste once it has its place in what the
    /// view sends the session, ahead of anything it sends after them. The answer is the view's, not
    /// the session's: what the session answers reaches the page as the view's state.
    ///
    /// # Errors
    ///
    /// Returns why the view did not take the input: one made under a take the view does not control
    /// the program with, or for a view that has ended or was never open; or one that cannot reach
    /// the program as it reads keys now, or before the view holds the session's screen.
    pub async fn input(&self, view: &str, input: Input) -> Result<(), Refused> {
        let ended = || Err(Refused::NotControlling(input::ENDED.to_owned()));
        let Ok(id) = view.parse::<u64>() else {
            return ended();
        };
        let (answer, answered) = tokio::sync::oneshot::channel();
        {
            let Some(entry) = self.entry(id) else {
                return ended();
            };
            if !entry.send(view::Command::Input(input, answer)) {
                return ended();
            }
        }
        // A task that ends before it answers drops the answer: its view has ended and took nothing.
        answered.await.unwrap_or_else(|_| ended())
    }

    pub(crate) fn bind_contact(&self, view: &str, contact: crate::launch::contact::Contact) {
        if let Some(entry) = view.parse().ok().and_then(|id| self.entry(id)) {
            entry.requested().contact = Some(contact);
        }
    }

    pub(crate) fn contact(&self, view: &str) -> Option<crate::launch::ContactQuote> {
        let entry = self.entry(view.parse().ok()?)?;
        let requested = entry.requested();
        requested.contact.as_ref().map_or(
            Some(crate::launch::ContactQuote::LOCAL),
            crate::launch::contact::Contact::quote,
        )
    }

    pub(crate) fn cancel_shortcut(&self, view: &str, through: u64) {
        let Some(entry) = view.parse().ok().and_then(|id| self.entry(id)) else {
            return;
        };
        let wake = {
            let mut requested = entry.requested();
            if requested.cancelled_through >= through {
                return;
            }
            requested.cancelled_through = through;
            Arc::clone(&requested.changed)
        };
        wake.notify_one();
    }

    /// Reads the launch surface on a view's own link, which is the link that can hold the session's
    /// input: whether a launch could be made at the root editor now, and whether this view is the
    /// one that holds the input.
    ///
    /// # Errors
    ///
    /// Returns the session's own refusal, or why the view could not ask: it has ended, was never
    /// open, or is not attached yet.
    pub async fn launch_surface(
        &self,
        view: &str,
    ) -> Result<LaunchSurfaceAnswer, crate::error::CommandError> {
        self.asked(
            view,
            ErrorCode::TerminalUnavailable,
            view::Command::LaunchSurface,
        )
        .await
    }

    /// Presses a launch on a view's own link. The session accepts it only while this view holds its
    /// input, and refuses it, before anything is typed, when the prompt it quotes has moved.
    ///
    /// # Errors
    ///
    /// Returns the session's own refusal, `DRAFT_CONFLICT` for a prompt that moved, `EDITOR_BUSY`
    /// for an editor that could not hold the launch and `OUTCOME_UNKNOWN` for one that could not
    /// say. A launch the session had not answered when the view ended is `OUTCOME_UNKNOWN` too:
    /// it may have been installed. This view answers `LEASE_LOST` itself only for one it never
    /// sent, because the view had ended or was never open; the session's own `LEASE_LOST` for a
    /// view that holds no input is given as it is.
    pub async fn launch(
        &self,
        view: &str,
        press: Press,
    ) -> Result<ShellLaunchResult, crate::error::CommandError> {
        self.asked(view, ErrorCode::LeaseLost, |reply| {
            view::Command::Launch(press, reply)
        })
        .await
    }

    /// Hands a view a command that is answered on a channel of its own, and waits for the answer.
    async fn asked<T>(
        &self,
        view: &str,
        ended_as: ErrorCode,
        command: impl FnOnce(view::Reply<T>) -> view::Command,
    ) -> Result<T, crate::error::CommandError> {
        let ended = || crate::error::CommandError::stated(ended_as, VIEW_ENDED);
        let Ok(id) = view.parse::<u64>() else {
            return Err(ended());
        };
        let (reply, answered) = tokio::sync::oneshot::channel();
        {
            let Some(entry) = self.entry(id) else {
                return Err(ended());
            };
            if !entry.send(command(reply)) {
                return Err(ended());
            }
        }
        // A task that ends before it answers drops the answer: its view has ended.
        answered.await.unwrap_or_else(|_| Err(ended()))
    }

    /// Closes a view and returns once its task has ended: it detaches, closes its link and publishes
    /// nothing more. Every close waits for that end, however many arrive and whatever asked the view
    /// to close first. Closing a view that has already ended, or was never open, does nothing.
    pub async fn close(&self, view: &str) {
        let Ok(id) = view.parse::<u64>() else {
            return;
        };
        let mut ended = {
            let Some(entry) = self.entry(id) else {
                return;
            };
            entry.send(view::Command::Close);
            entry.ended.clone()
        };
        // A task that ends drops its side, which also ends the wait.
        let _ = ended.wait_for(|ended| *ended).await;
    }

    /// What a page loading tells the views: when the page `page` starts loading again, every view it
    /// opened is closed, without waiting, since nothing it publishes could reach the new page. A load
    /// that has finished, and another page's load, close nothing.
    pub fn page_load(&self, page: &str, event: tauri::webview::PageLoadEvent) {
        if event != tauri::webview::PageLoadEvent::Started {
            return;
        }
        // Each is told to close and ends on its own; it stays held until then, so a close that
        // follows still waits for it.
        let closing: Vec<_> = self
            .lock()
            .values()
            .filter(|entry| entry.page == page)
            .cloned()
            .collect();
        // Only reload takes several control locks. Every reload uses the registry's
        // ascending view IDs, and never holds the registry or the foreground guard.
        let mut requests: Vec<_> = closing.iter().map(|entry| entry.requested()).collect();
        let notify: Vec<_> = closing
            .iter()
            .zip(&mut requests)
            .filter_map(|(entry, request)| {
                if request.admit(&view::Command::Close) {
                    Some((entry, Arc::clone(&request.changed)))
                } else {
                    None
                }
            })
            .collect();
        drop(requests);
        // A synchronous wake can re-enter the registry or resume a different writer.
        for (entry, changed) in notify {
            changed.notify_one();
            let _ = entry.commands.send(view::Command::Close);
        }
    }

    /// How many views have not yet ended.
    #[must_use]
    pub fn held(&self) -> usize {
        self.lock().len()
    }

    fn entry(&self, id: u64) -> Option<Arc<Held>> {
        self.lock().get(&id).cloned()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, Arc<Held>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Puts the views and the rule that ends them into an application.
///
/// The application's own start and the tests' use this one function, so the rule a test sees
/// working is the one the application runs.
pub fn install<R: tauri::Runtime>(
    builder: tauri::Builder<R>,
    views: TerminalViews,
) -> tauri::Builder<R> {
    use tauri::Manager as _;

    builder.manage(views).on_page_load(|webview, payload| {
        if let Some(views) = webview.try_state::<TerminalViews>() {
            views.page_load(webview.label(), payload.event());
        }
        // A page that loads again has lost the openings it made, and its screens make new ones: the
        // links, their watches and their places among the eight are not kept for tokens nobody holds.
        if payload.event() == tauri::webview::PageLoadEvent::Started
            && let Some(state) = webview.try_state::<crate::AppState>()
        {
            state.paired_links().leave_all();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registry holding one view, numbered 1, whose task is the test: it receives the view's
    /// commands itself.
    fn holding_one() -> (
        TerminalViews,
        tokio::sync::mpsc::UnboundedReceiver<view::Command>,
    ) {
        let views = TerminalViews::with(Arc::new(|| Err("no host".to_owned())));
        let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
        let (_ending, ended) = tokio::sync::watch::channel(false);
        views.lock().insert(
            1,
            Arc::new(Held {
                page: "main".to_owned(),
                control: Arc::default(),
                commands,
                ended,
            }),
        );
        (views, receiver)
    }

    fn take() -> Input {
        Input::Take {
            number: 1,
            shortcut: None,
        }
    }

    /// A view's task that ends with an input taken from its commands but never answered drops the
    /// answer: the input is refused as taken by nothing, never reported taken.
    #[tokio::test]
    async fn an_input_whose_task_ends_before_answering_is_refused() {
        let (views, mut receiver) = holding_one();
        let asked = views.input("1", take());
        let ending = async {
            match receiver.recv().await {
                Some(view::Command::Input(_, answer)) => drop(answer),
                _ => panic!("the input reaches the view's task"),
            }
        };
        let (answer, ()) = tokio::join!(asked, ending);
        assert_eq!(
            answer,
            Err(Refused::NotControlling(input::ENDED.to_owned()))
        );
    }

    /// A view whose task has stopped taking commands, and one never opened, refuse the input.
    #[tokio::test]
    async fn an_input_for_a_task_that_takes_no_commands_or_for_no_view_is_refused() {
        let (views, receiver) = holding_one();
        drop(receiver);
        assert_eq!(
            views.input("1", take()).await,
            Err(Refused::NotControlling(input::ENDED.to_owned()))
        );
        assert_eq!(
            views.input("2", take()).await,
            Err(Refused::NotControlling(input::ENDED.to_owned()))
        );
        assert_eq!(
            views.input("not a view", take()).await,
            Err(Refused::NotControlling(input::ENDED.to_owned()))
        );
    }

    /// An answer the task gives is the input's answer.
    #[tokio::test]
    async fn an_answered_input_has_its_tasks_answer() {
        let (views, mut receiver) = holding_one();
        let asked = views.input("1", take());
        let answering = async {
            match receiver.recv().await {
                Some(view::Command::Input(_, answer)) => {
                    let _ = answer.send(Ok(()));
                }
                _ => panic!("the input reaches the view's task"),
            }
        };
        let (answer, ()) = tokio::join!(asked, answering);
        assert_eq!(answer, Ok(()));
    }
}
