//! Who may write a repository while a capture reads it, and who is told to wait.
//!
//! A capture of a working tree can be recorded as a quiesced capture only if nothing this host
//! coordinates wrote the tree, its index or its repository's references for as long as the read
//! took. This module is that coordination, and nothing else: every writer the host makes asks it
//! before it writes, every session it starts says where it started, and a capture asks it for a
//! hold. A hold and a writer never overlap, and neither waits for the other: the one that comes
//! second is refused at once and asks again later. Holds do not exclude one another: each only
//! keeps writers off, so two captures of one repository can both be held.
//!
//! # Everything is a set of filesystem identities
//!
//! * A **writer** names what it writes inside or administers (`touch`) and the directories it may
//!   remove with everything beneath them (`deletes`).
//! * A **session** names the identities of the directory it started in and of every parent above
//!   it, or says it does not know where it started.
//! * A **hold** names the working tree held, its repository's Git directory and every tree this
//!   host records for that repository (`covers`), and the parents of every one of those trees
//!   (`ancestors`).
//!
//! A writer conflicts with a hold when its `touch` meets `covers`, or when its `deletes` meets
//! `covers` or `ancestors` (removing a tree removes the registered trees inside it). A session
//! conflicts when its chain meets `covers`, or when it is unknown. Sessions are matched to trees
//! when a hold is asked for, against what the host records then, so a tree adopted or published
//! after a session began still counts.
//!
//! The registry lives in memory behind one mutex that is a leaf: nothing is acquired while it is
//! held, and every read of the store and every directory open happens before it is taken. A hold
//! ends at its bound whatever its holder does, and a hold that ended never holds again.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cap_std::fs::Dir;
use kr_protocol::ids::{SessionId, WorkspaceId};
use kr_protocol::project::{IsolationMechanism, WorkspaceKind, WorkspaceState};
use kr_transfer::{ChainStop, ObjectIdentity, ReadChain, identity_chain_from};

use crate::error::{ProjectError, Result};
use crate::identity::OpenedRepository;
use crate::service::ProjectService;

/// How long a hold lasts at most, by the monotonic clock, whatever its holder does.
pub const HOLD_BOUND: Duration = Duration::from_secs(300);

/// A set of filesystem identities.
pub type Identities = BTreeSet<ObjectIdentity>;

/// Where a registry reads the monotonic clock.
type Moment = Arc<dyn Fn() -> Instant + Send + Sync>;

/// What a writer writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Footprint {
    /// What it writes inside or administers.
    pub touch: Identities,
    /// The directories it may remove with everything beneath them.
    pub deletes: Identities,
    /// Whether nobody can say where it writes: it is in the way of every hold.
    pub anywhere: bool,
}

impl Footprint {
    /// A writer of the working tree and the Git directory of a repository it has open.
    #[must_use]
    pub fn of_repository(repository: &OpenedRepository) -> Self {
        let identity = repository.identity();
        Self {
            touch: Identities::from([identity.work_tree, identity.git_dir]),
            ..Self::default()
        }
    }

    /// A writer of a repository's Git directory alone.
    #[must_use]
    pub fn of_git_directory(git_dir: ObjectIdentity) -> Self {
        Self {
            touch: Identities::from([git_dir]),
            ..Self::default()
        }
    }

    /// A writer inside a directory, or beneath one of its parents.
    #[must_use]
    pub fn inside(chain: &[ObjectIdentity]) -> Self {
        Self {
            touch: chain.iter().copied().collect(),
            ..Self::default()
        }
    }

    /// A writer whose place nobody can say, which every hold turns away and which keeps every hold
    /// from being granted while it is at work.
    #[must_use]
    pub fn everywhere() -> Self {
        Self {
            anywhere: true,
            ..Self::default()
        }
    }

    /// Adds what `other` writes.
    #[must_use]
    pub fn and(mut self, other: Self) -> Self {
        self.touch.extend(other.touch);
        self.deletes.extend(other.deletes);
        self.anywhere |= other.anywhere;
        self
    }

    /// Adds a directory this writer may remove with everything beneath it.
    #[must_use]
    pub fn removing(mut self, directory: ObjectIdentity) -> Self {
        self.touch.insert(directory);
        self.deletes.insert(directory);
        self
    }
}

/// Where a session started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionPlace {
    /// The identities of the directory it started in and of every parent above it, nearest first,
    /// as the climb gave them: a folder that a mount shows twice in a row stands twice.
    Chain(Vec<ObjectIdentity>),
    /// Nobody can say where it started, so every hold waits for it to end.
    Unknown,
}

/// The directories that the look which placed a session read its chain from, nearest first, kept
/// open so that none of them can be freed and its number reissued to another folder while the
/// worker compares what it reads with what the daemon registered.
///
/// Closing them is dropping this. A hold on Windows keeps every directory of the chain from being
/// renamed or removed for as long as it lives.
#[derive(Debug)]
pub struct StartHold {
    directories: Vec<Dir>,
}

/// What a hold keeps other writers off.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reach {
    /// The working tree, its repository's Git directory and every tree recorded for that
    /// repository.
    pub covers: Identities,
    /// The parents of the held working tree and of every tree recorded for its repository, which a
    /// writer that removes a directory meets.
    pub ancestors: Identities,
}

/// Why a hold was not granted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The workspace is the user's own checkout, which the user's own tools write.
    SharedCheckout,
    /// The workspace is not ready, or is going.
    NotReady,
    /// What is at the workspace's place is not what the host recorded and the capture opened.
    TreeMoved,
    /// A writer of this host is at work in the repository.
    WriterAtWork(&'static str),
    /// This many live sessions started in a tree of the repository.
    SessionsBound(usize),
    /// This many live sessions whose place this host cannot tell, each of which counts against
    /// every hold.
    SessionsUnplaced(usize),
    /// A tree this host records for the repository cannot be looked at, so the directories above
    /// it, which a removal of the directory holding it meets, cannot be named.
    TreeUnreadable,
    /// The hold ran out before every tree of the repository was covered.
    Lapsed,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SharedCheckout => formatter.write_str(
                "it is a shared existing checkout, which the user's own tools write and nothing \
                 on this host can hold off",
            ),
            Self::NotReady => formatter.write_str("it is not a ready workspace"),
            Self::TreeMoved => formatter.write_str(
                "what is at its place is not the working tree this host recorded for it",
            ),
            Self::WriterAtWork(what) => write!(
                formatter,
                "{what} is at work in its repository, and a hold never waits for a writer"
            ),
            Self::SessionsBound(1) => formatter.write_str(
                "a live session started in a tree of its repository, and a session's shell \
                 writes where it runs",
            ),
            Self::TreeUnreadable => formatter.write_str(
                "a tree this host records for its repository cannot be looked at, so a removal \
                 of a directory above it cannot be turned away",
            ),
            Self::Lapsed => formatter
                .write_str("the hold ran out before every tree of its repository was covered"),
            Self::SessionsBound(count) => write!(
                formatter,
                "{count} live sessions started in trees of its repository, and a session's \
                 shell writes where it runs"
            ),
            Self::SessionsUnplaced(1) => formatter.write_str(
                "a live session's place cannot be told, and a session's shell writes where it \
                 runs, which may be in its repository",
            ),
            Self::SessionsUnplaced(count) => write!(
                formatter,
                "{count} live sessions' places cannot be told, and a session's shell writes \
                 where it runs, which may be in its repository"
            ),
        }
    }
}

struct Granted {
    reach: Reach,
    bound: Instant,
}

#[derive(Default)]
struct State {
    next: u64,
    writers: BTreeMap<u64, (&'static str, Footprint)>,
    sessions: BTreeMap<SessionId, SessionPlace>,
    /// The directories of the look that placed a session, until the worker has reported or its
    /// create stops waiting.
    looks: BTreeMap<SessionId, StartHold>,
    holds: BTreeMap<u64, Granted>,
}

impl State {
    fn take_id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Forgets the holds whose bound has passed, and says what now is.
    fn expire(&mut self, now: Instant) {
        self.holds.retain(|_, granted| now < granted.bound);
    }

