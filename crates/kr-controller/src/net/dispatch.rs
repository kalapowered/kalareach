//! Serving one authorised remote connection.
//!
//! Everything a paired device asks for passes through here, and the order is the contract:
//!
//! 1. **The registry decides.** `ConnectionActor::admit` resolves the method against the authority
//!    table at the *paired-device* ingress, so a method kept to private IPC is unreachable however
//!    broad the device's grant is, and no mutation is admitted in 0-RTT.
//! 2. **The registration decides.** The connection's registration in the daemon's authority store
//!    is checked before anything is read, before anything is dispatched, and again before the
//!    answer is written. That is the fence a revocation sets: section 9's dispatch barrier covers a
//!    worker's dispatch, and this covers a read or a subscription on a connection that was
//!    authorised a moment earlier.
//! 3. **The grant decides, through the one intersection.** The grant the device holds is intersected
//!    with this host's policy and with the rights ceiling its configuration put in force, and the
//!    method is decided against what is left: the grant's expiry, the environment and session its
//!    selectors admit, the rights the method requires, and the content its history scope reaches.
//!    A right the configuration removed is refused by its name.
//! 4. **The window decides.** A mutation's accepted deadline is the earliest of what its action
//!    window has left, receipt time plus the requested lifetime, what remains of the grant's own
//!    lifetime, and the dispatch lease's remaining time.
//! 5. **The subject acts.** The daemon performs what it owns; everything else is forwarded to the
//!    worker that owns the session, under the verified envelope and the accepted deadline, through
//!    the same serial barrier a local caller's mutation passes through.
//!
//! # The write boundary
//!
//! Every frame this connection sends — a response, a receipt, a relayed notification — is decided
//! and written behind one turn, and a withdrawal takes the same turn's latch before it closes the
//! connection. So no write can *begin* after the authority behind it was withdrawn. A write that
//! had already begun decided its bytes while the registration stood, and the closed connection is
//! what stops it reaching a peer; the withdrawal itself never waits for a peer.
//!
//! A batch a subscription carries is a read that goes on, so it is also written under the decision
//! that allowed it: the grant, this host's policy and the configured ceiling, taken for that batch.
//! The boundary holds the batch to that decision after every wait and at every attempt to hand
//! bytes over, through an epoch that any change to the policy or the ceiling moves and the moment
//! the decision's own time bound runs out; the watch takes the whole decision again while the write
//! waits. A decision that stops holding before the first byte goes has the batch decided again,
//! and one that stops holding once bytes are moving ends the connection.
//!
//! # What outlives the connection
//!
//! A mutation's effect runs on its own task, so a durable commit is never left half done because a
//! peer went away. So does the release of what the connection owned at its worker, and that runs
//! from a guard's destructor rather than from the end of the serve loop, because the transport
//! drops the handler's future the moment the control stream ends.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kr_protocol::actor::ActorEnvelope;
use kr_protocol::envelope::{ControlFrame, Outcome, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{AuthorityRevision, ConnectionId, DeviceId, GrantId, RequestId};
use kr_transport::actor::ConnectionActor;
use kr_transport::listener::AuthorisedSession;

use super::devices::DeviceRecord;
use super::proxy::{RELAY_QUEUED_BYTES, RelayBudget, Relayed, WorkerProxy};
#[cfg(test)]
use crate::given::is_definite;
use crate::given::{after_the_outcome, outcome_not_shown};
use crate::service::Controller;

#[cfg(test)]
mod a_glance_over_the_workers;
mod acting;
mod decision;
pub(super) mod forwarding;
mod glance;
mod narrowing;
mod opening;
mod output;
mod overtaking;
mod paste;
mod routes;
mod streams;
mod writes;

pub use acting::GRANT_WATCH;
pub use decision::Answered;
pub use output::{AUTHORITY_POLL, ExpiryObserver, RELAY_DECISIONS, RemoteOutput, WITHDRAWN};
pub use routes::EFFECT_WAIT;

use output::Authorisation;

#[cfg(test)]
use output::FrameSink;

/// What one authorised remote connection is serving.
pub struct RemoteConnection {
    setup_negotiated: bool,
    draft_revision_negotiated: bool,
    draft_clear_negotiated: bool,
    controller: Arc<Controller>,
    /// This host's device directory, which also records where each action was dispatched.
    devices: Arc<super::devices::DeviceDirectory>,
    /// The device this connection belongs to, as the record stood when it was admitted.
    device: DeviceRecord,
    actor: ConnectionActor,
    paste_settlement: bool,
    connection_id: ConnectionId,
    output: Arc<RemoteOutput>,
    authority: Arc<Authorisation>,
    /// This connection's own link to the worker it has attached to, opened on first use.
    proxy: tokio::sync::Mutex<Option<Arc<WorkerProxy>>>,
    /// The session this connection serves and the grant it acts under for it, fixed when the link
    /// to the session's worker opened ([`Self::fix`]).
    fixed: std::sync::Mutex<Option<(kr_protocol::ids::SessionId, kr_protocol::ids::GrantId)>>,
    /// What `session.open` scoped this connection to: the host alone, or one session under one
    /// grant. Unlike `fixed`, it is not cleared when the link to a worker is released, so a
    /// connection that was opened for a session never serves another.
    scope: std::sync::Mutex<opening::Scope>,
    /// The end of every share this connection has decided a request under, by the share
    /// ([`Self::grant_ended`] waits for them): the one it opened its worker link under, and any
    /// other a read or a mutation was decided under.
    share_bounds: std::sync::Mutex<
        std::collections::BTreeMap<kr_protocol::ids::GrantId, crate::grants::policy::HeldBound>,
    >,
    /// Notified when a share's end is taken up, so that the wait for a grant's end looks at it.
    acting_changed: tokio::sync::Notify,
    /// Where a notification the proxy read is written.
    notifications: tokio::sync::mpsc::Sender<Relayed>,
    /// What this connection has queued for the device and not yet had written.
    budget: Arc<RelayBudget>,
    /// Notified when this connection's link to its worker ends, whichever way it ends.
    lost: Arc<tokio::sync::Notify>,
    /// Whether a link was ever opened for this connection. A connection that had one and has none
    /// has lost it, and a wait for the loss made after the notification was given resolves.
    had_a_link: AtomicBool,
    windows: Arc<kr_transport::window::ActionWindowIssuer>,
    /// The terminal-input streams of this host, which an attachment's detach is told to.
    inputs: Arc<super::input::InputStreams>,
    /// The privacy generation this connection read before it forwarded the attach of an
    /// attachment that is drawn the rows above the live screen, or `None` while it holds none.
    ///
    /// The first one is kept for the life of the connection: a link relaying such an attachment is
    /// ended when privacy mode changes in either direction, so what was queued for the device
    /// before the change is never written after it.
    rows_above_under: std::sync::Mutex<Option<u64>>,
    /// Whether this connection's hello selected the capability of the quiet item kind, which is
    /// one half of what lets its device be shown an item ([`Self::may_see_items`]).
    items_selected: bool,
    /// Whether this connection's hello selected the capability of the file form
    /// ([`kr_protocol::question::QUESTION_ITEMS_FILE_CAPABILITY`]), which is one half of what lets
    /// its device be shown a file item and be told of the stream that carries its chunks
    /// ([`Self::may_see_file_items`]).
    files_selected: bool,
}

/// Whether a request decided under `acting` is made by an owner device: the device's own pairing
/// grant, which holds the right that makes a paired device one. It is the half of the reader rule
/// that does not depend on the form of an item.
fn is_owner_device(acting: &acting::Acting) -> bool {
    matches!(acting.held, acting::Held::Pairing)
        && acting
            .grant
            .permits(kr_protocol::rights::ActionRight::HostManage)
}

/// Whether a request decided under `acting`, on a connection that did or did not select the item
/// capability, is one whose caller may be shown a link item: the one place the rule is decided.
fn sees_items(selected: bool, acting: &acting::Acting) -> bool {
    selected && is_owner_device(acting)
}

/// Whether a request decided under `acting`, on a connection that did or did not select the file
/// capability, is one whose caller may be shown a file item. A device that selected the item
/// capability alone is never shown one.
fn sees_file_items(selected: bool, acting: &acting::Acting) -> bool {
    selected && is_owner_device(acting)
}

impl std::fmt::Debug for RemoteConnection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteConnection")
            .field("connection", &self.connection_id)
            .field("device", &self.device.device_id)
            .finish_non_exhaustive()
    }
}

