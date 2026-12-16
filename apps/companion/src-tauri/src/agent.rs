//! The agent methods, on the session's own worker.
//!
//! A session's agent belongs to its worker. The worker's broker holds the binding, the semantic
//! history and the pending approvals, and it checks every caller's rights itself. The control
//! daemon on this machine does not carry these methods for this computer, so the application
//! reaches each session's worker over a link of its own, opened the way a raw terminal view opens
//! one ([`crate::worker::reach`]): the worker proves it holds its descriptor's key before anything
//! else crosses the link. A prompt that names a draft is the one call that does not travel here:
//! the draft and its attachments are the control daemon's, so that prompt goes through it, which
//! records where the attachments go before it passes the prompt to the worker.
//!
//! One link is held for each session and every agent call about that session goes over it, so a
//! mutation and the read that follows it travel the same connection. The client library keeps the
//! correlation, the action identifiers and the receipts on it, exactly as it does on the control
//! daemon's connection. A link that fails is let go, and the next call opens another: a worker that
//! restarted has published a new descriptor, and a session that has ended has none.
//!
//! A phone has no descriptor to read: a session of the host it is paired with is reached over a
//! connection to that host, opened for the session under one grant ([`crate::standing`]). The
//! calls are the same, and a command that names an opening goes over that opening's link. A
//! mutation under a share names the share.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kr_client::{ClientError, Session};
use kr_ipc::paths::EnvironmentPaths;
use kr_protocol::agent::AgentMutationTarget;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::ErrorCode;
use kr_protocol::gateway::PendingResource;
use kr_protocol::ids::{
    ActionId, AgentBindingRevision, ApplicationInstanceId, CapabilityId, EnvironmentId, GrantId,
    SessionEpoch, SessionId,
};
use kr_protocol::local::LocalBuild;
use kr_protocol::method::Method;
use kr_protocol::projection::{AgentInstanceList, AgentResourceSnapshotContinuation};
use kr_protocol::recovery::{
    AgentInstancesParams, AgentInstancesResult, EventsSnapshotParams, EventsSnapshotResult,
};
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_protocol::worker::WorkerDescriptor;
use serde::Serialize;

use crate::connection::{HeldAs, Unopened};
use crate::error::{CommandError, Result};
use crate::standing::{Flight, Leased, PairedLinks};
use crate::state::AppState;
use crate::terminal::Locate;
use crate::worker::Unreached;

/// How long opening a link may take before the call that needed it is refused.
///
/// A worker that accepts the connection and never proves its key would otherwise hold the call,
/// and every call after it for the same session, for as long as it liked.
const OPEN_DEADLINE: Duration = Duration::from_secs(10);

/// The most pages one read of a session's pending resources follows.
///
/// A page is bounded by one control frame, so this bounds the read at far more resources than a
/// session holds, and a host that answered with a continuation for ever still ends the read.
const MAX_RESOURCE_PAGES: usize = 256;

/// How many times one read of the pending resources starts again after the host let the snapshot
/// it was continuing go.
const MAX_RESOURCE_RESTARTS: usize = 2;

/// One session's link, and the worker it reaches.
pub(crate) struct Link {
    pub(crate) session: Session,
    /// The environment, the session and its epoch: what a mutation on this link is about.
    pub(crate) ids: crate::standing::LinkIds,
    /// The share a link opened on a paired host acts under, which every mutation on it names. None
    /// for a link to a worker on this machine and for one that acts under the device's pairing.
    pub(crate) grant_id: Option<GrantId>,
    /// The build the worker stated when the link was made, when it stated one.
    pub(crate) build: Option<kr_protocol::local::LocalBuild>,
    /// What the worker stated it serves when the link was made. None for a link to a host this
    /// device is paired with, where no worker answered the hello and the host's own daemon says
    /// what it serves.
    pub(crate) capabilities: Option<CanonicalSet<CapabilityId>>,
    /// The mutations in flight on this link.
    pub(crate) flight: Flight,
}

impl Link {
    /// A link to a worker on this machine, which proved the descriptor's key.
    fn local(
        session: Session,
        descriptor: &WorkerDescriptor,
        build: Option<LocalBuild>,
        capabilities: CanonicalSet<CapabilityId>,
    ) -> Self {
        Self {
            session,
            ids: crate::standing::LinkIds {
                environment_id: descriptor.environment_id,
                session_id: descriptor.session_id,
                session_epoch: descriptor.session_epoch,
            },
            grant_id: None,
            build,
            capabilities: Some(capabilities),
            flight: Flight::default(),
        }
    }