    /// Why a hold over `reach` cannot stand now: a writer at work, or a session alive, where it
    /// would reach.
    fn in_the_way_of(&self, reach: &Reach) -> Option<Refusal> {
        if let Some(what) = self
            .writers
            .values()
            .find(|(_, footprint)| writer_meets(footprint, reach))
            .map(|(what, _)| *what)
        {
            return Some(Refusal::WriterAtWork(what));
        }
        // A session that started in a tree is named first: it is where the hold reaches. One that
        // nobody can place is named when no session is in a tree, since it counts against every
        // hold and says nothing of where it is.
        let in_trees = self
            .sessions
            .values()
            .filter(|place| **place != SessionPlace::Unknown && session_meets(place, reach))
            .count();
        if in_trees > 0 {
            return Some(Refusal::SessionsBound(in_trees));
        }
        let unplaced = self
            .sessions
            .values()
            .filter(|place| **place == SessionPlace::Unknown)
            .count();
        (unplaced > 0).then_some(Refusal::SessionsUnplaced(unplaced))
    }
}

/// Whether a writer's footprint meets a hold's reach.
fn writer_meets(footprint: &Footprint, reach: &Reach) -> bool {
    footprint.anywhere
        || !footprint.touch.is_disjoint(&reach.covers)
        || !footprint.deletes.is_disjoint(&reach.covers)
        || !footprint.deletes.is_disjoint(&reach.ancestors)
}

/// Whether a session started where a hold reaches.
fn session_meets(place: &SessionPlace, reach: &Reach) -> bool {
    match place {
        SessionPlace::Unknown => true,
        SessionPlace::Chain(chain) => chain.iter().any(|identity| reach.covers.contains(identity)),
    }
}

/// The writers, the sessions and the holds of one environment.
pub struct WorkspaceHolds {
    state: Mutex<State>,
    moment: Moment,
}

impl std::fmt::Debug for WorkspaceHolds {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("WorkspaceHolds")
    }
}

impl Default for WorkspaceHolds {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceHolds {
    /// An empty registry on the monotonic clock.
    #[must_use]
    pub fn new() -> Self {
        Self::on(Arc::new(Instant::now))
    }

    /// An empty registry that reads the monotonic clock from `moment`, so a case can move it.
    #[must_use]
    pub fn on(moment: Arc<dyn Fn() -> Instant + Send + Sync>) -> Self {
        Self {
            state: Mutex::new(State::default()),
            moment,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panic inside a critical section here leaves plain maps, never a half-made change.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a writer for as long as the returned guard lives.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::Held`] when a hold stands where the writer would write. Nothing is
    /// registered then, and the writer has done nothing yet.
    pub fn begin_write(
        self: &Arc<Self>,
        what: &'static str,
        footprint: Footprint,
    ) -> Result<Writer> {
        let now = (self.moment)();
        let mut state = self.state();
        state.expire(now);
        if state
            .holds
            .values()
            .any(|granted| writer_meets(&footprint, &granted.reach))
        {
            return Err(ProjectError::Held {
                detail: format!(
                    "{what} was refused because a capture is holding the repository still; ask \
                     again when the capture has finished"
                )
                .into(),
            });
        }
        let id = state.take_id();
        state.writers.insert(id, (what, footprint));
        Ok(Writer {
            holds: Arc::clone(self),
            id,
        })
    }

    /// Registers a session as alive, where it started, for as long as the returned guard lives
    /// unless it is kept. The directories of the look that placed it are kept open with it until
    /// [`Self::release_look`] or the end of the registration.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::Held`] when a hold stands where the session started. Nothing is
    /// registered then, and the directories are closed.
    pub fn begin_session(
        self: &Arc<Self>,
        session: SessionId,
        place: SessionPlace,
        look: Option<StartHold>,
    ) -> Result<SessionRegistration> {
        let now = (self.moment)();
        let mut state = self.state();
        state.expire(now);
        if state
            .holds
            .values()
            .any(|granted| session_meets(&place, &granted.reach))
        {
            drop(state);
            // Outside the registry's mutex: closing a chain's directories can wait on a slow mount.
            drop(look);
            return Err(ProjectError::Held {
                detail: "a session was refused because a capture is holding the repository it \
                         would start in still; ask again when the capture has finished"
                    .to_owned()
                    .into(),
            });
        }
        state.sessions.insert(session, place);
        let replaced = look.and_then(|look| state.looks.insert(session, look));
        drop(state);
        drop(replaced);
        Ok(SessionRegistration {
            holds: Arc::clone(self),
            session,
            armed: true,
        })
    }

    /// Registers a session that is known to be alive without asking: the daemon found it running
    /// at start, before anything can hold a repository.
    pub fn adopt_session(&self, session: SessionId, place: SessionPlace) {
        self.state().sessions.insert(session, place);
    }

    /// Says where a session started that was registered as [`SessionPlace::Unknown`] because the
    /// directory it started in had not been opened yet.
    ///
    /// Only a session that is still registered and still unplaced changes. One that has ended
    /// since stays ended, so a late answer never registers a writer, and a place that is known is
    /// never replaced.
    pub fn place_session(&self, session: SessionId, place: SessionPlace) {
        if let Some(registered) = self.state().sessions.get_mut(&session)
            && *registered == SessionPlace::Unknown
        {
            *registered = place;
        }
    }

    /// Where a session is registered as having started, or `None` for one that is not registered.
    #[must_use]
    pub fn placed(&self, session: SessionId) -> Option<SessionPlace> {
        self.state().sessions.get(&session).cloned()
    }

    /// Makes a registered session [`SessionPlace::Unknown`]: it counts against every hold from
    /// here. A session that is not registered stays unregistered.
    pub fn unplace_session(&self, session: SessionId) {
        if let Some(registered) = self.state().sessions.get_mut(&session) {
            *registered = SessionPlace::Unknown;
        }
    }

    /// Closes the directories of the look that placed a session. Once is enough: a second call
    /// finds nothing.
    pub fn release_look(&self, session: SessionId) {
        let released = self.state().looks.remove(&session);
        // The mutex is let go before the directories are closed.
        drop(released);
    }

    /// Records that a session has ended and can no longer write, and closes the directories of the
    /// look that placed it.
    pub fn end_session(&self, session: SessionId) {
        let released = {
            let mut state = self.state();
            state.sessions.remove(&session);
            state.looks.remove(&session)
        };
        drop(released);
    }

    /// Whether a session is registered as alive.
    #[must_use]
    pub fn has_session(&self, session: SessionId) -> bool {
        self.state().sessions.contains_key(&session)
    }

    /// The identity of each directory the look of `session` still holds open, nearest first, read
    /// from the open directories themselves; nothing when it holds none. For this host's own cases.
    #[cfg(feature = "git-fixtures")]
    #[must_use]
    pub fn directories_held(&self, session: SessionId) -> Vec<ObjectIdentity> {
        let held: Vec<Dir> = self
            .state()
            .looks
            .get(&session)
            .map(|look| {
                look.directories
                    .iter()
                    .filter_map(|directory| directory.try_clone().ok())
                    .collect()
            })
            .unwrap_or_default();
        held.into_iter()
            .filter_map(|directory| {
                identity_chain_from(directory)
                    .ok()
                    .and_then(|chain| chain.identities().first().copied())
            })
            .collect()
    }

    /// Holds a repository still now, or says why not. It never waits.
    ///
    /// # Errors
    ///
    /// Returns the [`Refusal`] when a writer is at work or a session is alive where the hold would
    /// reach.
    pub fn try_hold(self: &Arc<Self>, reach: Reach) -> std::result::Result<Hold, Refusal> {
        let now = (self.moment)();
        let mut state = self.state();
        state.expire(now);
        if let Some(refusal) = state.in_the_way_of(&reach) {
            return Err(refusal);
        }
        let id = state.take_id();
        let bound = now + HOLD_BOUND;
        state.holds.insert(id, Granted { reach, bound });
        Ok(Hold {
            holds: Arc::clone(self),
            id,
            bound,
        })
    }
}

/// A writer that is at work, until it is dropped.
#[derive(Debug)]
pub struct Writer {
    holds: Arc<WorkspaceHolds>,
    id: u64,
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.holds.state().writers.remove(&self.id);
    }
}

/// A session's registration, which ends with the guard unless it is kept.
#[derive(Debug)]
pub struct SessionRegistration {
    holds: Arc<WorkspaceHolds>,
    session: SessionId,
    armed: bool,
}

impl SessionRegistration {
    /// Keeps the registration after the guard is gone: a process may be running, and the session
    /// ends it when it closes.
    pub fn keep(mut self) {
        self.armed = false;
    }
}

impl Drop for SessionRegistration {
    fn drop(&mut self) {
        if self.armed {
            self.holds.end_session(self.session);
        }
    }
}

/// A repository held still, until it is released or its bound passes.
#[derive(Debug)]
pub struct Hold {
    holds: Arc<WorkspaceHolds>,
    id: u64,
    bound: Instant,
}

impl Hold {
    /// This hold's own identity, distinct from every other hold of this registry.
    #[must_use]
    pub fn grant_id(&self) -> u128 {
        u128::from(self.id)
    }