impl RemoteConnection {
    /// Builds the server of one authorised connection.
    #[must_use]
    pub fn new(
        controller: Arc<Controller>,
        records: super::devices::HostRecords,
        device: DeviceRecord,
        session: &AuthorisedSession,
        notifications: tokio::sync::mpsc::Sender<Relayed>,
        grant_deadline: Option<kr_transport::clock::ContinuousInstant>,
    ) -> Self {
        let authority = Arc::new(Authorisation {
            grant_deadline,
            grant_expires_at_ms: match device.grant.expiry {
                kr_protocol::grant::GrantExpiry::At { expires_at_ms } => Some(expires_at_ms.get()),
                kr_protocol::grant::GrantExpiry::Never => None,
            },
            controller: Arc::clone(&controller),
            device_id: device.device_id,
            devices: Arc::clone(&records.devices),
            pending: Arc::clone(&records.pending),
            clock: Arc::clone(&records.clock),
            connection_id: session.connection_id,
            expired: AtomicBool::new(false),
            recorded: AtomicBool::new(false),
            latch: Arc::new(AtomicBool::new(false)),
            attached: std::sync::Once::new(),
        });
        Self {
            controller,
            devices: Arc::clone(&records.devices),
            device,
            draft_clear_negotiated: kr_protocol::action::supports_draft_clear(
                &session.selection.capabilities,
            ),
            draft_revision_negotiated: kr_protocol::action::supports_draft_revision(
                &session.selection.capabilities,
            ),
            setup_negotiated: session
                .selection
                .capabilities
                .iter()
                .any(|name| name.as_str() == kr_protocol::confirmation::SETUP_CAPABILITY),
            actor: session.actor.clone(),
            paste_settlement: kr_protocol::paste::supports_paste_settlement(
                &session.selection.capabilities,
            ),
            connection_id: session.connection_id,
            output: Arc::new(RemoteOutput::new(session, Arc::clone(&authority))),
            authority,
            proxy: tokio::sync::Mutex::new(None),
            fixed: std::sync::Mutex::new(None),
            scope: std::sync::Mutex::new(opening::Scope::Open),
            share_bounds: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            acting_changed: tokio::sync::Notify::new(),
            notifications,
            // What this connection said it could receive, never more than the protocol's own
            // bound: a peer that offered a smaller send queue is held to what it offered.
            budget: Arc::new(RelayBudget::new(
                usize::try_from(session.selection.limits.max_send_queue_bytes.get())
                    .unwrap_or(RELAY_QUEUED_BYTES)
                    .min(RELAY_QUEUED_BYTES),
            )),
            lost: Arc::new(tokio::sync::Notify::new()),
            had_a_link: AtomicBool::new(false),
            windows: Arc::clone(&session.windows),
            inputs: Arc::default(),
            rows_above_under: std::sync::Mutex::new(None),
            items_selected: kr_protocol::ids::CapabilityId::new(
                kr_protocol::question::QUESTION_ITEMS_CAPABILITY,
            )
            .is_ok_and(|capability| session.selection.capabilities.contains(&capability)),
            files_selected: kr_protocol::ids::CapabilityId::new(
                kr_protocol::question::QUESTION_ITEMS_FILE_CAPABILITY,
            )
            .is_ok_and(|capability| session.selection.capabilities.contains(&capability)),
        }
    }