    /// A link to a session of a host this device is paired with, opened under `grant_id` when that
    /// is a share.
    pub(crate) fn paired(
        session: Session,
        environment_id: EnvironmentId,
        session_id: SessionId,
        session_epoch: SessionEpoch,
        grant_id: Option<GrantId>,
    ) -> Self {
        Self {
            session,
            ids: crate::standing::LinkIds {
                environment_id,
                session_id,
                session_epoch,
            },
            grant_id,
            build: None,
            capabilities: None,
            flight: Flight::default(),
        }
    }

    /// Whether the worker this link reaches stated that it serves `capability`, or None when no
    /// worker answered the hello on this link.
    pub(crate) fn states(&self, capability: &str) -> Option<bool> {
        let capability = CapabilityId::new(capability).ok()?;
        self.capabilities
            .as_ref()
            .map(|stated| stated.contains(&capability))
    }

    /// The target of a mutation on this link about `instance` at the binding revision `binding`.
    pub(crate) fn target(
        &self,
        instance: Option<ApplicationInstanceId>,
        binding: Option<AgentBindingRevision>,
    ) -> ActionTarget {
        ActionTarget {
            environment_id: self.ids.environment_id,
            session_id: Nullable::some(self.ids.session_id),
            session_epoch: Nullable::some(self.ids.session_epoch),
            application_instance_id: Nullable(instance),
            agent_binding_revision: Nullable(binding),
        }
    }
}

/// The place one session's link is held.
///
/// The link is readable at any moment, whether or not a call is opening one: a look at the links
/// held does not wait for an open, which can take as long as [`OPEN_DEADLINE`], and a link that
/// ended is let go whatever else goes on for the session. What the calls for the session take
/// turns with is the open alone, so that they open one link between them.
#[derive(Default)]
struct Slot {
    /// Held for the length of an open.
    opening: tokio::sync::Mutex<()>,
    /// The link held now.
    held: Mutex<Option<Arc<Link>>>,
}

impl Slot {
    /// The link held now, if any.
    fn link(&self) -> Option<Arc<Link>> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The links this application holds to its sessions' workers, one for each session.
pub struct WorkerLinks {
    locate: Locate,
    held: Mutex<BTreeMap<SessionId, Arc<Slot>>>,
}

/// A session's live agent instances and the resources its broker is still arbitrating.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SessionAgents {
    /// The instances, as the session keeps them.
    pub instances: AgentInstanceList,
    /// Every pending resource, from every page of one snapshot of the broker's state.
    pub resources: Vec<PendingResource>,
}

impl WorkerLinks {
    /// The links to the workers of the host on this machine.
    #[must_use]
    pub fn local() -> Self {
        Self::with(Arc::new(crate::worker::this_machine))
    }

    /// The links to the workers of the host whose environment `paths` names.
    #[must_use]
    pub fn at(paths: EnvironmentPaths) -> Self {
        Self::with(Arc::new(move || Ok(paths.clone())))
    }

    pub(crate) fn with(locate: Locate) -> Self {
        Self {
            locate,
            held: Mutex::default(),
        }
    }

    /// Calls a read method on `session_id`'s worker.
    ///
    /// `opening` is the token of the session screen the call belongs to; on a host this device is
    /// paired with it names the link the call goes over, and a call with none goes over the
    /// session's ambient link. On this machine's own host it is not used.
    ///
    /// # Errors
    ///
    /// Returns why the worker could not be reached, or the worker's own refusal.
    pub async fn read<P, R>(
        &self,
        state: &AppState,
        session_id: SessionId,
        opening: Option<&str>,
        method: Method,
        params: &P,
    ) -> Result<R>
    where
        P: Serialize + ?Sized,
        R: kr_protocol::wire::WireMessage,
    {
        let link = self.link(state, session_id, opening).await?;
        let answer = link.session.read(method, params).await;
        self.settle(state, session_id, link.link(), answer)
    }