    /// The instant this hold ends whatever its holder does.
    #[must_use]
    pub const fn bound(&self) -> Instant {
        self.bound
    }

    /// Whether this hold has kept every writer off without interruption since it was granted.
    #[must_use]
    pub fn holding(&self) -> bool {
        let now = (self.holds.moment)();
        let mut state = self.holds.state();
        state.expire(now);
        state.holds.contains_key(&self.id)
    }

    /// Extends what this hold covers by `more`, and the directories whose removal it turns away by
    /// `more_ancestors`, if no writer is at work and no session is alive where the whole of it now
    /// reaches. A hold is granted over what its holder knows first, and
    /// the rest of what it must cover is read from the host's records while the hold already keeps
    /// the writers that make those records off; this is where the two meet.
    ///
    /// # Errors
    ///
    /// Returns the [`Refusal`] when something is in the way of the larger reach, and
    /// [`Refusal::Lapsed`] when the hold has ended. The hold stays as it was, and its holder drops
    /// it.
    pub fn widen(
        &self,
        more: Identities,
        more_ancestors: Identities,
    ) -> std::result::Result<(), Refusal> {
        let now = (self.holds.moment)();
        let mut state = self.holds.state();
        state.expire(now);
        let Some(granted) = state.holds.get(&self.id) else {
            return Err(Refusal::Lapsed);
        };
        let mut reach = granted.reach.clone();
        reach.covers.extend(more);
        reach.ancestors.extend(more_ancestors);
        if let Some(refusal) = state.in_the_way_of(&reach) {
            return Err(refusal);
        }
        if let Some(granted) = state.holds.get_mut(&self.id) {
            granted.reach = reach;
        }
        Ok(())
    }

    /// Gives the repository back. Releasing a hold that ended does nothing, and never touches a
    /// later hold.
    pub fn release(&self) {
        self.holds.state().holds.remove(&self.id);
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.release();
    }
}

/// The identities of a directory and of every parent above it, nearest first.
///
/// The nearest existing directory at or above `path` after links are resolved: a name that does
/// not exist yet, or a file, stands for the directory it would be in. `None` when nothing of it
/// can be opened, and when a directory on the way cannot be looked at for any other reason: a
/// mount whose server has stopped or answers with any error but a missing name, a directory this
/// account may not search. That is not a missing name, and the directory above it says nothing of
/// where the path leads. The same holds for a parent on the way up that does not open from the
/// handle of the directory below: no name is tried instead, and what is above it is not named. So
/// does a climb that has made [`kr_transfer::MAX_CLIMB`] parents and not reached the top.
fn identity_chain(path: &Path) -> std::result::Result<Vec<ObjectIdentity>, ChainStop> {
    look(path).map(|chain| chain.identities().to_vec())
}

/// The look [`identity_chain`] answers from, with the directory each identity was read from: what
/// a session that starts at `path` keeps open until its worker has reported.
fn look(path: &Path) -> std::result::Result<ReadChain, ChainStop> {
    let mut candidate: PathBuf = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| ChainStop::NothingOpens)?
            .join(path)
    };
    let real = loop {
        match std::fs::canonicalize(&candidate) {
            Ok(real) => break real,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                if !candidate.pop() {
                    return Err(ChainStop::NothingOpens);
                }
            }
            Err(_) => return Err(ChainStop::NothingOpens),
        }
    };
    let real = match std::fs::metadata(&real) {
        Ok(found) if found.is_dir() => real,
        Ok(_) => real.parent().ok_or(ChainStop::NothingOpens)?.to_path_buf(),
        Err(_) => return Err(ChainStop::NothingOpens),
    };
    // The start is opened with the rights the worker opens it with, and with no others: a start
    // the worker cannot enter is not placed, and one it can enter and not list is.
    let held = kr_transfer::open_start_directory(&real).map_err(|_| ChainStop::NothingOpens)?;
    let start = kr_transfer::dir_from_descriptor(&held).map_err(|_| ChainStop::NothingOpens)?;
    #[cfg(test)]
    after_the_open(&real);
    identity_chain_from(start)
}

/// What a unit case of this module does between the daemon's open of a start and its climb.
#[cfg(test)]
type AfterTheOpen = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    /// What a unit case of this module does on its own thread between the daemon's open of a start
    /// and its climb, given the canonical path the start was opened by. It runs once.
    static AFTER_THE_OPEN: std::cell::RefCell<Option<AfterTheOpen>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Whether a unit case of this module made the folders of every start looked at on its own
    /// thread read as ones whose identities cannot be verified.
    static UNVERIFIABLE_START: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Makes the folders of every start looked at on this thread read as ones whose identities cannot
/// be verified, until the returned guard is dropped.
#[cfg(test)]
fn the_folders_of_a_start_cannot_be_verified() -> UnverifiableStart {
    UNVERIFIABLE_START.with(|unverifiable| unverifiable.set(true));
    UnverifiableStart
}

/// Makes the folders of a start readable as verifiable again, when it is dropped.
#[cfg(test)]
struct UnverifiableStart;

#[cfg(test)]
impl Drop for UnverifiableStart {
    fn drop(&mut self) {
        UNVERIFIABLE_START.with(|unverifiable| unverifiable.set(false));
    }
}

/// Runs the hook a unit case set for this thread, if any.
#[cfg(test)]
fn after_the_open(real: &Path) {
    let taken = AFTER_THE_OPEN.with(|slot| slot.borrow_mut().take());
    if let Some(mut hook) = taken {
        hook(real);
    }
}

/// Where a session that is asked to start in `directory` starts, as [`ProjectService::session_place`]
/// answers it, for a caller that has no service to ask: one that gives the work to a thread it
/// may leave behind when the directory is on a mount that does not answer.
#[must_use]
pub fn session_place_in(directory: Option<&str>) -> SessionPlace {
    place_by_look(directory).0
}

/// Where a session that is asked to start in `directory` starts, and the directories of the look
/// that said so, for a caller that keeps them open.
///
/// A session that starts nowhere in particular starts in the default start directory the worker
/// uses, so the look reads the chain of that directory. When the system does not say what that
/// directory is, the place is unknown and no other directory stands in for it.
fn place_by_look(directory: Option<&str>) -> (SessionPlace, Option<StartHold>) {
    let default;
    let path = match directory {
        None => match kr_transfer::default_start_directory() {
            Ok(root) => {
                default = root;
                default.as_path()
            }
            Err(_) => return (SessionPlace::Unknown, None),
        },
        Some(named) if Path::new(named).is_absolute() => Path::new(named),
        Some(_) => return (SessionPlace::Unknown, None),
    };
    match look(path) {
        Ok(chain) => {
            let (identities, directories) = chain.into_parts();
            // A chain whose volume does not give each folder an identity that stays its own is
            // not one a worker can be held to, so the session is placed nowhere. This is asked
            // here and of no other look: a writer and a hold judge a folder by the chain they
            // read, as they always did.
            if !start_can_be_held_to(&directories) {
                return (SessionPlace::Unknown, None);
            }
            (
                SessionPlace::Chain(identities),
                Some(StartHold { directories }),
            )
        }
        Err(_) => (SessionPlace::Unknown, None),
    }
}