    /// Records the privacy generation read before an attach that is drawn the rows above the live
    /// screen was forwarded. The first one stays.
    pub(super) fn note_rows_above(&self, generation: u64) {
        self.rows_above_under
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_or_insert(generation);
    }

    /// The privacy generation a link that relays the rows above the live screen was made under.
    pub(super) fn rows_above_under(&self) -> Option<u64> {
        *self
            .rows_above_under
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether a request decided under `acting` is one whose caller may be shown a quiet item.
    ///
    /// Three things must hold together: the connection's hello selected the capability of the
    /// item kind, the grant the request was decided under is this device's own pairing grant
    /// rather than a share, and that grant holds `host.manage`, which is what makes a paired
    /// device an owner device. The device record and the grant's lifetime were read when the
    /// request was admitted. A local caller never reaches this door, and its frames say nothing.
    fn may_see_items(&self, acting: &acting::Acting) -> bool {
        sees_items(self.items_selected, acting)
    }

    /// Whether a request decided under `acting` is one whose caller may be shown a file item: the
    /// same owner device, on a connection whose hello selected the capability of the file form.
    fn may_see_file_items(&self, acting: &acting::Acting) -> bool {
        sees_file_items(self.files_selected, acting)
    }

    /// The forms of quiet item a request decided under `acting` may be shown.
    fn item_reach(&self, acting: &acting::Acting) -> kr_protocol::question::ItemReach {
        kr_protocol::question::ItemReach {
            link: self.may_see_items(acting),
            file: self.may_see_file_items(acting),
        }
    }

    /// Has the detach of an attachment, which this connection forwards, told `inputs`.
    #[must_use]
    pub(super) fn with_inputs(mut self, inputs: Arc<super::input::InputStreams>) -> Self {
        self.inputs = inputs;
        self
    }

    /// A connection for `device` that writes nothing anywhere, registered at the revision in
    /// force, for a test that drives this door's own methods.
    #[cfg(test)]
    pub(crate) fn for_test(controller: &Arc<Controller>, device: DeviceRecord) -> Self {
        /// A control stream that takes every frame and sends it nowhere.
        #[derive(Debug)]
        struct Nowhere;

        impl FrameSink for Nowhere {
            fn send_while<'a>(
                &'a self,
                _frame: &'a ControlFrame,
                _admits: kr_transport::codec::Admission<'a>,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>,
            > {
                Box::pin(async { Ok(true) })
            }

            fn close(&self) {}
        }

        Self::for_test_writing_to(controller, device, Box::new(Nowhere))
    }

    /// A connection for `device` that writes to `sink`, registered at the revision in force.
    #[cfg(test)]
    fn for_test_writing_to(
        controller: &Arc<Controller>,
        device: DeviceRecord,
        sink: Box<dyn FrameSink>,
    ) -> Self {
        let connection_id = ConnectionId::new(kr_ipc::new_uuid());
        controller.admitted_write().insert(
            connection_id,
            crate::service::AdmittedConnection::new(
                device.principal(),
                controller.policy().authority_revision(),
            )
            .under(device.grant.clone()),
        );
        let authority = Arc::new(Authorisation {
            grant_deadline: controller.lifetimes().deadline(&device).ok().flatten(),
            grant_expires_at_ms: match device.grant.expiry {
                kr_protocol::grant::GrantExpiry::At { expires_at_ms } => Some(expires_at_ms.get()),
                kr_protocol::grant::GrantExpiry::Never => None,
            },
            controller: Arc::clone(controller),
            device_id: device.device_id,
            devices: Arc::clone(controller.devices()),
            pending: Arc::new(super::devices::PendingExpiry::default()),
            clock: Arc::clone(controller.lifetimes().clock_trust()),
            connection_id,
            expired: AtomicBool::new(false),
            recorded: AtomicBool::new(false),
            latch: Arc::new(AtomicBool::new(false)),
            attached: std::sync::Once::new(),
        });
        let (notifications, _) = tokio::sync::mpsc::channel(1);
        Self {
            controller: Arc::clone(controller),
            devices: Arc::clone(controller.devices()),
            setup_negotiated: false,
            draft_revision_negotiated: true,
            draft_clear_negotiated: true,
            paste_settlement: false,
            actor: ConnectionActor::network_device(
                device.principal(),
                device.device_id,
                controller.generation,
                connection_id,
            ),
            device,
            connection_id,
            output: Arc::new(RemoteOutput::writing_to(sink, Arc::clone(&authority))),
            authority,
            proxy: tokio::sync::Mutex::new(None),
            fixed: std::sync::Mutex::new(None),
            scope: std::sync::Mutex::new(opening::Scope::Open),
            share_bounds: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            acting_changed: tokio::sync::Notify::new(),
            notifications,
            budget: Arc::new(RelayBudget::new(RELAY_QUEUED_BYTES)),
            lost: Arc::new(tokio::sync::Notify::new()),
            had_a_link: AtomicBool::new(false),
            windows: Arc::new(
                kr_transport::window::ActionWindowIssuer::with_default_validity(Arc::clone(
                    &controller.clock,
                )),
            ),
            inputs: Arc::default(),
            rows_above_under: std::sync::Mutex::new(None),
            items_selected: false,
            files_selected: false,
        }
    }

    /// Returns what records this device's grant expiry, for work that outlives this connection.
    #[must_use]
    pub fn expiry_observer(&self) -> ExpiryObserver {
        ExpiryObserver(Arc::clone(&self.authority))
    }

    /// Returns this connection's write boundary.
    #[must_use]
    pub fn output(&self) -> &Arc<RemoteOutput> {
        &self.output
    }

    /// Returns the connection this serves.
    #[must_use]
    pub const fn connection_id(&self) -> ConnectionId {
        self.connection_id
    }

    /// Returns the device this connection belongs to.
    #[must_use]
    pub const fn device_id(&self) -> DeviceId {
        self.device.device_id
    }

    /// Returns true when this connection's grant still has time on it.
    ///
    /// The deadline was anchored on the continuous clock when the connection was admitted, and
    /// once it has passed it stays passed: a wall clock stepped backwards revives nothing.
    pub fn grant_is_current(&self) -> bool {
        if self.authority.has_time_left() {
            return true;
        }
        self.authority.note_expiry();
        false
    }

    /// Ends this connection's worker link and its terminal-input streams, and detaches whatever it
    /// owned.
    ///
    /// Closing the link is what the worker reads as the connection ending, and the worker's own
    /// deregistration then detaches the attachments and stops the delivery task. It runs on a task
    /// that outlives the connection, because dropping the handler is a cancellation.
    pub async fn release(&self) {
        // The terminal-input streams of this connection stand on this link, and end with it by
        // whichever path it is released: the connection's end, a grant's end, a refusal that the
        // authority feed puts on the connection, or the relay's end. The connection's own end
        // follows a release by the loss of the link it waits for, and a stream does not wait for
        // that end.
        self.inputs.before_the_revoke().await;
        self.inputs.revoke_connection(self.connection_id());
        if let Some(proxy) = self.proxy.lock().await.take() {
            proxy.close();
        }
        // With no link there is no session this connection acts for, under any grant.
        *self
            .fixed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.share_bounds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Returns the envelope every request on this connection is attributed to.
    ///
    /// It is built from what the connection established and the record it was admitted against: a
    /// request names the grant it claims, and it cannot name its own device, its ingress or the
    /// generation that admitted it. The revision is the one this request's grant check was made
    /// at, not the one the grant was issued under: the worker compares it with the revision it
    /// holds, so it has to be the moment the host actually looked.
    fn envelope(&self, grant_id: GrantId, validated: AuthorityRevision) -> ActorEnvelope {
        self.actor.envelope(Some((grant_id, validated)))
    }

    /// Resolves once this connection's link to its worker has ended.
    ///
    /// A connection with no link has no subscription and no attachment, so it is not a connection
    /// that can go on being served. It resolves immediately when there is no link to lose, so a
    /// caller selecting on it does not have to know whether one was ever opened — except that a
    /// connection which has not attached yet has nothing to lose, and waits.
    pub async fn link_lost(&self) {
        // Made before the link is looked at, so that a loss while it is looked at is heard.
        let lost = self.lost.notified();
        tokio::pin!(lost);
        lost.as_mut().enable();
        // The flag is read under the lock the link is installed under, so a link that is being
        // opened is not read as no link with the flag already set.
        let (held, had_a_link) = {
            let link = self.proxy.lock().await;
            (
                link.as_ref().map(Arc::clone),
                self.had_a_link.load(std::sync::atomic::Ordering::Acquire),
            )
        };
        match held {
            Some(proxy) => proxy.lost().await,
            // A link that was released is lost, and the notification it gave went out before this
            // wait was made.
            None if had_a_link => {}
            // Nothing to lose yet. Waiting for the notification the first link will send is what
            // keeps a connection that has not attached from ending itself.
            None => lost.await,
        }
    }

    /// Returns whether this connection's registration still stands.
    pub async fn is_authorised(&self) -> bool {
        self.authorised().await.is_ok()
    }
}

fn outcome_unknown() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::OutcomeUnknown,
        "this host could not report what happened to the action",
    )
}