    /// Reads what the host recorded of one action, on the session's own link, and lets a definite
    /// record settle the action in that link's book.
    ///
    /// An action whose outcome nobody knew stays in the book until the host's record says what
    /// became of it; without this a client that asked, and was told, would go on counting it.
    ///
    /// # Errors
    ///
    /// Returns why the worker could not be reached, or the worker's own refusal.
    pub async fn read_receipt(
        &self,
        state: &AppState,
        session_id: SessionId,
        opening: Option<&str>,
        params: &kr_protocol::receipt::ActionReadParams,
        paired_draft: bool,
    ) -> Result<kr_protocol::receipt::ActionReadResult> {
        use crate::paired_drafts::Delivery;
        let delivery = if paired_draft {
            Some(
                Delivery::for_read(state, session_id, opening)
                    .await
                    .ok_or_else(Delivery::unverified)?,
            )
        } else {
            None
        };
        let link = self
            .link_of_action(state, session_id, opening, params.action_id)
            .await?;
        if let Some(mut delivery) = delivery {
            if params.session_id != Some(session_id) {
                return Err(Delivery::unverified());
            }
            if !delivery.observe(&link, params.action_id)? {
                return Err(delivery.missing(link.link()).await);
            }
            let answer = link
                .session
                .read_receipt_checked(params, |receipt| {
                    delivery.verifies(params.action_id, receipt)
                })
                .await;
            let read = self.settle(state, session_id, link.link(), answer)?;
            // Release the lease before a later edit or bind can delay local cleanup.
            let worker = Arc::clone(link.link());
            drop(link);
            delivery
                .retire(&worker, params.action_id, &read.receipt)
                .await?;
            return Ok(read);
        }
        let answer = link.session.read_receipt(params).await;
        self.settle(state, session_id, link.link(), answer)
    }

    /// Lets the link that answered `action_id` stop counting it as unresolved.
    ///
    /// The link is found as the receipt's read finds it ([`Self::read_receipt`]).
    ///
    /// # Errors
    ///
    /// Returns why the link could not be reached.
    pub async fn settle_action(
        &self,
        state: &AppState,
        session_id: SessionId,
        opening: Option<&str>,
        action_id: ActionId,
    ) -> Result<()> {
        let link = self
            .link_of_action(state, session_id, opening, action_id)
            .await?;
        link.session.settle(action_id).await;
        Ok(())
    }

    /// The link a receipt read or a release for `action_id` goes to.
    ///
    /// Over a paired host, a call that names no opening goes to the link the action was answered
    /// on while that link lives, and not to whichever link the session has now: a screen that opens
    /// after the answer has a link of its own, and its book does not hold the action. Where that
    /// link has ended, or the call names an opening, the link is found as every agent call finds
    /// it.
    ///
    /// # Errors
    ///
    /// Returns why the link could not be reached.
    async fn link_of_action(
        &self,
        state: &AppState,
        session_id: SessionId,
        opening: Option<&str>,
        action_id: ActionId,
    ) -> Result<Leased> {
        if opening.is_none()
            && state.paired_context()?.is_some()
            && let Some(answered) = state
                .paired_links()
                .answering_link(session_id, action_id)
                .await
        {
            return Ok(answered);
        }
        self.link(state, session_id, opening).await
    }

    /// Submits one agent mutation to the worker of the session `about` names, about its instance at
    /// the binding revision it names, and waits for the worker to settle it. `expected` is the
    /// request's subject preconditions.
    ///
    /// The target is the worker's own: its environment, its session at its epoch, and the instance
    /// and revision the parameters name. The page supplies the parameters and nothing about the
    /// envelope, so the two can never name different things. A mutation on a link opened under a
    /// share names the share.
    ///
    /// # Errors
    ///
    /// Returns why the worker could not be reached, or what the client library returns for the
    /// submission, [`ClientError::SubmissionUncertain`] among it.
    pub async fn mutate<E, P>(
        &self,
        state: &AppState,
        opening: Option<&str>,
        about: AgentMutationTarget,
        method: Method,
        expected: &E,
        params: &P,
    ) -> Result<std::result::Result<kr_client::Settled, ClientError>>
    where
        E: Serialize + ?Sized,
        P: Serialize + ?Sized,
    {
        let session_id = about.subject.session_id;
        let link = self.link(state, session_id, opening).await?;
        let target = link.target(
            Some(about.subject.application_instance_id),
            Some(about.binding_revision),
        );
        target
            .validate()
            .map_err(|error| CommandError::invalid(error.to_string()))?;
        let answer = self
            .submit(link.link(), method, target, expected, params)
            .await;
        if answer.as_ref().is_err_and(ends_the_link) {
            self.forget(state, session_id, link.link());
        }
        Ok(answer)
    }