/// Whether the identities of the folders a start's look opened can be verified: on Windows, each
/// is on one local volume that gives it an identity of its own, and elsewhere they always can.
fn start_can_be_held_to(directories: &[Dir]) -> bool {
    #[cfg(test)]
    if UNVERIFIABLE_START.with(std::cell::Cell::get) {
        return false;
    }
    #[cfg(windows)]
    {
        kr_transfer::start_can_be_verified(directories)
    }
    #[cfg(not(windows))]
    {
        let _ = directories;
        true
    }
}

/// What a writer of a directory writes, given the chain of identities the directory opened to: the
/// directory and everything above it, or anywhere when it could not be opened.
fn footprint_of_chain(chain: Option<Vec<ObjectIdentity>>) -> Footprint {
    chain.map_or_else(Footprint::everywhere, |chain| Footprint::inside(&chain))
}

/// One tree this host records, and the repository it belongs to when that is known.
struct KnownTree {
    tree: Option<ObjectIdentity>,
    repository: Option<ObjectIdentity>,
    /// Where the host recorded the tree, for the directories above it.
    display_path: String,
}

/// The identities of the directories above the working tree a record names at `path`, nearest
/// first, or `None` when the tree cannot be looked at.
fn parents_of(path: &str) -> Option<Vec<ObjectIdentity>> {
    identity_chain(Path::new(path))
        .ok()
        .map(|chain| chain.into_iter().skip(1).collect())
}

impl ProjectService {
    /// The registry of the writers, sessions and holds of this service.
    #[must_use]
    pub const fn holds(&self) -> &Arc<WorkspaceHolds> {
        &self.holds
    }

    /// The identities of a directory and of every parent above it, nearest first, or nothing when
    /// the directory cannot be opened.
    #[must_use]
    pub fn directory_chain(&self, path: &Path) -> Option<Vec<ObjectIdentity>> {
        identity_chain(path).ok()
    }

    /// Where a session that is asked to start in `directory` starts. No directory is the
    /// worker's own default, the root; one that is not absolute, or that cannot be looked at, is
    /// unknown.
    ///
    /// This opens the directory and every directory above it, so it waits for as long as a
    /// mount on the way takes to answer. The directories it opened come back with the place, to be
    /// kept open until the worker has reported; a place that is unknown has none.
    #[must_use]
    pub fn session_place(&self, directory: Option<&str>) -> (SessionPlace, Option<StartHold>) {
        place_by_look(directory)
    }

    /// Registers a writer of the directory a path names, or of the one it would be in.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::Held`] when a capture is holding the repository the directory is
    /// in.
    pub fn writer_in_directory(&self, what: &'static str, path: &Path) -> Result<Writer> {
        self.holds.begin_write(what, self.footprint_inside(path))
    }

    /// What a writer of the directory a path names, or of the one it would be in, writes: the
    /// directory and every parent above it. A directory that cannot be opened is a place nobody
    /// can name, and what is written there may be anywhere.
    #[must_use]
    pub fn footprint_inside(&self, path: &Path) -> Footprint {
        footprint_of_chain(self.directory_chain(path))
    }

    /// Registers a writer of the repository `repository` is open on, and of the directory a path
    /// names when there is one.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::Held`] when a capture is holding the repository.
    pub fn writer_of_repository(
        &self,
        what: &'static str,
        repository: &OpenedRepository,
        also_in: Option<&Path>,
    ) -> Result<Writer> {
        let mut footprint = Footprint::of_repository(repository);
        if let Some(path) = also_in {
            footprint = footprint.and(self.footprint_inside(path));
        }
        self.holds.begin_write(what, footprint)
    }

    /// Registers a writer of the Git directory of a repository it does not have open, and of the
    /// directory a path names.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::Held`] when a capture is holding the repository.
    pub fn writer_of_git_directory(
        &self,
        what: &'static str,
        git_dir: ObjectIdentity,
        also_in: Option<&Path>,
    ) -> Result<Writer> {
        let mut footprint = Footprint::of_git_directory(git_dir);
        if let Some(path) = also_in {
            footprint = footprint.and(self.footprint_inside(path));
        }
        self.holds.begin_write(what, footprint)
    }

    /// Every tree this host records, with the repository each belongs to.
    fn known_trees(&self) -> Result<Vec<KnownTree>> {
        let store = self.locked()?;
        let projects = store.projects(self.environment_id)?;
        let workspaces = store.workspaces(self.environment_id, None)?;
        drop(store);
        let project_git_dir = |id| {
            projects
                .iter()
                .find(|project| project.project_repository_id == id)
                .map(|project| project.identity.git_dir.object)
        };
        let mut known: Vec<KnownTree> = projects
            .iter()
            .map(|project| KnownTree {
                tree: Some(project.identity.work_tree.object),
                repository: Some(project.identity.git_dir.object),
                display_path: project.display_path.clone(),
            })
            .collect();
        for row in workspaces
            .iter()
            .filter(|row| row.state != WorkspaceState::Removed)
        {
            known.push(KnownTree {
                tree: row.identity.map(|identity| identity.object),
                repository: match row.isolation {
                    Some(IsolationMechanism::IndependentClone) => {
                        row.git_dir.map(|identity| identity.object)
                    }
                    _ => project_git_dir(row.project_repository_id),
                },
                display_path: row.display_path.clone(),
            });
        }
        Ok(known)
    }

    /// The identities of a workspace's tree and repository as the host records them: what a
    /// removal asks for when it cannot open the repository.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::UnknownWorkspace`] for a workspace this environment does not have.
    pub fn recorded_footprint(&self, workspace_id: WorkspaceId) -> Result<Footprint> {
        let store = self.locked()?;
        let row = store
            .workspace(workspace_id)?
            .ok_or_else(|| ProjectError::UnknownWorkspace {
                workspace: workspace_id.to_string().into(),
            })?;
        let project = store.project(row.project_repository_id)?;
        drop(store);
        let mut footprint = Footprint::default();
        if let Some(tree) = row.identity {
            footprint = if row.kind == WorkspaceKind::Isolated {
                footprint.removing(tree.object)
            } else {
                footprint.and(Footprint::inside(&[tree.object]))
            };
        }
        let git_dir = match row.isolation {
            Some(IsolationMechanism::IndependentClone) => row.git_dir.map(|id| id.object),
            _ => project.map(|project| project.identity.git_dir.object),
        };
        if let Some(git_dir) = git_dir {
            footprint.touch.insert(git_dir);
        }
        Ok(footprint)
    }