fn failure(request_id: RequestId, error: ProtocolError) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Error(error),
    })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod write_boundary;

#[cfg(test)]
mod a_network_frame_is_asked_where_it_lands;

#[cfg(test)]
mod an_owners_records_ask_the_feed_twice;

#[cfg(test)]
mod a_share_a_device_holds;

#[cfg(test)]
mod a_share_beside_one_that_runs;

#[cfg(test)]
mod a_share_that_names_a_current_decision;

#[cfg(test)]
mod a_copy_a_service_withheld;

#[cfg(test)]
mod a_copy_from_a_services_record;

#[cfg(test)]
mod a_data_stream_output;

#[cfg(test)]
mod a_device_upload;

#[cfg(test)]
mod a_draft_a_device_writes;

#[cfg(test)]
mod a_prompt_stamp;

#[cfg(test)]
mod a_paste_a_device_reads;

#[cfg(test)]
mod a_session_image_list;

#[cfg(test)]
mod a_draft_a_device_ends;

#[cfg(all(test, target_os = "linux"))]
mod discard_route_bytes;

#[cfg(test)]
mod an_item_reader_at_the_door;

#[cfg(test)]
mod an_answer_read_from_a_record_after_a_withdrawal;

#[cfg(test)]
mod a_closure_that_is_not_durable_yet;
#[cfg(test)]
mod an_answer_that_cannot_be_recorded;

#[cfg(test)]
mod an_attempt_that_has_not_finished;

#[cfg(test)]
mod a_subscription_under_a_row_that_cannot_be_read;

#[cfg(test)]
mod limits_measure;

#[cfg(all(test, target_os = "linux"))]
mod discard_restart;