    /// Submits one mutation on `link`, counted in flight until the worker has answered, naming the
    /// share the link acts under.
    pub(crate) async fn submit<E, P>(
        &self,
        link: &Arc<Link>,
        method: Method,
        target: ActionTarget,
        expected: &E,
        params: &P,
    ) -> std::result::Result<kr_client::Settled, ClientError>
    where
        E: Serialize + ?Sized,
        P: Serialize + ?Sized,
    {
        let _flying = Flight::enter(link);
        link.session
            .mutate(
                method,
                target,
                link.grant_id,
                expected,
                params,
                crate::commands::MUTATION_TTL,
            )
            .await
    }

    /// Reads `session_id`'s live agent instances and every resource its broker is arbitrating.
    ///
    /// The resources come in pages of one snapshot; every page is read before anything is
    /// answered, so the answer is one state rather than parts of two. A snapshot the host let go
    /// part way through is started again.
    ///
    /// On this machine the snapshot is `events.snapshot` on the worker. On a host this device is
    /// paired with it is `agent.instances`, which carries no screen and so is served to a share
    /// that does not include the live screen; a worker of level 0.71 or earlier does not serve it,
    /// and where the grant includes the screen the snapshot is read instead.
    ///
    /// # Errors
    ///
    /// Returns why the worker could not be reached, or the worker's own refusal.
    pub async fn agents(
        &self,
        state: &AppState,
        session_id: SessionId,
        opening: Option<&str>,
    ) -> Result<SessionAgents> {
        let paired = state.paired_context()?.is_some();
        let mut restarts = 0;
        // Whether a page of the instances read was refused for a worker of level 0.71 or earlier,
        // in which case the snapshot is what is read.
        let mut snapshot_instead = !paired;
        let mut fell_back = false;
        'snapshot: loop {
            let mut instances = None;
            let mut resources = Vec::new();
            let mut from = None;
            for _ in 0..MAX_RESOURCE_PAGES {
                let link = self.link(state, session_id, opening).await?;
                let answer: std::result::Result<(AgentInstanceList, _), ClientError> =
                    if snapshot_instead {
                        let params = EventsSnapshotParams {
                            session_id,
                            agent_resources_from: Nullable(from.clone()),
                        };
                        link.session
                            .read::<_, EventsSnapshotResult>(Method::EventsSnapshot, &params)
                            .await
                            .map(|page| (page.agent_instances, page.agent_resources))
                    } else {
                        let params = AgentInstancesParams {
                            session_id,
                            agent_resources_from: Nullable(from.clone()),
                        };
                        link.session
                            .read::<_, AgentInstancesResult>(Method::AgentInstances, &params)
                            .await
                            .map(|page| (page.agent_instances, page.agent_resources))
                    };
                let (page_instances, page_resources) = match answer {
                    Err(error)
                        if lets_the_snapshot_go(&error) && restarts < MAX_RESOURCE_RESTARTS =>
                    {
                        restarts += 1;
                        continue 'snapshot;
                    }
                    // A worker built before the read existed. Where the grant includes the screen
                    // the snapshot has the same members; otherwise the person is told.
                    Err(ClientError::Host(refusal))
                        if !snapshot_instead
                            && refusal.code == ErrorCode::UnsupportedCapability =>
                    {
                        // Removed once no running worker predates the `agent.instances/1` capability.
                        snapshot_instead = true;
                        fell_back = true;
                        continue 'snapshot;
                    }
                    // The snapshot also carries the screen, which a share without it is refused:
                    // that share can read a conversation only from a worker that serves the
                    // agents alone.
                    Err(ClientError::Host(refusal))
                        if fell_back && refusal.code == ErrorCode::PermissionDenied =>
                    {
                        return Err(CommandError::stated(
                            ErrorCode::UnsupportedCapability,
                            "This session's worker is of an earlier build than its host, and this \
                             share does not include the live screen. Update the session to read \
                             its conversation.",
                        ));
                    }
                    other => self.settle(state, session_id, link.link(), other)?,
                };
                // The instances are the read's own, taken with its first page.
                let listed = instances.get_or_insert(page_instances);
                resources.extend(page_resources.resources);
                match page_resources.continue_after.0 {
                    None => {
                        return Ok(SessionAgents {
                            instances: listed.clone(),
                            resources,
                        });
                    }
                    Some(after_resource_id) => {
                        from = Some(AgentResourceSnapshotContinuation {
                            snapshot_id: page_resources.snapshot_id,
                            after_resource_id,
                        });
                    }
                }
            }
            return Err(CommandError::unavailable(
                "This session's pending requests did not fit the pages one read follows.",
            ));
        }
    }

    /// Reads `session_id`'s launch surface: whether a launch could be made at its root editor now.
    ///
    /// A link to a worker on this machine knows what the worker stated, so a worker that does not
    /// state that it serves the read is not asked, and the host does not take its refusal of a
    /// method it does not list for a missing right. On a host this device is paired with, no worker
    /// answered the hello, so the read goes to the host. Its daemon forwards the read to the worker
    /// and does not refuse it for a worker that states no capability. A daemon of an earlier release
    /// refuses it for such a worker as an unsupported capability, and one that does not list the
    /// method refuses it as unlisted, which the client library tells from a withdrawn right by
    /// asking for what the same right reads. A refusal of either kind is the answer that the read is
    /// not served.
    ///
    /// # Errors
    ///
    /// Returns why the worker could not be reached, or the host's own refusal.
    pub async fn launch_surface(
        &self,
        state: &AppState,
        session_id: SessionId,
        opening: Option<&str>,
    ) -> Result<(
        kr_client::LaunchSurfaceRead,
        Option<crate::launch::ContactQuote>,
    )> {
        let link = self.link(state, session_id, opening).await?;
        let contact = if link.capabilities.is_some() {
            Some(crate::launch::ContactQuote::LOCAL)
        } else {
            opening
                .and_then(|token| {
                    state.paired_links().shortcut_contact(
                        session_id,
                        token,
                        link.link(),
                        state.contact_owner().shortcuts(),
                    )
                })
                .and_then(|contact| contact.quote())
        };
        let answer = match link.states(kr_protocol::local::SHELL_LAUNCH_SURFACE_READ) {
            Some(false) => return Ok((kr_client::LaunchSurfaceRead::NotServed, None)),
            Some(true) => link
                .session
                .read::<_, kr_protocol::root::ShellLaunchSurfaceResult>(
                    Method::ShellLaunchSurface,
                    &kr_protocol::root::ShellLaunchSurfaceParams { session_id },
                )
                .await
                .map(kr_client::LaunchSurfaceRead::Served),
            None => link.session.read_launch_surface(session_id).await,
        };
        self.settle(state, session_id, link.link(), answer)
            .map(|answer| (answer, contact))
    }

    /// Reads one page of the pictures the host lists for `session_id`, on the link of the opening
    /// the call names, so that the list is read under the grant that opening acts under.
    ///
    /// The host's daemon serves the list and not the session's worker, so no worker is asked. A host
    /// of a release that does not list the pictures answers that the read is not served.
    ///
    /// # Errors
    ///
    /// Returns why the host could not be reached, or the host's own refusal.
    pub async fn session_images(
        &self,
        state: &AppState,
        session_id: SessionId,
        opening: Option<&str>,
        params: &kr_protocol::transfer::SessionImagesParams,
    ) -> Result<kr_client::SessionImagesRead> {
        let link = self.link(state, session_id, opening).await?;
        let answer = link.session.read_session_images(params).await;
        self.settle(state, session_id, link.link(), answer)
    }

    /// Whether `session_id`'s worker on this machine is the one that serves it: whether it has
    /// published a descriptor here, rather than having ended, when the host's archive serves it.
    ///
    /// # Errors
    ///
    /// Returns why the host or the descriptor could not be read.
    pub fn serves(&self, session_id: SessionId) -> Result<bool> {
        let paths = (self.locate)().map_err(CommandError::unavailable)?;
        crate::worker::publishes(&paths, session_id).map_err(CommandError::unavailable)
    }

    /// How many sessions this application holds a link to on this machine.
    #[must_use]
    pub fn held(&self) -> usize {
        self.lock()
            .values()
            .filter(|slot| slot.link().is_some())
            .count()
    }

    /// The actions the link held for `session_id` still counts as unresolved, or none when no link
    /// is held. For a test of what the link's book keeps.
    #[doc(hidden)]
    pub async fn unsettled(&self, session_id: SessionId) -> Option<Vec<ActionId>> {
        let link = self.lock().get(&session_id)?.link()?;
        let held = link.session.submitted_actions().await;
        Some(held.into_iter().map(|each| each.action_id).collect())
    }

    /// How many links [`Self::held_for`] finds for `session_id`. For a test of the route it takes.
    #[doc(hidden)]
    #[must_use]
    pub fn held_for_count(&self, state: &AppState, session_id: SessionId) -> usize {
        self.held_for(state, session_id).len()
    }

    /// Every link held for `session_id` now, none of them opened for the asking: the books of
    /// these are where the sends made for the session are held.
    ///
    /// On this machine's own host that is the link over the worker's descriptor, if one is held. On
    /// a host this device is paired with it is the link of the session's opening, which may act
    /// under a share, and its ambient link, which acts under the pairing. A link a call is still
    /// opening is not held yet and has no book, so nothing waits for it.
    pub(crate) fn held_for(&self, state: &AppState, session_id: SessionId) -> Vec<Arc<Link>> {
        // A choice that is not known reads here as this machine's own links, as none in use does:
        // that is the safe direction, since this only reads which links are held and opens none.
        let paired = state
            .paired_context()
            .is_ok_and(|context| context.is_some())
            .then(|| state.paired_links());
        self.held_in(paired.map(|links| &**links), session_id)
    }

    /// As [`Self::held_for`], for the places `paired` and this application's own slots hold.
    fn held_in(&self, paired: Option<&PairedLinks>, session_id: SessionId) -> Vec<Arc<Link>> {
        if let Some(paired) = paired {
            return paired.held_for(session_id);
        }
        self.lock()
            .get(&session_id)
            .and_then(|slot| slot.link())
            .into_iter()
            .collect()
    }

    /// The link to `session_id`'s worker: the one held, or a new one.
    ///
    /// On this machine's own host that is the link over the worker's descriptor. On a host this
    /// device is paired with it is the link of the opening the call names, which is refused when
    /// it is no longer the session's, or, for a call that names none, the session's ambient link.
    pub(crate) async fn link(
        &self,
        state: &AppState,
        session_id: SessionId,
        opening: Option<&str>,
    ) -> Result<Leased> {
        // Read before the host in use is: a host change between the two moves it on.
        let generation = state.paired_links().generation();
        // A choice that is not known is an error here: no route is opened to this machine's
        // worker as if no host were in use.
        if let Some(context) = state.paired_context()? {
            return match opening {
                Some(opening) => state.paired_links().opened_link(
                    session_id,
                    opening,
                    &kr_client::pairing::checkpoint::PairingId::of(&context.host),
                ),
                None => {
                    state
                        .paired_links()
                        .ambient_link(
                            &crate::standing::Dial::new(context.device, context.host),
                            session_id,
                            generation,
                        )
                        .await
                }
            };
        }
        self.local_link(session_id).await.map(Leased::of)
    }

    /// The link to `session_id`'s worker on this machine: the one held, or a new one.
    async fn local_link(&self, session_id: SessionId) -> Result<Arc<Link>> {
        let slot = Arc::clone(self.lock().entry(session_id).or_default());
        if let Some(link) = slot.link() {
            return Ok(link);
        }
        let _opening = slot.opening.lock().await;
        // A call that held the open before this one has opened it.
        if let Some(link) = slot.link() {
            return Ok(link);
        }
        let paths = (self.locate)().map_err(CommandError::unavailable)?;
        let reached = tokio::time::timeout(OPEN_DEADLINE, crate::worker::reach(&paths, session_id))
            .await
            .map_err(|_| CommandError::unavailable("This session's worker did not answer."))?
            .map_err(|unreached| match unreached {
                Unreached::NotRunning => {
                    CommandError::new(ErrorCode::UnknownSession, Unreached::NotRunning.words())
                }
                Unreached::Failed(reason) => CommandError::unavailable(reason),
            })?;
        let transport = kr_client::ipc::IpcTransport::over(reached.client);
        let session = Session::start(transport.shared())?;
        let link = Arc::new(Link::local(
            session,
            &reached.descriptor,
            reached.build,
            reached.capabilities,
        ));
        *slot.held.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&link));
        Ok(link)
    }

    /// Hands back what a call on `link` answered, and lets the link go when the answer says it
    /// has ended.
    pub(crate) fn settle<T>(
        &self,
        state: &AppState,
        session_id: SessionId,
        link: &Arc<Link>,
        answer: std::result::Result<T, ClientError>,
    ) -> Result<T> {
        answer.map_err(|error| {
            let ended = if ends_the_link(&error) {
                // Ask the link why before it is let go.
                let ended = link.session.transport().ended_by_this_device();
                self.forget(state, session_id, link);
                ended
            } else {
                None
            };
            answered(error, ended)
        })
    }

    /// Lets `link` go, if it is still the one held for `session_id`: a call that failed on an old
    /// link does not take a new one away.
    ///
    /// A link opened for a session screen is not let go here. Its connection ending is what its
    /// watch reaches the host again for, and closing it says so.
    pub(crate) fn forget(&self, state: &AppState, session_id: SessionId, link: &Arc<Link>) {
        // A choice that is not known reads here as none in use: only the link that this machine's
        // own slot holds for the session is let go and closed, and no link of a pairing is touched.
        if state
            .paired_context()
            .is_ok_and(|context| context.is_some())
        {
            state.paired_links().forget_ambient(session_id, link);
            // Closing says the connection is over to whatever watches it.
            link.session.close();
            return;
        }
        let Some(slot) = self.lock().get(&session_id).cloned() else {
            return;
        };
        let was_held = {
            let mut held = slot.held.lock().unwrap_or_else(PoisonError::into_inner);
            let is_held = held
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, link));
            if is_held {
                *held = None;
            }
            is_held
        };
        if was_held {
            link.session.close();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<SessionId, Arc<Slot>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether a failure means the link itself has ended, rather than that the worker refused one
/// call on a link that still stands.
pub(crate) fn ends_the_link(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Transport(_)
            | ClientError::Ipc(_)
            | ClientError::ConnectionEnded
            | ClientError::SubmissionUncertain { .. }
    )
}