    /// Holds the repository of a host-made workspace still for a capture that reads it through
    /// `work_tree` and `git_dir`, or says why it cannot.
    ///
    /// Granted only for an isolated, ready workspace whose recorded tree and Git directory are the
    /// ones the capture opened, at the place the host recorded, and only when no writer of this
    /// host is at work, no live session started in a tree this host records for the
    /// repository, and every tree it records for the repository can be looked at.
    ///
    /// The hold is granted over the tree and the Git directory first, and the other trees this host
    /// records for the repository are read afterwards and added to it. The writers that publish a
    /// tree of the repository write its Git directory, so from the first grant none of them can
    /// finish unseen between the reading of the records and the end of this call; what the
    /// records say once the hold stands is what it covers. A tree adopted afterwards is not
    /// covered.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError::UnknownWorkspace`] for a workspace this environment does not have,
    /// and [`ProjectError::StoreUnavailable`] when the records cannot be read. A hold that is
    /// refused is not an error: it is the inner [`Refusal`].
    pub fn hold_workspace(
        &self,
        workspace_id: WorkspaceId,
        work_tree: ObjectIdentity,
        git_dir: ObjectIdentity,
    ) -> Result<std::result::Result<Hold, Refusal>> {
        let chain = match self.workspace_is_holdable(workspace_id, work_tree, git_dir)? {
            Ok(chain) => chain,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let first = Reach {
            covers: Identities::from([work_tree, git_dir]),
            ancestors: chain.into_iter().skip(1).collect(),
        };
        let hold = match self.holds.try_hold(first) {
            Ok(hold) => hold,
            Err(refusal) => return Ok(Err(refusal)),
        };
        // The records are read again now that the hold stands: a removal that finished since the
        // first reading is seen here, and one that has not finished is a writer at work and was
        // refused above.
        if let Err(refusal) = self.workspace_is_holdable(workspace_id, work_tree, git_dir)? {
            return Ok(Err(refusal));
        }
        // The directories above every tree of the repository are protected from removal too, so a
        // cleanup that removes a directory holding the project's checkout, and with it the Git
        // directory the held worktree depends on, is turned away.
        let mut more = Identities::new();
        let mut more_ancestors = Identities::new();
        for known in self.known_trees()? {
            if known.repository == Some(git_dir) {
                more.extend(known.tree);
                let Some(parents) = parents_of(&known.display_path) else {
                    return Ok(Err(Refusal::TreeUnreadable));
                };
                more_ancestors.extend(parents);
            }
        }
        Ok(hold.widen(more, more_ancestors).map(|()| hold))
    }

    /// Whether the records and the disk agree that `workspace_id` is a ready, host-made workspace
    /// at `work_tree` in the repository `git_dir`, and the chain of identities of its tree and of
    /// every parent above it when they do.
    fn workspace_is_holdable(
        &self,
        workspace_id: WorkspaceId,
        work_tree: ObjectIdentity,
        git_dir: ObjectIdentity,
    ) -> Result<std::result::Result<Vec<ObjectIdentity>, Refusal>> {
        let (row, project) = {
            let store = self.locked()?;
            let row =
                store
                    .workspace(workspace_id)?
                    .ok_or_else(|| ProjectError::UnknownWorkspace {
                        workspace: workspace_id.to_string().into(),
                    })?;
            let project = store.project(row.project_repository_id)?;
            (row, project)
        };
        if row.kind == WorkspaceKind::SharedExisting {
            return Ok(Err(Refusal::SharedCheckout));
        }
        if row.state != WorkspaceState::Ready {
            return Ok(Err(Refusal::NotReady));
        }
        let recorded_git_dir = match row.isolation {
            Some(IsolationMechanism::IndependentClone) => row.git_dir.map(|id| id.object),
            _ => project.map(|project| project.identity.git_dir.object),
        };
        if row.identity.map(|id| id.object) != Some(work_tree) || recorded_git_dir != Some(git_dir)
        {
            return Ok(Err(Refusal::TreeMoved));
        }
        let chain = match identity_chain(Path::new(&row.display_path)) {
            Ok(chain) => chain,
            // The directories above the tree cannot all be named, which is not a tree that moved.
            Err(ChainStop::ClimbStopped) => return Ok(Err(Refusal::TreeUnreadable)),
            // The look found no start to read, and the start's own open is asked again to say why.
            Err(ChainStop::NothingOpens) => {
                return Ok(Err(refusal_after_a_start_that_did_not_open(
                    kr_transfer::open_start_directory(Path::new(&row.display_path))
                        .map(drop)
                        .map_err(|error| error.kind()),
                )));
            }
        };
        if chain.first() != Some(&work_tree) {
            return Ok(Err(Refusal::TreeMoved));
        }
        Ok(Ok(chain))
    }
}

/// What a tree whose start did not open is refused as, given what the start's open said when it
/// was asked a second time.
///
/// Only a name that is not there, or is no longer a directory, is not the tree the host recorded.
/// Every other answer shows no move: a folder the host may not search, a right that came back
/// between the two opens, on Unix a mount whose server stopped, a limit of open descriptors. One
/// case is not told from those: a folder that the host may not search, put at the recorded name of
/// a tree that moved away, reads as unreadable. On Windows a share that cannot be reached, a share
/// name that is not there and a drive that is not there answer with the kind of an absent name, so
/// such a tree reads as moved.
fn refusal_after_a_start_that_did_not_open(
    second_open: std::result::Result<(), ErrorKind>,
) -> Refusal {
    match second_open {
        Err(ErrorKind::NotFound | ErrorKind::NotADirectory) => Refusal::TreeMoved,
        _ => Refusal::TreeUnreadable,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use kr_protocol::scalars::Uuid;
    use kr_transfer::AuthorisedDirectory;

    use super::*;

    fn identity(number: u64) -> ObjectIdentity {
        ObjectIdentity {
            device: 1,
            file_id: number,
        }
    }

    fn identities(numbers: &[u64]) -> Identities {
        numbers.iter().copied().map(identity).collect()
    }

    /// The identities a session's chain names, in the order given.
    fn chain(numbers: &[u64]) -> Vec<ObjectIdentity> {
        numbers.iter().copied().map(identity).collect()
    }

    fn session(number: u8) -> SessionId {
        SessionId::new(Uuid::from_bytes([number; 16]))
    }

    /// A hold over the tree `1`, its repository `2` and a second tree `3` of the same repository
    /// that is recorded for it, whose parents are `10` and `11`.
    fn reach() -> Reach {
        Reach {
            covers: identities(&[1, 2, 3]),
            ancestors: identities(&[10, 11]),
        }
    }

    fn registry() -> Arc<WorkspaceHolds> {
        Arc::new(WorkspaceHolds::new())
    }

    /// KR-REQ-14.32: a writer of what a hold reaches is refused while the hold stands, whichever
    /// of the held tree, the repository's Git directory and another tree of the repository it
    /// writes, and proceeds when the hold is released; a writer elsewhere is never refused.
    #[test]
    fn a_writer_is_refused_where_a_hold_reaches_and_proceeds_when_it_is_released() {
        let holds = registry();
        let hold = holds.try_hold(reach()).expect("nothing is at work");
        for touched in [1, 2, 3] {
            let refused = holds
                .begin_write("a test writer", Footprint::inside(&[identity(touched)]))
                .expect_err("a hold stands where this writer would write");
            assert_eq!(
                refused.code(),
                kr_protocol::error::ErrorCode::ResourceUnavailable
            );
        }
        assert!(
            holds
                .begin_write(
                    "a test writer",
                    Footprint::inside(&[identity(4), identity(5)])
                )
                .is_ok(),
            "a writer that reaches none of it is not in the way"
        );
        hold.release();
        assert!(
            holds
                .begin_write("a test writer", Footprint::inside(&[identity(1)]))
                .is_ok(),
            "and the released hold refuses nothing"
        );
    }

    /// KR-REQ-14.32: a writer that removes a tree takes the trees recorded inside it away, so a
    /// hold on one of them refuses it, while a writer that merely writes the outer tree does not
    /// reach the inner one.
    #[test]
    fn a_removal_meets_a_hold_on_a_tree_inside_the_tree_it_removes() {
        let holds = registry();
        let _hold = holds.try_hold(reach()).expect("nothing is at work");
        assert!(
            holds
                .begin_write("a removal", Footprint::default().removing(identity(10)))
                .is_err(),
            "the tree a removal takes away holds the held one"
        );
        assert!(
            holds
                .begin_write("a write", Footprint::inside(&[identity(10)]))
                .is_ok(),
            "writing in the outer tree is not writing in the held one"
        );
    }

    /// KR-REQ-14.32: a hold is refused by a writer at work and by a live session that started
    /// where it reaches, and by a session nobody can place; a session elsewhere does not refuse
    /// it. Holds do not exclude one another.
    #[test]
    fn a_hold_is_refused_by_a_writer_or_a_session_where_it_reaches() {
        let holds = registry();
        let writer = holds
            .begin_write("a test writer", Footprint::of_git_directory(identity(2)))
            .expect("no hold stands");
        assert_eq!(
            holds.try_hold(reach()).expect_err("a writer is at work"),
            Refusal::WriterAtWork("a test writer")
        );
        drop(writer);

        let inside = holds
            .begin_session(session(1), SessionPlace::Chain(chain(&[3, 20])), None)
            .expect("no hold stands");
        let unknown = holds
            .begin_session(session(2), SessionPlace::Unknown, None)
            .expect("no hold stands");
        let elsewhere = holds
            .begin_session(session(3), SessionPlace::Chain(chain(&[30, 31])), None)
            .expect("no hold stands");
        assert_eq!(
            holds
                .try_hold(reach())
                .expect_err("a session in the tree and one nobody can place"),
            Refusal::SessionsBound(1),
            "the session that started in the tree is the one named"
        );
        drop(inside);
        assert_eq!(
            holds
                .try_hold(reach())
                .expect_err("a session nobody can place is in the way of every hold"),
            Refusal::SessionsUnplaced(1)
        );
        holds.end_session(session(2));
        let first = holds
            .try_hold(reach())
            .expect("only a session elsewhere is alive");
        let second = holds
            .try_hold(reach())
            .expect("a hold keeps writers off and excludes no other hold");
        drop((first, second, elsewhere, unknown));
    }

    /// KR-REQ-14.32: a refusal because of live sessions says which kind of session it counts, in
    /// the singular for one and the plural for more: a session that started in a tree of the
    /// repository, and a session whose place cannot be told and which counts against every hold.
    #[test]
    fn the_words_of_a_refusal_name_the_kind_of_session_and_how_many() {
        let words = |refusal: Refusal| refusal.to_string();
        let one_in_a_tree = words(Refusal::SessionsBound(1));
        assert!(one_in_a_tree.starts_with("a live session started in a tree"));
        let many_in_a_tree = words(Refusal::SessionsBound(3));
        assert!(many_in_a_tree.starts_with("3 live sessions started in trees"));
        let one_unplaced = words(Refusal::SessionsUnplaced(1));
        assert!(
            one_unplaced.starts_with("a live session's place cannot be told"),
            "{one_unplaced}"
        );
        let many_unplaced = words(Refusal::SessionsUnplaced(4));
        assert!(
            many_unplaced.starts_with("4 live sessions' places cannot be told"),
            "{many_unplaced}"
        );
        for unplaced in [&one_unplaced, &many_unplaced] {
            assert!(
                unplaced.ends_with("which may be in its repository"),
                "an unplaced session may be anywhere, and says it: {unplaced}"
            );
            assert!(
                !unplaced.contains("started in a tree"),
                "and is not said to have started in a tree: {unplaced}"
            );
        }
    }

    /// KR-REQ-14.32: a session registered with no known place counts against every hold until it
    /// is placed, once; a late placing never registers a session that has ended, and never moves
    /// a place that is known.
    #[test]
    fn a_session_is_placed_once_and_only_while_it_is_alive() {
        let holds = registry();
        holds.adopt_session(session(1), SessionPlace::Unknown);
        assert_eq!(
            holds.try_hold(reach()).expect_err("an unplaced session"),
            Refusal::SessionsUnplaced(1)
        );
        holds.place_session(session(1), SessionPlace::Chain(chain(&[30, 31])));
        drop(
            holds
                .try_hold(reach())
                .expect("the session started elsewhere"),
        );
        holds.place_session(session(1), SessionPlace::Chain(chain(&[3])));
        drop(
            holds
                .try_hold(reach())
                .expect("a place that is known is not replaced"),
        );

        holds.adopt_session(session(2), SessionPlace::Unknown);
        holds.end_session(session(2));
        holds.place_session(session(2), SessionPlace::Chain(chain(&[3])));
        assert!(
            !holds.has_session(session(2)),
            "a session that ended before it was placed stays ended"
        );
    }

    /// KR-REQ-14.32: a session whose start chain holds one identity twice (a folder that a mount
    /// shows at two places) is placed by every folder in it, so a hold over a folder above still
    /// meets it.
    #[test]
    fn a_chain_with_a_repeated_identity_still_meets_a_hold_above_it() {
        let holds = registry();
        let place = SessionPlace::Chain(chain(&[20, 20, 3, 30]));
        let session_in_the_tree = holds
            .begin_session(session(1), place, None)
            .expect("no hold stands");
        assert_eq!(
            holds
                .try_hold(reach())
                .expect_err("the session started where the hold reaches"),
            Refusal::SessionsBound(1)
        );
        drop(session_in_the_tree);
        let _hold = holds
            .try_hold(reach())
            .expect("no session is left where the hold reaches");
    }

    /// KR-REQ-14.32: a session that names no directory is placed nowhere, with nothing held, when
    /// the system does not say what the default start directory is, and no directory stands in
    /// for it. The same ask places the default's chain when the system does.
    #[test]
    fn a_session_naming_no_directory_is_placed_nowhere_when_the_system_names_no_default() {
        let (place, look) = place_by_look(None);
        assert!(
            matches!(place, SessionPlace::Chain(_)),
            "the default start is placed when the system names it: {place:?}"
        );
        assert!(look.is_some(), "and its look comes with the place");

        let _failing = kr_transfer::authority::testing::fail_the_default_start_query();
        let (place, look) = place_by_look(None);
        assert_eq!(
            place,
            SessionPlace::Unknown,
            "no directory stands in for the one the system did not name"
        );
        assert!(look.is_none(), "an unknown place holds nothing");
        assert_eq!(
            session_place_in(None),
            SessionPlace::Unknown,
            "a restart places it the same way"
        );
    }

    /// KR-REQ-14.32: a start whose folders cannot be verified is placed nowhere, while a writer in
    /// that folder and a hold over a tree there are judged by the chain they read, as always: the
    /// check belongs to the placement of a session and not to the look that writers and holds use.
    #[test]
    fn a_start_that_cannot_be_verified_is_placed_nowhere_while_its_writers_and_holds_are_judged_as_before()
     {
        let temp = tempfile::TempDir::new().expect("a directory");
        let start = temp.path().join("above").join("start");
        std::fs::create_dir_all(&start).expect("the folders are made");
        let start = start.canonicalize().expect("the folder resolves");
        let named = start.to_str().expect("a path that can be named");
        let chain = identity_chain(&start).expect("the folder can be looked at");
        assert_eq!(
            session_place_in(Some(named)),
            SessionPlace::Chain(chain.clone()),
            "the same start is placed when its folders can be verified"
        );

        let _unverifiable = the_folders_of_a_start_cannot_be_verified();
        let (place, look) = place_by_look(Some(named));
        assert_eq!(
            place,
            SessionPlace::Unknown,
            "a start whose folders cannot be verified is placed nowhere"
        );
        assert!(look.is_none(), "and nothing of its look is kept");

        assert_eq!(
            identity_chain(&start).expect("a writer's look still reads the chain"),
            chain
        );
        let writer = footprint_of_chain(identity_chain(&start).ok());
        assert!(!writer.anywhere, "a writer there does not write everywhere");
        assert_eq!(
            writer.touch,
            chain.iter().copied().collect::<Identities>(),
            "it writes the folder and every folder above it"
        );
        let parents = parents_of(named).expect("a hold's look still reads the parents");
        assert_eq!(parents, chain[1..].to_vec());
        let holds = registry();
        holds
            .try_hold(Reach {
                covers: Identities::from([chain[0]]),
                ancestors: parents.into_iter().collect(),
            })
            .expect("a hold over a tree there is granted when nothing is at work");
    }

    /// KR-REQ-14.32: a session that starts in a folder is placed by the chain of that folder,
    /// nearest first and not in the order of the identities. The folder is made so that a folder
    /// above it has the smaller identity, which a set would have put first.
    #[test]
    fn a_placement_names_the_chain_it_started_in() {
        let temp = tempfile::TempDir::new().expect("a directory");
        let start = temp.path().join("above").join("start");
        std::fs::create_dir_all(&start).expect("the folders are made");
        let start = start.canonicalize().expect("the folder resolves");

        let expected = identity_chain(&start).expect("the folder can be looked at");
        assert!(
            expected.first() != expected.iter().min(),
            "the fixture puts a folder above the start before it in a sorted chain"
        );
        let (place, look) = place_by_look(start.to_str());
        assert_eq!(
            place,
            SessionPlace::Chain(expected),
            "the place is the chain, in the order the climb gave it"
        );
        assert!(
            look.is_some(),
            "the look that placed it comes with the place"
        );
    }

    /// KR-REQ-14.32: a registered chain is handed back as it was given, repeats and order kept, and
    /// it meets a hold whose covers hold any one of its entries and no other.
    #[test]
    fn a_session_placed_by_a_list_with_a_repeat_keeps_it_and_meets_a_hold_by_any_entry() {
        let holds = registry();
        let given = chain(&[20, 20, 3, 30]);
        let _registered = holds
            .begin_session(session(1), SessionPlace::Chain(given.clone()), None)
            .expect("no hold stands");
        assert_eq!(
            holds.placed(session(1)),
            Some(SessionPlace::Chain(given.clone())),
            "the list comes back as it went in"
        );
        assert_eq!(
            holds.placed(session(2)),
            None,
            "an unregistered session has no place"
        );

        let place = SessionPlace::Chain(given);
        for number in [20, 3, 30] {
            let reach = Reach {
                covers: identities(&[number]),
                ancestors: Identities::new(),
            };
            assert!(
                session_meets(&place, &reach),
                "a hold over {number} meets it"
            );
        }
        let unrelated = Reach {
            covers: identities(&[99]),
            ancestors: identities(&[20]),
        };
        assert!(
            !session_meets(&place, &unrelated),
            "a hold over another folder does not, whatever stands above it"
        );
    }

    /// KR-REQ-14.32: a session is refused where a hold stands, and registers nowhere; one that
    /// is registered ends with its guard unless it is kept, so an exit before a process can run
    /// leaves no session behind.
    #[test]
    fn a_session_registration_ends_with_its_guard_unless_it_is_kept() {
        let holds = registry();
        let hold = holds.try_hold(reach()).expect("nothing is at work");
        assert!(
            holds
                .begin_session(session(1), SessionPlace::Chain(chain(&[1])), None)
                .is_err()
        );
        assert!(
            !holds.has_session(session(1)),
            "a refused session registers nothing"
        );
        drop(hold);

        let dropped = holds
            .begin_session(session(1), SessionPlace::Chain(chain(&[1])), None)
            .expect("no hold stands");
        assert!(holds.has_session(session(1)));
        drop(dropped);
        assert!(
            !holds.has_session(session(1)),
            "an exit before a process runs leaves nothing registered"
        );

        let kept = holds
            .begin_session(session(1), SessionPlace::Chain(chain(&[1])), None)
            .expect("no hold stands");
        kept.keep();
        assert!(holds.has_session(session(1)), "a kept registration stays");
        holds.end_session(session(1));
        assert!(!holds.has_session(session(1)));
    }

    /// KR-REQ-14.32: a hold ends at its bound whatever its holder does, the end is permanent, and
    /// releasing a hold that ended never releases a later one.
    #[test]
    fn a_hold_ends_at_its_bound_and_never_holds_again() {
        let base = Instant::now();
        let offset = Arc::new(AtomicU64::new(0));
        let moved = Arc::clone(&offset);
        let holds = Arc::new(WorkspaceHolds::on(Arc::new(move || {
            base + Duration::from_secs(moved.load(Ordering::SeqCst))
        })));
        let first = holds.try_hold(reach()).expect("nothing is at work");
        assert!(first.holding());
        offset.store(HOLD_BOUND.as_secs() - 1, Ordering::SeqCst);
        assert!(first.holding(), "it holds until its bound");
        assert!(
            holds
                .begin_write("a test writer", Footprint::inside(&[identity(1)]))
                .is_err()
        );

        offset.store(HOLD_BOUND.as_secs(), Ordering::SeqCst);
        assert!(!first.holding(), "and not at it");
        let writer = holds
            .begin_write("a test writer", Footprint::inside(&[identity(1)]))
            .expect("a writer is no longer turned away");
        assert_eq!(
            holds
                .try_hold(reach())
                .expect_err("the writer that went ahead is at work"),
            Refusal::WriterAtWork("a test writer")
        );
        drop(writer);

        let later = holds.try_hold(reach()).expect("nothing is at work now");
        assert_ne!(first.grant_id(), later.grant_id());
        first.release();
        assert!(
            later.holding(),
            "releasing a hold that ended releases nothing of a later one"
        );
        assert!(!first.holding(), "and the one that ended holds no more");
    }

    /// KR-REQ-14.32: a hold is widened over the other trees of its repository only when nothing
    /// writes them and no session is alive in them, and a widening that is turned away leaves the
    /// hold as it was; a hold that ended cannot be widened.
    #[test]
    fn a_hold_is_widened_only_over_trees_nothing_writes() {
        let holds = registry();
        let first = Reach {
            covers: identities(&[1, 2]),
            ancestors: identities(&[10]),
        };

        let hold = holds.try_hold(first.clone()).expect("nothing is at work");
        assert!(
            holds
                .begin_write("a test writer", Footprint::inside(&[identity(3)]))
                .is_ok(),
            "the tree about to be added is not held yet"
        );
        hold.widen(identities(&[4]), identities(&[30]))
            .expect("nothing is in the added tree");
        assert!(
            holds
                .begin_write("a test writer", Footprint::inside(&[identity(4)]))
                .is_err(),
            "and the added tree is held"
        );
        assert!(
            holds
                .begin_write("a removal", Footprint::default().removing(identity(30)))
                .is_err(),
            "and a removal of a directory above the added tree is turned away"
        );
        drop(hold);

        let hold = holds.try_hold(first.clone()).expect("nothing is at work");
        let writer = holds
            .begin_write("a test writer", Footprint::inside(&[identity(3)]))
            .expect("the tree is not held yet");
        assert_eq!(
            hold.widen(identities(&[3]), Identities::new()),
            Err(Refusal::WriterAtWork("a test writer")),
            "a writer came to the tree between the grant and the widening"
        );
        assert!(
            holds
                .begin_write("a test writer", Footprint::inside(&[identity(1)]))
                .is_err(),
            "the hold stands as it was"
        );
        drop(writer);
        let session_there = holds
            .begin_session(session(1), SessionPlace::Chain(chain(&[3, 20])), None)
            .expect("the tree is not held yet");
        assert_eq!(
            hold.widen(identities(&[3]), Identities::new()),
            Err(Refusal::SessionsBound(1)),
            "a session began in the tree between the grant and the widening"
        );
        drop(session_there);
        hold.widen(identities(&[3]), Identities::new())
            .expect("nothing is there any more");
        drop(hold);

        let base = Instant::now();
        let offset = Arc::new(AtomicU64::new(0));
        let moved = Arc::clone(&offset);
        let holds = Arc::new(WorkspaceHolds::on(Arc::new(move || {
            base + Duration::from_secs(moved.load(Ordering::SeqCst))
        })));
        let hold = holds.try_hold(first).expect("nothing is at work");
        offset.store(HOLD_BOUND.as_secs(), Ordering::SeqCst);
        assert_eq!(
            hold.widen(identities(&[3]), Identities::new()),
            Err(Refusal::Lapsed)
        );
    }

    /// KR-REQ-14.32: a writer whose place nobody can say is in the way of every hold, and every
    /// hold is in the way of it.
    #[test]
    fn a_writer_nobody_can_place_is_in_the_way_of_every_hold() {
        let holds = registry();
        let writer = holds
            .begin_write("a test writer", Footprint::everywhere())
            .expect("no hold stands");
        assert_eq!(
            holds
                .try_hold(reach())
                .expect_err("it may be writing there"),
            Refusal::WriterAtWork("a test writer")
        );
        drop(writer);
        let _hold = holds.try_hold(reach()).expect("nothing is at work");
        assert!(
            holds
                .begin_write("a test writer", Footprint::everywhere())
                .is_err()
        );
    }

    /// KR-REQ-14.32: the chain of a directory holds its own identity and that of every directory
    /// above it, on every platform, and a name that does not exist yet stands for the directory it
    /// would be in.
    #[test]
    fn a_directorys_chain_holds_its_own_identity_and_every_parent_above_it() {
        let temp = tempfile::TempDir::new().expect("a directory");
        let real = std::fs::canonicalize(temp.path()).expect("it resolves");
        let inner = real.join("a").join("b");
        std::fs::create_dir_all(&inner).expect("two directories");
        let environment = kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([9; 16]));
        let identity_of = |path: &Path| {
            AuthorisedDirectory::open_root(environment, path)
                .expect("it opens")
                .identity()
        };

        let chain = identity_chain(&inner).expect("the directory opens");
        assert_eq!(chain[0], identity_of(&inner));
        assert!(chain.contains(&identity_of(&real.join("a"))));
        assert!(chain.contains(&identity_of(&real)), "the directory above");
        assert_eq!(
            identity_chain(&inner.join("missing")).expect("its parent opens")[0],
            chain[0],
            "a name that is not there yet stands for the directory it would be in"
        );
    }

    /// KR-REQ-14.32: a writer of a directory that could not be opened writes anywhere, and one of a
    /// directory that opened writes it and the directories above it.
    #[test]
    fn a_directory_that_could_not_be_opened_is_written_anywhere() {
        assert!(footprint_of_chain(None).anywhere);
        let placed = footprint_of_chain(Some(vec![identity(1), identity(2)]));
        assert!(!placed.anywhere);
        assert_eq!(placed.touch, identities(&[1, 2]));
    }

    /// Gives a directory its usual mode back when dropped, so that the folder it is in can be
    /// removed.
    #[cfg(unix)]
    struct Searchable(PathBuf);

    #[cfg(unix)]
    impl Drop for Searchable {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;

            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    /// Makes the unit case on this thread do `act` between the daemon's open of a start and its
    /// climb, once.
    #[cfg(unix)]
    fn between_the_open_and_the_climb(act: impl FnMut(&Path) + 'static) {
        AFTER_THE_OPEN.with(|slot| *slot.borrow_mut() = Some(Box::new(act)));
    }

    /// KR-REQ-14.32: a daemon's climb that cannot read a step above the start places nothing, and
    /// no chain is made from the names instead: a folder above the start's parent loses the right
    /// to be searched after the start was opened, and a step made to fail with every permission as
    /// it was; the names would give a chain both times, and the look reads none. Where the probe
    /// gets through, a mode stops nothing, and the first half then stands down and says so.
    #[cfg(unix)]
    #[test]
    fn a_daemon_climb_that_cannot_read_a_step_reads_unknown_and_not_a_name() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let temp = tempfile::TempDir::new().expect("a directory");
        let real = std::fs::canonicalize(temp.path()).expect("it resolves");
        let start = real.join("a").join("b").join("c");
        std::fs::create_dir_all(&start).expect("three directories");
        let environment = kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([9; 16]));
        let above_the_parent = real.join("a");
        let by_name: Vec<ObjectIdentity> = start
            .ancestors()
            .map(|path| {
                let found = std::fs::metadata(path).expect("a directory on the way up");
                ObjectIdentity {
                    device: found.dev(),
                    file_id: found.ino(),
                }
            })
            .collect();
        assert!(by_name.len() > 3, "the names give a chain");
        // The start, its parent and the folder above that, which no mount of a system's own
        // layout stands between.
        let nearest = |read: std::result::Result<Vec<ObjectIdentity>, ChainStop>| {
            read.map(|chain| chain[..3].to_vec())
        };
        assert_eq!(
            nearest(identity_chain(&start)),
            Ok(by_name[..3].to_vec()),
            "with nothing in the way the look reads the chain the names give"
        );

        // The real condition: at the hook, a folder above the start's parent may no longer be
        // searched.
        let _restored = Searchable(above_the_parent.clone());
        std::fs::set_permissions(&above_the_parent, std::fs::Permissions::from_mode(0o000))
            .expect("takes the right away");
        let kept_out = match std::fs::metadata(above_the_parent.join("b")) {
            Ok(_) => false,
            Err(error) if error.kind() == ErrorKind::PermissionDenied => true,
            Err(error) => panic!("the probe failed for a reason that is not the right: {error}"),
        };
        std::fs::set_permissions(&above_the_parent, std::fs::Permissions::from_mode(0o700))
            .expect("gives it back");
        if kept_out {
            let locked = above_the_parent.clone();
            between_the_open_and_the_climb(move |_| {
                std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
                    .expect("takes the right away at the hook");
            });
            assert_eq!(
                identity_chain(&start),
                Err(ChainStop::ClimbStopped),
                "a step that cannot be made places nothing"
            );
        } else {
            kr_ipc::testing::stand_down(
                "NOT RUN: the probe got through, so the account's rights do not bind here: the \
                 assertions that a climb stops at a folder that may not be searched did not run",
            );
        }
        std::fs::set_permissions(&above_the_parent, std::fs::Permissions::from_mode(0o700))
            .expect("gives it back");

        // The fallback test: the step above the start's parent fails and every permission stays.
        let opened = AuthorisedDirectory::open_root(environment, &start).expect("opens");
        let failing = kr_transfer::authority::testing::fail_a_climb_step(opened.identity(), 1);
        assert_eq!(
            identity_chain(&start),
            Err(ChainStop::ClimbStopped),
            "the look reads no chain, though the names still give {by_name:?}"
        );
        drop(failing);
        assert_eq!(
            nearest(identity_chain(&start)),
            Ok(by_name[..3].to_vec()),
            "the step fails once"
        );
    }

    /// KR-REQ-14.32: a start the host may read and not enter is not opened, so the look is
    /// unknown and the moment between the open and the climb is never reached. An open that only
    /// asked to see the folder would open it, and the search right that comes back at that moment
    /// would then give a chain. The probe is a file made before the right is taken away: a refusal
    /// of the right to search the folder it is in is what shows the right is kept from this
    /// account, and the case stands down and says so only where the probe is reached anyway, as it
    /// is for the superuser. Any other error fails the set-up.
    #[cfg(unix)]
    #[test]
    fn a_start_that_may_be_read_and_not_entered_is_not_opened() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::TempDir::new().expect("a directory");
        let start = std::fs::canonicalize(temp.path())
            .expect("it resolves")
            .join("start");
        std::fs::create_dir(&start).expect("a directory");
        let probe = start.join("probe");
        std::fs::write(&probe, b"probe").expect("a file to reach through the folder");
        let _restored = Searchable(start.clone());
        std::fs::set_permissions(&start, std::fs::Permissions::from_mode(0o600))
            .expect("takes the search right away");
        match std::fs::metadata(&probe) {
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {}
            Ok(_) => {
                kr_ipc::testing::stand_down(
                    "NOT RUN: the probe got through, so the account's rights do not bind here: the \
                     assertion that a start the host may not enter is not opened did not run",
                );
                return;
            }
            Err(error) => panic!("the probe failed for a reason that is not the right: {error}"),
        }
        let reached = std::rc::Rc::new(std::cell::Cell::new(false));
        let (seen, locked) = (reached.clone(), start.clone());
        between_the_open_and_the_climb(move |_| {
            seen.set(true);
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))
                .expect("gives the search right back at the hook");
        });
        assert_eq!(identity_chain(&start), Err(ChainStop::NothingOpens));
        assert!(!reached.get(), "the start was opened, and the climb began");
    }

    /// KR-REQ-14.32: a tree whose start did not open is refused as moved only where the second
    /// open says that its name is not there or is not a directory; every other answer, the
    /// success of a right that came back included, shows no move and reads as unreadable.
    #[test]
    fn a_tree_whose_start_did_not_open_is_moved_only_where_its_name_is_absent_or_no_directory() {
        for (second_open, refusal) in [
            (Err(ErrorKind::NotFound), Refusal::TreeMoved),
            (Err(ErrorKind::NotADirectory), Refusal::TreeMoved),
            (Err(ErrorKind::PermissionDenied), Refusal::TreeUnreadable),
            (Err(ErrorKind::Other), Refusal::TreeUnreadable),
            (Ok(()), Refusal::TreeUnreadable),
        ] {
            assert_eq!(
                refusal_after_a_start_that_did_not_open(second_open),
                refusal,
                "{second_open:?}"
            );
        }
    }
}