/// What a call that failed answers. A call that found the connection ended answers why, in the
/// account's words, when this device ended it for the account's sake, and not that the connection
/// was lost.
fn answered(
    error: ClientError,
    ended_by_this_device: Option<kr_client::transport::DeviceEnd>,
) -> CommandError {
    ended_by_this_device.map_or_else(
        || CommandError::from(error),
        |end| Unopened::of_stop(end.error, end.action, HeldAs::Refused).into_error(),
    )
}

/// Whether a failure means the host let go of the snapshot a page was continuing.
fn lets_the_snapshot_go(error: &ClientError) -> bool {
    matches!(error, ClientError::ResyncRequired)
        || matches!(error, ClientError::Host(refusal) if refusal.code == ErrorCode::ResyncRequired)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failure of the connection lets the link go; a refusal the worker made on it does not.
    #[test]
    fn only_a_failure_of_the_connection_lets_a_link_go() {
        assert!(ends_the_link(&ClientError::ConnectionEnded));
        assert!(ends_the_link(&ClientError::SubmissionUncertain {
            action_id: kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
        }));
        // The host's own answer that it cannot establish an outcome is made on a link that stands.
        assert!(!ends_the_link(&ClientError::OutcomeUnknown {
            action_id: kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            error: kr_protocol::error::ProtocolError::new(ErrorCode::OutcomeUnknown, "unknown"),
        }));
        for code in [
            ErrorCode::StaleSession,
            ErrorCode::PermissionDenied,
            ErrorCode::UnsupportedCapability,
            ErrorCode::DraftConflict,
        ] {
            assert!(
                !ends_the_link(&ClientError::Host(kr_protocol::error::ProtocolError::new(
                    code, "refused"
                ))),
                "{code:?}"
            );
        }
    }

    /// A call that finds the connection ended because this device ended it for the account answers
    /// why; one that finds it lost answers that it was lost.
    #[test]
    fn a_connection_this_device_ended_answers_why() {
        let why = kr_client::transport::DeviceEnd {
            error: kr_protocol::error::ProtocolError::new(
                ErrorCode::HostNotConfigured,
                "sign in to use this host",
            ),
            action: kr_client::retry::UserAction::Nothing,
        };
        let ended = answered(ClientError::ConnectionEnded, Some(why.clone()));
        assert_eq!(
            (ended.code, ended.message, ended.user_action),
            (why.error.code, why.error.message, "nothing".to_owned()),
            "the words and the action the stop said"
        );
        let lost = answered(ClientError::ConnectionEnded, None);
        assert_eq!(lost.code, ErrorCode::ResourceUnavailable);
    }

    /// A snapshot the host let go is started again; any other refusal is the answer.
    #[test]
    fn only_a_snapshot_the_host_let_go_is_started_again() {
        assert!(lets_the_snapshot_go(&ClientError::ResyncRequired));
        assert!(lets_the_snapshot_go(&ClientError::Host(
            kr_protocol::error::ProtocolError::new(ErrorCode::ResyncRequired, "gone")
        )));
        assert!(!lets_the_snapshot_go(&ClientError::Host(
            kr_protocol::error::ProtocolError::new(ErrorCode::PermissionDenied, "no")
        )));
    }

    /// A session with no descriptor here is not served by a worker here, and nothing is held for
    /// it.
    #[test]
    fn a_session_with_no_descriptor_is_not_served_here() {
        let host = kr_ipc::testing::TempHost::create();
        let links = WorkerLinks::at(host.environment());
        let session = SessionId::new(kr_ipc::new_uuid());
        assert_eq!(links.serves(session), Ok(false));
        assert_eq!(links.held(), 0);
    }

    /// KR-REQ-11.63: the links held for a session are the paired host's links when this application
    /// is on a paired host, and the slot's own when it is not. Off a paired host that is what
    /// `held_for` finds through the application's state, and a session with no slot has none.
    #[tokio::test]
    async fn the_links_held_for_a_session_are_found_on_either_route() {
        use crate::standing::tests::{link_holding_a_send, paired_links_holding};
        use kr_protocol::ids::GrantId;
        use kr_protocol::scalars::Uuid;

        let host = kr_ipc::testing::TempHost::create();
        let links = WorkerLinks::at(host.environment());
        let environment_id = EnvironmentId::new(Uuid::from_bytes([1; 16]));
        let session_id = SessionId::new(Uuid::from_bytes([2; 16]));
        let (local, _) = link_holding_a_send(environment_id, session_id, None, 7).await;
        let (shared, _) = link_holding_a_send(
            environment_id,
            session_id,
            Some(GrantId::new(Uuid::from_bytes([4; 16]))),
            5,
        )
        .await;
        let (ambient, _) = link_holding_a_send(environment_id, session_id, None, 6).await;
        let paired = paired_links_holding(session_id, &shared, &ambient);

        // On a paired host, the paired host's links, and not the slot's.
        let slot = Arc::new(Slot::default());
        *slot.held.lock().expect("the slot") = Some(Arc::clone(&local));
        links.lock().insert(session_id, slot);
        let held = links.held_in(Some(&paired), session_id);
        assert_eq!(held.len(), 2);
        assert!(held.iter().all(|link| !Arc::ptr_eq(link, &local)));

        // Off it, the slot's link, through the application's state: one that is on no paired host.
        let state = AppState::new();
        assert!(
            state
                .paired_context()
                .is_ok_and(|context| context.is_none())
        );
        let held = links.held_for(&state, session_id);
        assert_eq!(held.len(), 1);
        assert!(Arc::ptr_eq(&held[0], &local));
        assert!(
            links
                .held_for(&state, SessionId::new(Uuid::from_bytes([9; 16])))
                .is_empty()
        );
    }

    /// KR-REQ-11.63: what a call opening a link for a session holds does not hide the link held, or
    /// keep it. The look at the links held does not wait for the open, which can last as long as
    /// the open deadline, and a link that ended is let go while it goes on. A link let go is no
    /// longer found and is closed; one that is not the link held is left alone.
    #[tokio::test]
    async fn a_call_opening_a_link_neither_hides_the_link_held_nor_keeps_it() {
        use crate::standing::tests::link_holding_a_send;
        use kr_protocol::scalars::Uuid;

        let host = kr_ipc::testing::TempHost::create();
        let links = WorkerLinks::at(host.environment());
        let environment_id = EnvironmentId::new(Uuid::from_bytes([1; 16]));
        let session_id = SessionId::new(Uuid::from_bytes([2; 16]));
        let (ended, _) = link_holding_a_send(environment_id, session_id, None, 7).await;
        let (newer, _) = link_holding_a_send(environment_id, session_id, None, 8).await;
        let state = AppState::new();
        let slot = Arc::new(Slot::default());
        links.lock().insert(session_id, Arc::clone(&slot));

        // A call is opening a link, and none is held: nothing to find, and nothing waited for.
        let opening = slot.opening.lock().await;
        assert!(links.held_for(&state, session_id).is_empty());

        // A link is held while a call opens another for it, as the call that holds the open and
        // the one that stores the link are not the same moment: it is found.
        *slot.held.lock().expect("the slot") = Some(Arc::clone(&ended));
        let held = links.held_for(&state, session_id);
        assert_eq!(held.len(), 1);
        assert!(Arc::ptr_eq(&held[0], &ended));

        // A link that is not the one held is not let go, and the one held is, though a call is
        // opening.
        links.forget(&state, session_id, &newer);
        assert_eq!(links.held(), 1, "another link's end does not take this one");
        links.forget(&state, session_id, &ended);
        assert_eq!(links.held(), 0, "the link that ended is let go");
        assert!(links.held_for(&state, session_id).is_empty());
        drop(opening);
    }
}
