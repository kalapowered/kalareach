//! Admitting a local connection and the mutations it carries.

use std::collections::BTreeMap;
use std::sync::Arc;

use kr_ipc::peer::PeerIdentity;
use kr_protocol::authority::{AuthorityDecision, MethodEntry};
use kr_protocol::envelope::{ControlFrame, MutationRequest, Request};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::hello::ActionWindow;
use kr_protocol::ids::{ActorId, AuthorityRevision, ConnectionId, SessionId};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::scalars::U64;
use kr_protocol::session::{SessionCloseParams, SessionCreateParams};
use kr_transport::clock::ContinuousClock;
use kr_transport::lease::LeaseRefusal;
use kr_transport::window::AcceptedDeadline;

use crate::error::{ControllerError, Result};
use crate::given::Given;
use crate::registry::Registry;

use super::authority_changes::{
    configure_params, destination_identifier, proxy_login_clear_params, proxy_login_params,
    remove_params, secret_params, validate_configuration,
};
use super::{Controller, net, parse};

/// What a mutation that carries no freshness is refused with where it would be performed: it may
/// be answered from what this host holds, and may not be performed.
fn carries_no_freshness() -> ControllerError {
    ControllerError::WindowExpired {
        detail: "this action carries no freshness, so it may be answered from what this host \
                 holds and may not be performed"
            .to_owned(),
    }
}

/// What the registry says of `name` at `version` for a caller on the local socket.
///
/// The one decision both doors of the local socket take before a handler is asked, so they cannot
/// disagree: an unlisted name and an ingress that may not reach the method are refused as not
/// reachable from a local caller, and a version this build does not implement is refused as such.
/// Both doors ask the local owner's lease before this decision. The read door has also read the
/// parameters of `action.read` by then, only to tell whether its answer goes out under a privacy
/// fence.
///
/// # Errors
///
/// Returns the refusal both doors answer with.
pub(super) fn listed_for_a_local_caller(
    name: &str,
    version: MethodVersion,
) -> Result<&'static MethodEntry> {
    match kr_protocol::method::decide(name, version, kr_protocol::actor::ActorIngress::LocalIpc) {
        AuthorityDecision::Listed(entry) => Ok(entry),
        AuthorityDecision::Denied(reason) => Err(match reason.error_code() {
            ErrorCode::UnsupportedSchema => ControllerError::InvalidArgument(format!(
                "{name} is not implemented at version {version}"
            )),
            _ => ControllerError::NotListed {
                method: name.to_owned(),
            },
        }),
    }
}

impl Controller {
    /// The reply that refuses a read at the local door when the registry does not list its method
    /// for the local socket, or lists it at another version, and none when it lists it.
    ///
    /// Asked before any handler, so a read whose row leaves out the local socket needs no guard of
    /// its own at the switch. A name the registry does not hold is left to the read switch, which
    /// answers it as the write door does before it reaches the registry.
    pub(super) fn read_not_listed(request: &Request) -> Option<ControlFrame> {
        request.method.method()?;
        let refusal =
            listed_for_a_local_caller(request.method.as_str(), request.method_version).err()?;
        Some(super::error_reply(
            request.request_id,
            refusal.code(),
            refusal.to_string(),
        ))
    }

    /// Validates a local caller's record and registers its connection in one step.
    ///
    /// The two have to be one step. Validating first and registering afterwards leaves a gap in
    /// which authority can be withdrawn, and a connection registered in that gap would pass every
    /// later check. The registry lock is taken first and the connection table second, which is the
    /// order [`Self::revoke_authority`] uses, so neither can interleave with the other.
    pub(super) async fn admit_connection(
        &self,
        connection_id: ConnectionId,
        actor_id: &ActorId,
        peer: &PeerIdentity,
        kind: kr_protocol::local::LocalClientKind,
    ) -> Result<()> {
        let registry = self.registry.lock().await;
        let admitted_revision = registry.authority_revision()?;
        // A local caller's record is the operating-system identity the listener authenticated.
        // Re-checking it here, inside the same critical section as the registration, is the final
        // validation the transport's contract names: the listener's check happened when the
        // connection was accepted, and this one happens where the registration is written, so
        // nothing can be admitted between the two.
        peer.authorise(kr_ipc::paths::current_uid())?;
        let mut admitted = self.admitted_write();
        admitted.insert(
            connection_id,
            AdmittedConnection::local(actor_id.clone(), admitted_revision, kind),
        );
        drop(admitted);
        drop(registry);
        Ok(())
    }

    /// Refuses a mutation whose admission no longer stands, inside the caller's transaction.
    ///
    /// The caller holds the store lock it is about to write under, and passes the registry guard
    /// it took next: that order is the one admission and revocation both take, so neither can
    /// interleave with this. Nothing is awaited between this answer and the write, which is what
    /// makes the answer still true when the write happens.
    ///
    /// Checking before the wait would prove the admission stood before the wait, which is not the
    /// question. `docs/host/README.md` states the rule for the services outside this crate.
    ///
    /// # Errors
    ///
    /// Returns the way the admission lapsed: its deadline passed, the authority it was admitted
    /// under was withdrawn, or its connection's registration was.
    pub fn check_admission(
        &self,
        registry: &Registry,
        admission: &crate::authority::AdmittedMutation,
    ) -> Result<()> {
        self.check_fence()?;
        let authority_revision = registry.authority_revision()?;
        let admitted = self.admitted_read();
        let connection = admitted.get(&admission.connection_id);
        let registered =
            connection.is_some_and(|connection| connection.admitted_revision >= authority_revision);
        let refusal = self.refusal_of_the_feed_for(connection);
        // The footing of this mutation on the registration the table read found, whose latch the
        // registration's removal sets: the tail of the check asks it.
        let footing = connection.map(|connection| self.footing_of(admission, connection));
        drop(admitted);
        admission
            .check(crate::authority::AdmissionContext {
                now: self.clock.now(),
                authority_revision,
                registered,
            })
            .map_err(super::footing::admission_refusal)?;
        if let Some(refusal) = refusal {
            return Err(refusal);
        }
        // The feed's check took the connection's shares lock, and what lands while it waited is
        // read here, after that lock, as the last reading of the check: the footing's one question
        // takes no lock, so nothing can be waited for after it. It asks the fence, the revision,
        // the registration's latch and the deadline, in that order.
        #[cfg(feature = "testing")]
        self.before_the_last_fence_read.wait();
        footing
            .ok_or_else(|| {
                super::footing::admission_refusal(crate::authority::AdmissionLapse::Deregistered)
            })?
            .stands(super::footing::Ask::MUTATION)
    }

    /// The refusal the authority feed puts on remote grants, as an error, when one stands and
    /// `connection` came through the network.
    ///
    /// The owner at this machine is never refused by the feed. A mutation that a remote device had
    /// admitted before the refusal rose is held to it where it commits, because the refusal moves
    /// no revision and withdraws no registration: without this it would finish under the standing
    /// the device had when it was admitted. A connection that is not registered has no door, and
    /// the admission's own answer says so.
    fn refusal_of_the_feed_for(
        &self,
        connection: Option<&AdmittedConnection>,
    ) -> Option<ControllerError> {
        self.feed_refusal_of(connection)
            .map(|refusal| ControllerError::PermissionDenied {
                detail: refusal.detail(),
            })
    }

    /// The refusal the authority feed puts on `connection`, when it came through the network under
    /// a grant and one stands for that grant.
    pub(super) fn feed_refusal_of(
        &self,
        connection: Option<&AdmittedConnection>,
    ) -> Option<crate::grants::Refusal> {
        connection
            .filter(|connection| connection.door == Door::Network)
            .and_then(|connection| {
                // The grant the connection was admitted under, and each share it has decided a
                // request under: a share keeps the organisation requirement of what it was
                // delegated from, so the removal reaches it when it does not reach the pairing
                // grant.
                self.feed_refusal(connection.grant.as_ref()).or_else(|| {
                    #[cfg(feature = "testing")]
                    self.before_the_shares_lock.wait();
                    connection
                        .shares
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .values()
                        .find_map(|share| self.feed_refusal(Some(share)))
                })
            })
    }

    /// The grants the authority feed's refusal is asked of for `connection`, copied out, when it
    /// came through the network: the pairing grant it was admitted under and each share it has
    /// decided a request under. It takes the connection table's read lock and the connection's
    /// shares lock, and allocates, so a writer that must not wait after its copies takes it before
    /// them and asks [`Self::feed_refusal_in`] after, which reads one atomic word and takes no
    /// lock. The owner at this machine and a connection that is no longer registered have none.
    pub(crate) fn feed_grants_on(&self, connection: ConnectionId) -> Option<ConnectionGrants> {
        self.admitted_read()
            .get(&connection)
            .filter(|connection| connection.door == Door::Network)
            .map(|connection| {
                #[cfg(feature = "testing")]
                self.before_the_shares_lock.wait();
                ConnectionGrants {
                    grant: connection.grant.clone(),
                    shares: connection
                        .shares
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .values()
                        .cloned()
                        .collect(),
                }
            })
    }

    /// The refusal the authority feed puts on any of `grants` now, when one stands: the same
    /// answer as [`Self::feed_refusal_of`] for the connection they were copied from, from the
    /// feed's one atomic word and no lock.
    pub(crate) fn feed_refusal_in(
        &self,
        grants: &ConnectionGrants,
    ) -> Option<crate::grants::Refusal> {
        self.feed_refusal(grants.grant.as_ref()).or_else(|| {
            grants
                .shares
                .iter()
                .find_map(|share| self.feed_refusal(Some(share)))
        })
    }

    /// The standing a remote request takes with it: the pairing grant of the device that makes it,
    /// the grant the request is decided under, and each share the connection has decided a request
    /// under.
    ///
    /// Work that outlives its connection asks the authority feed's refusal of this and not of the
    /// connection table, which no longer holds the connection once it has ended. The device and
    /// the acting grant are the caller's to give, so the pairing grant is never recovered from a
    /// table that may have lost the entry, and it can only be the device's: the argument is the
    /// device record and not a grant. The shares are added when the entry is still there.
    pub(crate) fn feed_standing(
        &self,
        connection_id: ConnectionId,
        device: &super::net::devices::DeviceRecord,
        acting: &kr_protocol::grant::Grant,
    ) -> FeedStanding {
        let mut grants = BTreeMap::new();
        for grant in [&device.grant, acting] {
            grants.insert(grant.grant_id, grant.clone());
        }
        if let Some(connection) = self.admitted_read().get(&connection_id) {
            for (grant_id, share) in &*connection
                .shares
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
            {
                grants.entry(*grant_id).or_insert_with(|| share.clone());
            }
        }
        FeedStanding { grants }
    }

    /// The refusal the authority feed puts on any grant of `standing`, when one stands.
    pub(crate) fn feed_refusal_for(
        &self,
        standing: &FeedStanding,
    ) -> Option<crate::grants::Refusal> {
        standing
            .grants
            .values()
            .find_map(|grant| self.feed_refusal(Some(grant)))
    }

    /// The admission check a mutation's own effect repeats, when it is carrying an admission.
    ///
    /// A withdrawal is several writes and not all of them are in one store, and each waits for a
    /// lock of its own. The check is cheap and the guard is already held, so a caller repeats it
    /// before each write **that can still be refused**: once authority has actually been
    /// withdrawn, the rest of that withdrawal follows whatever the clock has done since, and its
    /// caller stops asking. `None` on either side is the local owner's own path, which carries no
    /// mutation window.
    pub(super) fn still_admitted(
        &self,
        registry: Option<&Registry>,
        carried: Option<&crate::authority::AdmittedMutation>,
    ) -> Result<()> {
        match (registry, carried) {
            (Some(registry), Some(carried)) => self.check_admission(registry, carried),
            _ => Ok(()),
        }
    }

    /// Returns the table of admitted connections to read.
    ///
    /// Every request, every output batch and every check of an admission reads the table, and
    /// any number of them do at once. The table is held only for the length of a reading or a
    /// change of it, never for the length of a commit that stands on a registration
    /// ([`Self::under_registration`]), so nothing that reads it waits for one.
    ///
    /// A synchronous lock, deliberately: nothing is awaited while it is held, and the registry
    /// guard often is. A connection table behind an asynchronous lock would make every reader of
    /// it require the registry to be shared across threads, which a SQLite connection is not.
    pub(super) fn admitted_read(
        &self,
    ) -> std::sync::RwLockReadGuard<'_, BTreeMap<ConnectionId, AdmittedConnection>> {
        self.admitted
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How many connections are registered as admitted, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn admitted_connections(&self) -> usize {
        self.admitted_read().len()
    }

    /// Returns the table of admitted connections to add to or to tie a write boundary to: a
    /// registration made, or the latch of a boundary attached to one.
    ///
    /// Neither takes away what a commit stands on, so neither waits for a commit. A registration
    /// removed, or moved to another revision, takes [`Self::admitted_withdraw`] instead.
    pub(super) fn admitted_write(
        &self,
    ) -> std::sync::RwLockWriteGuard<'_, BTreeMap<ConnectionId, AdmittedConnection>> {
        self.admitted
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Waits until no commit stands on a registration, and holds the commits off while the caller
    /// withdraws a registration or moves registrations to another revision.
    ///
    /// A commit that stands on a registration ([`Self::under_registration`]) holds this for
    /// reading, so a withdrawal lands wholly before such a commit's check or wholly after its end.
    /// The wait is as long as the commit. Where it is made on a thread of a multi-thread runtime,
    /// the runtime hands that thread's other tasks to another one first, so the wait holds no
    /// task up. The lock does not say whether a commit that begins while a withdrawal waits goes
    /// first or waits behind it.
    ///
    /// Its place among the crate's locks is in the lock order on `commit_hold`. Letting go of it,
    /// however it is let go of, withdraws the registrations of the connections that ended
    /// meanwhile ([`Held`]).
    pub(super) fn withdraw_hold(&self) -> WithdrawHold<'_> {
        #[cfg(test)]
        self.withdrawals_waiting
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let wait = || {
            self.commit_hold
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let on_a_worker = tokio::runtime::Handle::try_current().is_ok_and(|runtime| {
            runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        });
        let guard = if on_a_worker {
            tokio::task::block_in_place(wait)
        } else {
            wait()
        };
        Held {
            guard: Some(guard),
            controller: self,
        }
    }

    /// The connection table to withdraw from or to move to another revision, once
    /// [`Self::withdraw_hold`] has been taken.
    pub(super) fn withdrawing<'a>(&'a self, hold: WithdrawHold<'a>) -> Withdrawing<'a> {
        Withdrawing {
            table: self.admitted_write(),
            hold,
        }
    }

    /// [`Self::withdraw_hold`] and then the table.
    pub(super) fn admitted_withdraw(&self) -> Withdrawing<'_> {
        let hold = self.withdraw_hold();
        self.withdrawing(hold)
    }

    /// The hold on commits for writing, where no commit stands on a registration and no
    /// withdrawal is under way now; `None` where one is. It does not wait, so it queues nothing
    /// that would hold later commits off.
    fn try_commit_write(&self) -> Option<std::sync::RwLockWriteGuard<'_, ()>> {
        match self.commit_hold.try_write() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(held)) => Some(held.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// As [`Self::admitted_withdraw`], where no commit stands on a registration now; `None` where
    /// one does.
    fn try_admitted_withdraw(&self) -> Option<Withdrawing<'_>> {
        let guard = self.try_commit_write()?;
        Some(self.withdrawing(Held {
            guard: Some(guard),
            controller: self,
        }))
    }

    /// Runs one service transaction under a carried admission.
    ///
    /// This is the guarded operation `docs/host/README.md` names for a service in another crate. A
    /// service holds its own store lock, calls this, and writes inside the closure: the registry
    /// lock is taken here and held across the check and the write, so a revocation cannot land
    /// between them. Nothing is awaited inside the closure, which is what makes the answer still
    /// true when the write happens.
    ///
    /// # Errors
    ///
    /// Returns the way the admission lapsed, or whatever the closure returns.
    pub async fn enter_admitted<T>(
        &self,
        admission: &crate::authority::AdmittedMutation,
        write: impl FnOnce(&mut Registry) -> Result<T>,
    ) -> Result<T> {
        // An admission with no deadline is a retry's admission: it may be *answered* from what
        // this host already holds, and it may not write. Section 9 keeps a receipt readable after
        // the freshness that admitted it is gone; what the freshness admitted was the action, and
        // nothing here can admit a new one without it.
        if admission.deadline.is_none() {
            return Err(ControllerError::WindowExpired {
                detail: "this action carries no freshness, so it may be answered from what this \
                         host holds and may not write"
                    .to_owned(),
            });
        }
        let mut registry = self.registry.lock().await;
        self.check_admission(&registry, admission)?;
        write(&mut registry)
    }

    /// [`Self::enter_admitted`] for a service that reads the record of an action before it writes
    /// anything, and gives back what it finds there.
    ///
    /// Section 9 keeps a receipt readable after the window that admitted its action is gone, so a
    /// copy whose window passed while it waited for the registry is not refused for that before the
    /// record is read: only the authority half of the admission is asked here, and the service
    /// asks [`Self::check_first_admission`] where its action begins. A mutation that carries no
    /// freshness is let in to be answered from the record and refused there if it would write.
    ///
    /// # Errors
    ///
    /// Returns the way the authority half of the admission lapsed, or whatever the closure returns.
    pub async fn enter_with_a_record<T>(
        &self,
        admission: &crate::authority::AdmittedMutation,
        write: impl FnOnce(&mut Registry) -> Result<T>,
    ) -> Result<T> {
        let mut registry = self.registry.lock().await;
        self.check_admission(
            &registry,
            &crate::authority::AdmittedMutation {
                deadline: None,
                ..*admission
            },
        )?;
        write(&mut registry)
    }

    /// The check a first admission begins under, for a caller that holds the registry: the whole
    /// admission, and a mutation that carries no freshness is refused, because it may be answered
    /// from what this host holds and may not be performed.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::WindowExpired`] for a mutation with no deadline, and what
    /// [`Self::check_admission`] returns otherwise.
    pub fn check_first_admission(
        &self,
        registry: &Registry,
        admission: &crate::authority::AdmittedMutation,
    ) -> Result<()> {
        if admission.deadline.is_none() {
            return Err(carries_no_freshness());
        }
        self.check_admission(registry, admission)
    }

    /// The admission a service asks again from inside the work a mutation has begun, and where its
    /// action begins.
    ///
    /// Every service that performs a mutation's effect after a wait is handed this one check, the
    /// project service and the workflow journal alike: [`Self::check_registration`], which asks the
    /// fence this host owes before the connection's registration and the accepted deadline. A
    /// mutation that carries no freshness is refused, as [`Self::check_first_admission`] refuses
    /// it, because it may be answered from what this host holds and may not be performed.
    ///
    /// A service that answers a copy from its record before it asks this one never reaches it for
    /// that copy, so a receipt is given back after the window that admitted its action is gone.
    pub(crate) fn admission_in_service(
        self: &Arc<Self>,
        carried: crate::authority::AdmittedMutation,
    ) -> impl Fn() -> std::result::Result<(), ProtocolError> + Send + Sync + 'static {
        let controller = Arc::clone(self);
        move || {
            if carried.deadline.is_none() {
                return Err(carries_no_freshness().to_protocol_error());
            }
            controller
                .check_registration(&carried)
                .map_err(|error| error.to_protocol_error())
        }
    }

    /// Refuses a request on a connection whose registration has been withdrawn.
    pub(crate) fn authorised(
        &self,
        connection_id: ConnectionId,
    ) -> std::result::Result<ActorId, Unauthorised> {
        let admitted = self.admitted_read();
        match admitted.get(&connection_id) {
            Some(connection) => Ok(connection.actor_id.clone()),
            None => Err(Unauthorised {
                error: ControllerError::PermissionDenied {
                    detail: "the authority this connection was admitted under has been \
                             withdrawn; open a new connection"
                        .to_owned(),
                },
            }),
        }
    }

    /// The door a connection came through, when its registration stands.
    pub(super) fn door_of(&self, connection_id: ConnectionId) -> Option<Door> {
        self.admitted_read()
            .get(&connection_id)
            .map(|connection| connection.door)
    }

    /// Refuses a retained answer that this host may not give back now: a fence this host owes, a
    /// registration that has been withdrawn or replaced since `admitted` was read.
    ///
    /// Finding a retained answer waits (for the registry, for a store's lock, for a blocking
    /// thread), and section 9 has the host check current authority before a retained receipt goes
    /// back, so a caller whose registration was withdrawn or replaced meanwhile cannot use an old
    /// action identifier to read what the action produced. It is the check every service asks from
    /// inside its work, asked without a deadline: a receipt stays readable after the window that
    /// admitted its action is gone. `admitted` is the revision read beside the first registration
    /// check, and none is read here; a caller that could read none has no registration to answer
    /// under.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::check_registration`] returns, and
    /// [`ControllerError::PermissionDenied`] when there is no revision to check against.
    pub(crate) fn check_retained_answer(
        &self,
        connection_id: ConnectionId,
        admitted: Option<AuthorityRevision>,
    ) -> Result<()> {
        let admitted_revision = admitted.ok_or_else(|| ControllerError::PermissionDenied {
            detail: "the authority this connection was admitted under has been withdrawn; open a \
                     new connection"
                .to_owned(),
        })?;
        self.check_retained_under(&crate::authority::AdmittedMutation {
            connection_id,
            admitted_revision,
            deadline: None,
        })
    }

    /// The check a recorded answer is owed, for a mutation that carries its admission:
    /// [`Self::check_registration`] without the deadline a receipt outlives.
    ///
    /// The places that give back what another attempt of an action recorded ask it through this
    /// function, once the answer is in hand: the door's own check ([`Self::check_retained_answer`]
    /// and the network door's), the transfer service's, the catalogue's and the pairing door's, the
    /// project service's closure ([`Self::retained_in_service`]), and
    /// [`Self::check_retained_in_hand`], which the services that read a record after a wait call.
    /// Two places ask the same thing by other means: the start of the disclosed checks asks
    /// `check_fence` again under its own hold on the registration, and the setup of backups builds
    /// the check by hand in `SetupStands::retained`, from [`Self::check_registration`] without the
    /// deadline.
    pub(crate) fn check_retained_under(
        &self,
        carried: &crate::authority::AdmittedMutation,
    ) -> Result<()> {
        self.check_registration(&crate::authority::AdmittedMutation {
            deadline: None,
            ..*carried
        })
    }

    /// [`Self::check_retained_under`], asked once the answer is in hand, after the point where this
    /// host's own tests stop a retained answer so that a fence can land first.
    pub(crate) async fn check_retained_in_hand(
        &self,
        carried: &crate::authority::AdmittedMutation,
    ) -> Result<()> {
        #[cfg(feature = "testing")]
        self.after_the_retained_lookup.wait().await;
        self.check_retained_under(carried)
    }

    /// Gives back what an earlier attempt of an action recorded, found after this mutation was
    /// admitted: the answer is waited for first, and the registration it arrived under is asked
    /// with it in hand, without the deadline a receipt outlives.
    ///
    /// Section 9 returns a retained receipt to a duplicate only under authority that has not been
    /// withdrawn, so a fence this host owes, or a registration withdrawn or replaced while the
    /// answer was read, stops it. `origin` says the answer was read from a record, and that it was
    /// withheld when the check stops it, so that the door does not tell the refusal as the record's
    /// answer.
    ///
    /// A service that finds its record itself, in asynchronous work, gives it back through here:
    /// the voice, machine group, authority change, installation and create services, whatever the
    /// record holds (a result, a refusal, an outcome that is not known). The services that find it
    /// in a module of their own, or on a blocking thread, ask the same check once the answer is in
    /// hand by other means: the attention, change-set and automation services through
    /// [`Self::check_retained_in_hand`] on each answer they read from a record, the project
    /// service through [`Self::retained_in_service`], the pairing door through its
    /// `pairing_standing` check, the catalogue through its admission's `check_retained`, and the
    /// transfer service through `TransferAdmission::check_retained`. The start of the disclosed
    /// checks reads its record inside the hold on the registration, which keeps a revocation out,
    /// and asks the fence again once the record is read, whatever it holds (an answer, another
    /// request's identifier, a row that cannot be read). The conflict a reused identifier meets,
    /// and a refusal that says what became of the action is not known, found by a claim or a look
    /// after a wait, go back through [`Self::conflict_under_authority`] in the voice, machine group,
    /// authority change and create services, and through the same check in the transfer service and
    /// in the door's claim of an action. The project, change-set, attention, automation and pairing
    /// services hold a reused identifier's conflict to it where their write ends, and a record they
    /// cannot read goes back as a copy does.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::check_registration`] refuses with, and otherwise the answer.
    pub(crate) async fn retained_under_authority(
        &self,
        carried: &crate::authority::AdmittedMutation,
        origin: &mut crate::given::Origin,
        answer: impl std::future::Future<
            Output = crate::given::Recorded<Result<kr_protocol::envelope::ParamsValue>>,
        >,
    ) -> Result<kr_protocol::envelope::ParamsValue> {
        let given = self.retained_given(carried, answer.await).await;
        crate::given::network_door::noting_for_a_shared_wrapper(origin, given)
    }

    /// What an earlier attempt of an action recorded, given back as a copy under the authority
    /// `carried` names, asked once the answer is in hand: the answer, or the check's refusal as a
    /// copy the service withheld.
    pub(crate) async fn retained_given<T>(
        &self,
        carried: &crate::authority::AdmittedMutation,
        recorded: crate::given::Recorded<Result<T>>,
    ) -> Given<Result<T>> {
        #[cfg(feature = "testing")]
        self.after_the_retained_lookup.wait().await;
        recorded.checked_or_reused(|| self.check_retained_under(carried))
    }

    /// What a claim or a lookup that found another attempt's record refuses with, given back only
    /// under the authority this attempt arrived under.
    ///
    /// A reused identifier's conflict names no answer, but it is the host's word about another
    /// attempt's use of the identifier, and the network door shows it only to a caller that is
    /// still registered, so it waits for the same check, asked once it is in hand. A refusal that
    /// says what became of the action is not known (`Uncertain`: a refusal kept under a code this
    /// build cannot read, or a record that cannot be read) is about the record of an action this
    /// copy may have repeated, so it is a copy of what is held, asked the same way: `origin` says
    /// it is read from a record, and that it is withheld when the authority no longer stands. Any
    /// other refusal says nothing of another attempt and is given back as it is.
    pub(crate) async fn conflict_under_authority(
        &self,
        carried: &crate::authority::AdmittedMutation,
        origin: &mut crate::given::Origin,
        found: ControllerError,
    ) -> ControllerError {
        let given = self.conflict_given(carried, found).await;
        crate::given::network_door::noting_for_a_shared_wrapper(origin, given)
    }

    /// [`Self::conflict_under_authority`], with where the refusal came from in its type.
    pub(crate) async fn conflict_given(
        &self,
        carried: &crate::authority::AdmittedMutation,
        found: ControllerError,
    ) -> Given<ControllerError> {
        let copied = matches!(found, ControllerError::Uncertain { .. });
        // The refusal of a share for the subject of one that is still running names that share's
        // action, which is another attempt's word as the conflict is, and is held to the check in
        // the same way.
        let reused = matches!(
            found,
            ControllerError::IdConflict { .. }
                | ControllerError::Refused {
                    code: kr_protocol::error::ErrorCode::DraftConflict,
                    ..
                }
        );
        if !copied && !reused {
            return Given::fresh(found);
        }
        #[cfg(feature = "testing")]
        self.after_the_retained_lookup.wait().await;
        match self.check_retained_under(carried) {
            Ok(()) => Given::of(found, copied),
            Err(lapsed) if copied => Given::withheld(lapsed),
            Err(lapsed) => Given::fresh(lapsed),
        }
    }

    /// The check a recorded answer is owed, for a service that finds it on a blocking thread:
    /// [`Self::check_retained_under`] on the registration `carried` names, handed to the service
    /// beside [`Self::admission_in_service`] and asked with the answer in hand.
    pub(crate) fn retained_in_service(
        self: &Arc<Self>,
        carried: crate::authority::AdmittedMutation,
    ) -> impl Fn() -> std::result::Result<(), ProtocolError> + Send + Sync + 'static {
        let controller = Arc::clone(self);
        move || {
            controller
                .check_retained_under(&carried)
                .map_err(|error| error.to_protocol_error())
        }
    }

    /// Refuses a mutation that a fence this host owes stops, or whose registration or accepted
    /// deadline has lapsed.
    ///
    /// These are the answers a caller can have without waiting for anything, so this can be asked
    /// from inside work that has already begun — a blocking task, a service's own call — where
    /// taking the registry's asynchronous lock is not possible.
    ///
    /// The fence comes first. A withdrawal whose fence could not be raised did not advance the
    /// revision, so every registration still stands under the revision it carries; without the
    /// fence this would let a mutation admitted just before that failure act after it.
    ///
    /// The registration carries the revision it stands under, and that is what makes the reading
    /// sufficient. Both revocations keep it true. [`Self::revoke_authority`] takes every
    /// connection out of the table before anything can observe the revision it installed, so a
    /// mutation whose connection is gone is refused. A revocation that withdraws one device leaves
    /// the rest registered and stamps them with the revision it advanced to, so a mutation
    /// admitted before that point finds its registration standing under a *later* revision than
    /// the one it carries, which is the authority it was admitted under having been replaced. The
    /// registration therefore has to stand under exactly the revision the mutation carries: a
    /// lower one is a registration this host has already replaced, and a higher one is a
    /// revocation this mutation predates.
    ///
    /// The order is the contract's: authority first, then freshness, so a caller that may act on a
    /// spent deadline cannot read past a withdrawal with it.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] while a fence is owed and for a registration
    /// that has been withdrawn or replaced, and [`ControllerError::WindowExpired`] for a deadline
    /// that has passed.
    pub(crate) fn check_registration(
        &self,
        admission: &crate::authority::AdmittedMutation,
    ) -> Result<()> {
        self.check_registration_in(&self.admitted_read(), admission)
    }

    /// Runs `commit` while a mutation's registration is held standing, and refuses it where
    /// [`Self::check_registration`] would: a fence owed, the registration withdrawn or replaced,
    /// or the deadline passed.
    ///
    /// [`Self::check_registration`] answers for the moment it is asked. A change that becomes
    /// durable later asks here instead: the hold on commits is taken for reading from the check to
    /// the end of `commit`, and revoking authority and raising a refusal of the authority feed take
    /// it for writing ([`Self::withdraw_hold`]), so each is ordered wholly before the check or
    /// wholly after the commit. The connection table itself is held only for the check, so a
    /// request, a key, an output batch and a connection that is registered never wait for a
    /// commit, however long it takes. A connection's end does not wait for it either: its
    /// registration goes when the commit has ended ([`Self::deregister`]). A revocation or a raise
    /// that lands meanwhile does wait for it, holding the registry, which delays the requests that
    /// need the registry until the commit has ended, and the commits that begin behind it wait for
    /// it too. `commit` is synchronous and awaits nothing, because the hold is a synchronous lock
    /// that every revocation waits on. It may be a store transaction, including its sync to disk,
    /// and holds nothing else of this host's that a withdrawal takes.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::check_registration`] returns, in which case `commit` did not run.
    pub(crate) fn under_registration<T>(
        &self,
        admission: &crate::authority::AdmittedMutation,
        commit: impl FnOnce() -> T,
    ) -> Result<T> {
        // Letting go of the hold, at the end of the commit or by a panic in it, withdraws the
        // registrations of the connections that ended meanwhile.
        let _hold: CommitHold<'_> = Held {
            guard: Some(
                self.commit_hold
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
            controller: self,
        };
        let checked = self.check_registration_in(&self.admitted_read(), admission);
        checked.map(|()| commit())
    }

    pub(crate) fn check_setup_registration(
        &self,
        admission: &crate::authority::AdmittedMutation,
    ) -> Result<()> {
        let table = self.admitted.try_read().map_err(|_| {
            ControllerError::supervision("the registration table is busy".to_owned())
        })?;
        self.check_registration_with(&table, admission, |connection| {
            if connection.door == Door::Network {
                let shares = connection.shares.try_lock().map_err(|_| {
                    ControllerError::supervision("the connection shares are busy".to_owned())
                })?;
                if let Some(refusal) = self.feed_refusal(connection.grant.as_ref()).or_else(|| {
                    shares
                        .values()
                        .find_map(|share| self.feed_refusal(Some(share)))
                }) {
                    return Err(ControllerError::PermissionDenied {
                        detail: refusal.detail(),
                    });
                }
            }
            Ok(())
        })
    }

    pub(crate) fn try_setup_registration<T>(
        &self,
        admission: &crate::authority::AdmittedMutation,
        commit: impl FnOnce() -> T,
    ) -> Result<T> {
        let _hold: CommitHold<'_> = Held {
            guard: Some(self.commit_hold.try_read().map_err(|_| {
                ControllerError::supervision("a registration is changing".to_owned())
            })?),
            controller: self,
        };
        self.check_setup_registration(admission)?;
        Ok(commit())
    }

    /// [`Self::under_registration`] for a service that reads the record of an action under the
    /// hold and gives back what it finds there.
    ///
    /// The registration is asked first, as everywhere: a fence this host owes, a registration
    /// withdrawn or replaced. The deadline is not: a receipt outlives the window that admitted its
    /// action (section 9). `commit` is given the check to ask where it begins something new, which
    /// refuses a mutation that carries no freshness as well as one whose deadline has passed.
    ///
    /// # Errors
    ///
    /// Returns what the registration check refuses with, in which case `commit` did not run.
    pub(crate) fn under_registration_until_it_begins<T>(
        &self,
        admission: &crate::authority::AdmittedMutation,
        commit: impl FnOnce(&dyn Fn() -> Result<()>) -> T,
    ) -> Result<T> {
        let _hold: CommitHold<'_> = Held {
            guard: Some(
                self.commit_hold
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
            controller: self,
        };
        self.check_registration_in(
            &self.admitted_read(),
            &crate::authority::AdmittedMutation {
                deadline: None,
                ..*admission
            },
        )?;
        Ok(commit(&|| {
            self.check_registration_in(&self.admitted_read(), admission)?;
            if admission.deadline.is_none() {
                return Err(carries_no_freshness());
            }
            Ok(())
        }))
    }

    /// Returns the wall-clock deadline a mutation was accepted under, for the receipt it leaves.
    ///
    /// The deadline decides on the continuous clock. A receipt carries a wall-clock one, because
    /// that is what a person and the wire read, so what is left of it is measured on the clock
    /// that decides it and laid over the wall clock now.
    pub(crate) fn receipt_deadline_ms(
        &self,
        admission: &crate::authority::AdmittedMutation,
    ) -> Option<u64> {
        let deadline = admission.deadline?;
        let remaining = u64::try_from(
            deadline
                .saturating_duration_since(self.clock.now())
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        Some(kr_ipc::now_ms().get().saturating_add(remaining))
    }

    /// [`Self::check_registration`], for a caller that already holds the connection table.
    ///
    /// A caller that writes a marker under that table, so that a revocation cannot withdraw the
    /// registration between the answer and the marker, asks here rather than taking the table a
    /// second time.
    ///
    /// # Errors
    ///
    /// As [`Self::check_registration`].
    pub(super) fn check_registration_in(
        &self,
        admitted: &BTreeMap<ConnectionId, AdmittedConnection>,
        admission: &crate::authority::AdmittedMutation,
    ) -> Result<()> {
        self.check_registration_with(admitted, admission, |connection| {
            if let Some(refused) = self.refusal_of_the_feed_for(Some(connection)) {
                return Err(refused);
            }
            Ok(())
        })
    }

    fn check_registration_with(
        &self,
        admitted: &BTreeMap<ConnectionId, AdmittedConnection>,
        admission: &crate::authority::AdmittedMutation,
        feed: impl FnOnce(&AdmittedConnection) -> Result<()>,
    ) -> Result<()> {
        self.check_fence()?;
        let Some(connection) = admitted.get(&admission.connection_id) else {
            return Err(ControllerError::PermissionDenied {
                detail: crate::authority::AdmissionLapse::Deregistered.to_string(),
            });
        };
        if connection.admitted_revision != admission.admitted_revision {
            return Err(ControllerError::PermissionDenied {
                detail: crate::authority::AdmissionLapse::Revoked.to_string(),
            });
        }
        feed(connection)?;
        // The feed's check took the connection's shares lock, and what lands while it waited is
        // read here, after that lock, as the last reading of the check: the footing's one question
        // takes no lock, so nothing can be waited for after it. It asks the fence, the revision,
        // the registration's latch and the deadline, in that order.
        #[cfg(feature = "testing")]
        self.before_the_last_fence_read.wait();
        self.footing_of(admission, connection)
            .stands(super::footing::Ask::MUTATION)
    }

    /// The footing of a mutation that a handler carries to its effect, made once at the handler's
    /// entry: one read of the connection table finds the registration the mutation was admitted
    /// under, and every later question of the footing reads atomics and clocks alone. A
    /// registration that has gone, or was replaced under another revision, has no footing, and the
    /// lapse says which: a door that must refuse tells it in the registration's own words with
    /// [`super::footing::admission_refusal`], as [`Self::check_registration`] does, and a door
    /// that hands the mutation on gives the lapse to what refuses for it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::authority::AdmissionLapse::Deregistered`] for a registration that has been
    /// withdrawn and [`crate::authority::AdmissionLapse::Revoked`] for one that was replaced.
    pub(super) fn footing_of_a_mutation(
        &self,
        admission: &crate::authority::AdmittedMutation,
    ) -> std::result::Result<super::footing::Footing, crate::authority::AdmissionLapse> {
        let admitted = self.admitted_read();
        let Some(connection) = admitted.get(&admission.connection_id) else {
            return Err(crate::authority::AdmissionLapse::Deregistered);
        };
        if connection.admitted_revision != admission.admitted_revision {
            return Err(crate::authority::AdmissionLapse::Revoked);
        }
        Ok(self.footing_of(admission, connection))
    }

    /// The footing of `admission` on the registration `connection` that a read of the connection
    /// table found: the revision and the deadline the mutation was admitted under, and the
    /// registration's own latch.
    fn footing_of(
        &self,
        admission: &crate::authority::AdmittedMutation,
        connection: &AdmittedConnection,
    ) -> super::footing::Footing {
        super::footing::Footing::admitted(
            Arc::clone(&self.copies),
            admission.connection_id,
            admission.admitted_revision,
            connection.latch.clone(),
            admission.deadline,
        )
    }

    /// Returns the authority revision a connection was admitted under.
    #[cfg(test)]
    pub(super) fn admitted_revision(
        &self,
        connection_id: ConnectionId,
    ) -> Result<AuthorityRevision> {
        let admitted = self.admitted_read();
        admitted.get(&connection_id).map_or_else(
            || {
                Err(ControllerError::PermissionDenied {
                    detail: "the authority this connection was admitted under has been withdrawn; \
                             open a new connection"
                        .to_owned(),
                })
            },
            |connection| Ok(connection.admitted_revision),
        )
    }

    /// The footing of a request that arrived on `connection_id`: the registration as it stands,
    /// its revision and its latch, with the `deadline` the request was accepted under. It is read
    /// under the connection table's read lock once, here, and every later question of the footing
    /// reads atomics and clocks alone.
    ///
    /// A connection that is not registered has been withdrawn, and the registration's own words
    /// refuse it.
    ///
    /// # Errors
    ///
    /// Returns the refusal of a connection whose authority was withdrawn.
    pub(super) fn footing_on(
        &self,
        connection_id: ConnectionId,
        deadline: Option<kr_transport::clock::ContinuousInstant>,
    ) -> Result<super::footing::Footing> {
        let admitted = self.admitted_read();
        let connection = admitted.get(&connection_id).ok_or_else(|| {
            super::footing::admission_refusal(crate::authority::AdmissionLapse::Deregistered)
        })?;
        Ok(super::footing::Footing::admitted(
            Arc::clone(&self.copies),
            connection_id,
            connection.admitted_revision,
            connection.latch.clone(),
            deadline,
        ))
    }

    /// The footing of a request that arrived on a network connection: the revision the request was
    /// admitted under and the latch of that connection's write boundary, which is the latch its
    /// registration holds once the first boundary is built. It has no deadline, since a record
    /// that a request finds outlives the window that admitted it.
    ///
    /// Reads nothing: every member is carried by the caller. The registration's own latch is not
    /// read from the table, because a registration has none before its first boundary exists.
    pub(crate) fn footing_of_a_network_request(
        &self,
        connection_id: ConnectionId,
        admitted_revision: AuthorityRevision,
        latch: &Arc<std::sync::atomic::AtomicBool>,
    ) -> super::footing::Footing {
        super::footing::Footing::admitted(
            Arc::clone(&self.copies),
            connection_id,
            admitted_revision,
            Some(Arc::clone(latch)),
            None,
        )
    }

    /// Records that a connection decides a request under `grant_id`, so that a revocation of it
    /// reaches this connection. Returns whether the connection is still registered: one that is
    /// not has been withdrawn and acts under nothing.
    ///
    /// Called before the grant's record is read, so a revocation either finds this connection
    /// registered under the grant and withdraws it, or has committed already and the record read
    /// after this call says so.
    pub(crate) fn note_acting(
        &self,
        connection_id: ConnectionId,
        grant_id: kr_protocol::ids::GrantId,
    ) -> bool {
        self.admitted_read()
            .get(&connection_id)
            .map(|registration| registration.note(grant_id))
            .is_some()
    }

    /// Records the share a connection decides a request under, as the grant store holds it, so
    /// that what the authority feed refuses of a share is asked where its work commits.
    ///
    /// Called after the share's record was read, which is after [`Self::note_acting`] noted it.
    pub(crate) fn note_share(
        &self,
        connection_id: ConnectionId,
        grant: &kr_protocol::grant::Grant,
    ) {
        if let Some(registration) = self.admitted_read().get(&connection_id) {
            registration
                .shares
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(grant.grant_id, grant.clone());
        }
    }

    /// The grants a connection has decided a request under, so a revocation of any of them
    /// reaches it. A connection that is not registered has none.
    pub(crate) fn noted_grants(
        &self,
        connection_id: ConnectionId,
    ) -> std::collections::BTreeSet<kr_protocol::ids::GrantId> {
        self.admitted_read()
            .get(&connection_id)
            .map(AdmittedConnection::noted)
            .unwrap_or_default()
    }

    /// Withdraws one connection's registration.
    ///
    /// A withdrawal is ordered after every commit that stands on a registration and every other
    /// withdrawal. Where one is under way, the connection is noted as ended and its registration
    /// goes when whoever holds the registrations lets go ([`Self::settle_ended`]): nothing waits
    /// for it, and no withdrawal is queued that would hold the commits that begin meanwhile off.
    pub(super) fn deregister(&self, connection_id: ConnectionId) {
        if let Some(mut table) = self.try_admitted_withdraw() {
            table.remove(&connection_id);
            return;
        }
        self.ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(connection_id);
        // The holder can have let go between the attempt above and the note.
        self.settle_ended();
    }

    /// Withdraws the registrations of the connections that ended while the registrations were
    /// held, once nothing holds them. Whoever holds them settles the rest when it lets go: a
    /// commit that stands on a registration ([`CommitHold`]) and a withdrawal ([`WithdrawHold`])
    /// both do. A connection that ends while this holds them is withdrawn by the next turn of
    /// its loop.
    fn settle_ended(&self) {
        while self.ended_waiting() {
            let Some(hold) = self.try_commit_write() else {
                return;
            };
            let mut table = self.admitted_write();
            self.remove_ended(&mut table);
            drop(table);
            drop(hold);
        }
    }

    /// Whether a connection has ended whose registration is still to go.
    fn ended_waiting(&self) -> bool {
        !self
            .ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    /// Removes from `table` the registrations of the connections that ended while the
    /// registrations were held.
    fn remove_ended(&self, table: &mut BTreeMap<ConnectionId, AdmittedConnection>) {
        let ended = std::mem::take(
            &mut *self
                .ended
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for connection_id in ended {
            table.remove(&connection_id);
        }
    }

    /// Ties the latch of a connection's write boundary to its registration, so that the
    /// registration going sets it ([`AdmittedConnection`]).
    ///
    /// Done once for a connection, when its first boundary is built and before anything can be sent
    /// on it: the connection's other boundaries share that latch. A registration
    /// already gone sets the latch at once: the connection was withdrawn before its boundary
    /// existed. The table is held across the attachment, and a registration is removed under the
    /// same lock, so the latch is set either here or by the removal, never by neither.
    pub(crate) fn latch_registration(
        &self,
        connection_id: ConnectionId,
        latch: &Arc<std::sync::atomic::AtomicBool>,
    ) {
        let mut admitted = self.admitted_write();
        match admitted.get_mut(&connection_id) {
            Some(registration) => {
                debug_assert!(
                    registration.latch.is_none(),
                    "a registration holds the latch of one write boundary"
                );
                registration.latch = Some(Arc::clone(latch));
            }
            None => latch.store(true, std::sync::atomic::Ordering::Release),
        }
    }

    /// Takes the dispatch lease a remote-origin mutation needs, and returns it.
    ///
    /// Section 9 requires a live worker-held authority lease from the current controller generation
    /// and revision for remote dispatch. A locally authenticated caller is not remote dispatch and
    /// needs none, which is why the ingress decides rather than the method.
    ///
    /// A fence this host owes refuses the lease. The fence is asked after the lease is taken, and
    /// not before: a debt is published without the revision moving, so the issuer still holds every
    /// worker's acknowledgement of the revision in force and renews on it, and only this keeps a
    /// lease from being handed out while the withdrawal is owed. It stays refused until the barrier
    /// that retires the debt has had the issuer adopt the revision it advanced to, which
    /// [`Self::withdraw`] orders before the debt is let go, and the worker has acknowledged that
    /// revision. Nothing here stops a lease taken just before the debt was published: it dispatches
    /// for what is left of its five seconds, which is the bound section 9 gives a lease, and its
    /// lapse completes nothing, since a barrier completes only by a worker's acknowledgement or a
    /// confirmed end. No renewal is stopped when a debt is published, because an acknowledgement of
    /// the revision still in force would lift the stop.
    ///
    /// # Errors
    ///
    /// Returns [`LeaseDenied::NotAcknowledged`] when the worker has not acknowledged the revision in
    /// force, or the revision moved while the lease was taken, which an announcement to it can
    /// change, and [`LeaseDenied::Stopped`] for what one cannot: a generation this daemon no longer
    /// holds, or a fence it owes.
    pub(super) async fn dispatch_lease(
        &self,
        session_id: SessionId,
        actor: &kr_protocol::actor::ActorEnvelope,
    ) -> std::result::Result<Option<kr_transport::lease::DispatchLease>, LeaseDenied> {
        if actor.ingress != kr_protocol::actor::ActorIngress::PairedDevice {
            return Ok(None);
        }
        let not_acknowledged = || {
            LeaseDenied::NotAcknowledged(ControllerError::PermissionDenied {
                detail: "the worker has not acknowledged this environment's authority revision, \
                         so no remote action can be dispatched to it"
                    .to_owned(),
            })
        };
        let lease = match self
            .leases
            .renew(session_id, self.generation, &*self.clock)
            .map_err(|error| {
                LeaseDenied::Stopped(ControllerError::supervision(error.to_string()))
            })? {
            Ok(lease) => lease,
            Err(LeaseRefusal::GenerationReplaced) => {
                return Err(LeaseDenied::Stopped(ControllerError::PermissionDenied {
                    detail: "this daemon no longer holds the generation this lease was issued \
                             under"
                        .to_owned(),
                }));
            }
            Err(LeaseRefusal::RevisionNotAcknowledged | LeaseRefusal::NoLease) => {
                return Err(not_acknowledged());
            }
        };
        self.check_fence().map_err(LeaseDenied::Stopped)?;
        // A barrier that advanced the revision after this lease was taken has left it a lease for
        // the revision it replaced: no lease at all, which a worker's acknowledgement of the new
        // revision gives.
        if lease.authority_revision != self.leases.authority_revision() {
            return Err(not_acknowledged());
        }
        Ok(Some(lease))
    }

    /// Issues an action window for one authenticated connection.
    ///
    /// # Errors
    ///
    /// Returns an error when the random generator is unavailable.
    pub(super) fn issue_window(&self, connection_id: ConnectionId) -> Result<ActionWindow> {
        self.windows
            .issue(connection_id, self.boot_epoch)
            .map_err(|error| ControllerError::supervision(error.to_string()))
    }

    /// Checks the envelope of a mutation this daemon is asked to perform.
    ///
    /// The target says which environment the effect belongs to, and the window says whether this
    /// is a first admission the host will accept at all. Both are checked before the create token
    /// reaches the registry, so an expired window never reserves a session.
    pub(super) fn check_envelope(
        &self,
        connection_id: ConnectionId,
        mutation: &MutationRequest,
        method: Method,
        received_at: kr_transport::clock::ContinuousInstant,
    ) -> std::result::Result<AcceptedDeadline, EnvelopeRefused> {
        self.envelope_checked(connection_id, mutation, method, received_at)
            .map_err(|error| EnvelopeRefused { error })
    }

    fn envelope_checked(
        &self,
        connection_id: ConnectionId,
        mutation: &MutationRequest,
        method: Method,
        received_at: kr_transport::clock::ContinuousInstant,
    ) -> Result<AcceptedDeadline> {
        // The registry decides first: an unlisted name, a version this build does not implement
        // and an ingress that may not reach the method are all refused before a parameter is read.
        let entry = listed_for_a_local_caller(mutation.method.as_str(), mutation.method_version)?;
        if !matches!(method, Method::AgentPromptSubmit | Method::AgentPromptQueue) {
            crate::transfer::without_draft(mutation)
                .map_err(|error| ControllerError::refused(&error))?;
        }
        mutation
            .target
            .validate()
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        if mutation.target.environment_id != self.paths.environment_id() {
            return Err(ControllerError::InvalidArgument(format!(
                "this daemon owns environment {}",
                self.paths.environment_id()
            )));
        }
        // The target and the parameters have to name the same subject. A close that pointed at
        // one session and carried another in its parameters would close the one nobody addressed.
        // Creation is where the selector table and the envelope differ for a good reason:
        // `session.create` selects a session because it allocates one, and no request can name a
        // session that does not exist yet, so its subject is the environment.
        match method {
            Method::SessionClose => {
                let named = mutation
                    .target
                    .session_id
                    .as_ref()
                    .copied()
                    .ok_or_else(|| {
                        ControllerError::InvalidArgument(format!(
                            "{} names the session it acts on",
                            entry.name
                        ))
                    })?;
                let params: SessionCloseParams = parse(&mutation.params)?;
                if params.session_id != named {
                    return Err(ControllerError::InvalidArgument(
                        "the request's target and its parameters name different sessions"
                            .to_owned(),
                    ));
                }
            }
            // A prompt acts on the session its target names, and its parameters name the draft or
            // the text and the session's agent. A prompt addressed to one session and carrying the
            // subject of another would be sent to the one nobody addressed.
            Method::AgentPromptSubmit | Method::AgentPromptQueue => {
                let named = mutation
                    .target
                    .session_id
                    .as_ref()
                    .copied()
                    .ok_or_else(|| {
                        ControllerError::InvalidArgument(format!(
                            "{} names the session it acts on",
                            entry.name
                        ))
                    })?;
                let params: kr_protocol::agent::AgentPromptParams = parse(&mutation.params)?;
                if params.target.subject.session_id != named {
                    return Err(ControllerError::InvalidArgument(
                        "the request's target and its parameters name different sessions"
                            .to_owned(),
                    ));
                }
            }
            Method::SessionCreate => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "a create allocates the session it is for, so it names none".to_owned(),
                    ));
                }
                let params: SessionCreateParams = parse(&mutation.params)?;
                if params.environment_id != mutation.target.environment_id {
                    return Err(ControllerError::InvalidArgument(
                        "the request's target and its parameters name different environments"
                            .to_owned(),
                    ));
                }
            }
            // A skill installation is the host's, not a session's, so its target names the
            // environment and nothing else. A request that named a session here would be asking
            // for an installation scoped to something installations do not have.
            Method::AgentToolsInstall
            | Method::AgentToolsInstallUser
            | Method::AgentToolsRemove => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "an installation belongs to this host, not to a session".to_owned(),
                    ));
                }
                if method == Method::AgentToolsInstallUser {
                    let _: kr_protocol::skill::AgentToolsInstallUserParams =
                        parse(&mutation.params)?;
                } else {
                    let _: kr_protocol::skill::AgentToolsParams = parse(&mutation.params)?;
                }
            }
            // Sharing acts on a session, and the session it acts on is the one its target names.
            Method::GrantCreate => {
                let named = mutation
                    .target
                    .session_id
                    .as_ref()
                    .copied()
                    .ok_or_else(|| {
                        ControllerError::InvalidArgument(format!(
                            "{} names the session it shares",
                            entry.name
                        ))
                    })?;
                let params: kr_protocol::sharing::GrantCreateParams = parse(&mutation.params)?;
                if params.session_id != named {
                    return Err(ControllerError::InvalidArgument(
                        "the request's target and its parameters name different sessions"
                            .to_owned(),
                    ));
                }
            }
            // So does a transfer of its control.
            Method::GrantTransfer => {
                let named = mutation
                    .target
                    .session_id
                    .as_ref()
                    .copied()
                    .ok_or_else(|| {
                        ControllerError::InvalidArgument(format!(
                            "{} names the session whose control it hands over",
                            entry.name
                        ))
                    })?;
                let params: kr_protocol::sharing::GrantTransferParams = parse(&mutation.params)?;
                if params.session_id != named {
                    return Err(ControllerError::InvalidArgument(
                        "the request's target and its parameters name different sessions"
                            .to_owned(),
                    ));
                }
            }
            // A revocation acts on a grant or a device, both of which belong to this host rather
            // than to one session: a grant can cover several sessions, and a device holds several
            // grants. A request that named a session here would be asking for a revocation scoped
            // to something revocations do not have.
            Method::GrantRevoke => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "a grant belongs to this host, not to one session".to_owned(),
                    ));
                }
                let _: kr_protocol::sharing::GrantRevokeParams = parse(&mutation.params)?;
            }
            Method::DeviceRevoke => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "a device belongs to this host, not to one session".to_owned(),
                    ));
                }
                let _: kr_protocol::sharing::DeviceRevokeParams = parse(&mutation.params)?;
            }
            // An enrolment, a removal and a refresh all act on this host's own record of the
            // environments it reaches, not on a session. A request that named a session here
            // would be asking for a record scoped to something the record does not have.
            Method::EnvironmentEnrol | Method::EnvironmentForget | Method::EnvironmentRefresh => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "an enrolled environment belongs to this host, not to one session"
                            .to_owned(),
                    ));
                }
            }
            // A handover acts on this daemon, which serves the whole environment, not on a session.
            Method::HostUpdateHandover => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "a handover belongs to this environment's daemon, not to one session"
                            .to_owned(),
                    ));
                }
                let _: kr_protocol::update::HostUpdateHandoverParams = parse(&mutation.params)?;
            }
            Method::DevicePreviewKeyUpdate => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "a device belongs to this host, not to one session".to_owned(),
                    ));
                }
                let _: kr_protocol::sharing::DevicePreviewKeyUpdateParams =
                    parse(&mutation.params)?;
            }
            // A notification destination belongs to this environment, not to a session. The
            // credential is checked here, before the action is claimed, so a credential of the
            // wrong shape is refused without holding its action identifier.
            Method::DeliveryDestinationSecretSet => {
                if mutation.target.session_id.as_ref().is_some()
                    || mutation.target.application_instance_id.is_present()
                {
                    return Err(ControllerError::InvalidArgument(
                        "a notification destination belongs to this environment, not to one \
                         session"
                            .to_owned(),
                    ));
                }
                let params = secret_params(&mutation.params)?;
                destination_identifier(&params.destination_id)?;
                crate::push::external::check_secret(&params.secret)
                    .map_err(ControllerError::InvalidArgument)?;
            }
            // The login a proxy asks for belongs to this host's environment. The parameters are
            // read here, before the change is made, so a login of the wrong shape is refused with
            // nothing written.
            Method::NetworkProxyLoginSet | Method::NetworkProxyLoginClear => {
                if mutation.target.session_id.as_ref().is_some()
                    || mutation.target.application_instance_id.is_present()
                {
                    return Err(ControllerError::InvalidArgument(
                        "the proxy login belongs to this environment, not to one session"
                            .to_owned(),
                    ));
                }
                if method == Method::NetworkProxyLoginSet {
                    proxy_login_params(&mutation.params)?;
                } else {
                    proxy_login_clear_params(&mutation.params)?;
                }
            }
            // The key for voice calls on the owner's own account belongs to this environment, not
            // to a session. Its shape is checked here, before the action is claimed, so a key of
            // the wrong shape is refused without holding its action identifier.
            Method::VoiceCredentialSet => {
                if mutation.target.session_id.as_ref().is_some()
                    || mutation.target.application_instance_id.is_present()
                {
                    return Err(ControllerError::InvalidArgument(
                        "a voice key belongs to this environment, not to one session".to_owned(),
                    ));
                }
                let params =
                    super::authority_changes::voice_credential_set_params(&mutation.params)?;
                kr_protocol::voice_credential::check_voice_key(&params.key)
                    .map_err(|rule| ControllerError::InvalidArgument(rule.to_owned()))?;
            }
            Method::VoiceCredentialForgetCalls => {
                if mutation.target.session_id.as_ref().is_some()
                    || mutation.target.application_instance_id.is_present()
                {
                    return Err(ControllerError::InvalidArgument(
                        "a voice key belongs to this environment, not to one session".to_owned(),
                    ));
                }
                let _: kr_protocol::voice_credential::VoiceCredentialForgetCallsParams =
                    parse(&mutation.params)?;
            }
            Method::VoiceCredentialRemove => {
                if mutation.target.session_id.as_ref().is_some()
                    || mutation.target.application_instance_id.is_present()
                {
                    return Err(ControllerError::InvalidArgument(
                        "a voice key belongs to this environment, not to one session".to_owned(),
                    ));
                }
                let _: kr_protocol::voice_credential::VoiceCredentialRemoveParams =
                    parse(&mutation.params)?;
            }
            // The host's sign-ins, the managed account's and the storage account's, belong to the
            // environment, not to a session.
            Method::AccountSignIn
            | Method::AccountSignOut
            | Method::AccountStorageSignIn
            | Method::AccountStorageSignOut => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "this host's sign-in belongs to this environment, not to one session"
                            .to_owned(),
                    ));
                }
                match method {
                    Method::AccountSignIn | Method::AccountStorageSignIn => {
                        let _: kr_protocol::host_account::AccountSignInParams =
                            parse(&mutation.params)?;
                    }
                    _ => {
                        let _: kr_protocol::host_account::AccountSignOutParams =
                            parse(&mutation.params)?;
                    }
                }
            }
            // Where notifications go is the environment's, not one session's. What a configuration
            // asks is checked here, before the action is claimed, with refusals that repeat
            // nothing of the request: an address can carry a token.
            Method::DeliveryDestinationConfigure => {
                if mutation.target.session_id.as_ref().is_some()
                    || mutation.target.application_instance_id.is_present()
                {
                    return Err(ControllerError::InvalidArgument(
                        "a notification destination belongs to this environment, not to one \
                         session"
                            .to_owned(),
                    ));
                }
                let params = configure_params(&mutation.params)?;
                validate_configuration(&params)?;
                if let Some(secret) = params.secret.as_ref() {
                    crate::push::external::check_secret(secret)
                        .map_err(ControllerError::InvalidArgument)?;
                }
            }
            Method::DeliveryDestinationRemove => {
                if mutation.target.session_id.as_ref().is_some()
                    || mutation.target.application_instance_id.is_present()
                {
                    return Err(ControllerError::InvalidArgument(
                        "a notification destination belongs to this environment, not to one \
                         session"
                            .to_owned(),
                    ));
                }
                destination_identifier(&remove_params(&mutation.params)?.destination_id)?;
            }
            // Setting backups up belongs to the environment, not to a session.
            Method::BackupEnable => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "this host's backups belong to this environment, not to one session"
                            .to_owned(),
                    ));
                }
                let _: kr_protocol::backup_setup::BackupEnableParams = parse(&mutation.params)?;
            }
            // Moving the recovery bundle on belongs to the environment, not to a session.
            Method::BackupBundleWrite => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "this host's backups belong to this environment, not to one session"
                            .to_owned(),
                    ));
                }
                let _: kr_protocol::backup_bundle::BackupBundleWriteParams =
                    parse(&mutation.params)?;
            }
            // The disclosed checks belong to the environment: they run in a session's worker that
            // the daemon chooses, so the target names none. What is checked here is the request,
            // before the run is started, so a path that is not one is refused and not kept.
            Method::EnvironmentCapabilitiesCheck => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "the disclosed checks belong to this environment, not to one session"
                            .to_owned(),
                    ));
                }
                let params: kr_protocol::desktop::EnvironmentCapabilitiesCheckParams =
                    parse(&mutation.params)?;
                if params.environment_id != self.paths.environment_id() {
                    return Err(ControllerError::InvalidArgument(format!(
                        "this daemon owns environment {}",
                        self.paths.environment_id()
                    )));
                }
                if let Some(file) = params.authorised_file.as_ref()
                    && (file.len() > kr_protocol::desktop::MAX_AUTHORISED_FILE_BYTES
                        || !std::path::Path::new(file).is_absolute())
                {
                    return Err(ControllerError::InvalidArgument(
                        "the file to read has to be an absolute path of at most 4096 bytes"
                            .to_owned(),
                    ));
                }
            }
            // Privacy mode belongs to the environment, not to a session.
            Method::PrivacySet => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "privacy mode belongs to this environment, not to one session".to_owned(),
                    ));
                }
                let _: kr_protocol::privacy::PrivacySetParams = parse(&mutation.params)?;
            }
            // The copies privacy mode lists belong to the environment, not to a session.
            Method::PrivacyRetainedDelete => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "the copies privacy mode lists belong to this environment, not to one \
                         session"
                            .to_owned(),
                    ));
                }
                let _: kr_protocol::privacy::PrivacyRetainedDeleteParams = parse(&mutation.params)?;
            }
            // The description settings and the fetch of the model's files belong to the
            // environment: the target names it and no session.
            _ if crate::describe::serves(method) => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(format!(
                        "{} acts on this environment's descriptions, not on one session",
                        entry.name
                    )));
                }
                match method {
                    Method::DescriptionConfigure => {
                        let _: kr_protocol::describe::DescriptionConfigureParams =
                            parse(&mutation.params)?;
                    }
                    _ => {
                        let _: kr_protocol::describe::DescriptionDownloadParams =
                            parse(&mutation.params)?;
                    }
                }
            }
            // A rename acts on a session, and the session it acts on is the one its target names.
            Method::SessionRename => {
                let named = mutation
                    .target
                    .session_id
                    .as_ref()
                    .copied()
                    .ok_or_else(|| {
                        ControllerError::InvalidArgument(format!(
                            "{} names the session it renames",
                            entry.name
                        ))
                    })?;
                let params: kr_protocol::describe::SessionRenameParams = parse(&mutation.params)?;
                if params.session_id != named {
                    return Err(ControllerError::InvalidArgument(
                        "the request's target and its parameters name different sessions"
                            .to_owned(),
                    ));
                }
            }
            // An organisation's policy is this host's, not a session's. A request that named a
            // session here would be asking for a policy scoped to something it does not have.
            Method::OrganisationEnrol | Method::OrganisationPolicyApply => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "an organisation's policy belongs to this host, not to one session"
                            .to_owned(),
                    ));
                }
                if method == Method::OrganisationEnrol {
                    let _: kr_protocol::organisation::OrganisationEnrolParams =
                        parse(&mutation.params)?;
                } else {
                    let _: kr_protocol::organisation::OrganisationPolicyApplyParams =
                        parse(&mutation.params)?;
                }
            }
            Method::MembershipPresent => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "a membership lease belongs to this host, not to one session".to_owned(),
                    ));
                }
                let _: kr_protocol::organisation::MembershipPresentParams =
                    parse(&mutation.params)?;
            }
            Method::OrganisationExclusiveSet | Method::OrganisationWithdraw => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "an organisation's policy belongs to this host, not to one session"
                            .to_owned(),
                    ));
                }
                if method == Method::OrganisationWithdraw {
                    let _: kr_protocol::organisation::OrganisationWithdrawParams =
                        parse(&mutation.params)?;
                } else {
                    let _: kr_protocol::organisation::OrganisationExclusiveSetParams =
                        parse(&mutation.params)?;
                }
            }
            // The policy this host holds belongs to the host, not to a session.
            Method::HostPolicyConfirm => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "the policy this host holds belongs to this host, not to one session"
                            .to_owned(),
                    ));
                }
                let _: kr_protocol::organisation::HostPolicyConfirmParams =
                    parse(&mutation.params)?;
            }
            // The launch commands this host saves belong to the host, not to one session.
            Method::ShellLaunchCommandsSave | Method::ShellLaunchCommandsRemove => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "the launch commands belong to this host, not to one session".to_owned(),
                    ));
                }
                if method == Method::ShellLaunchCommandsSave {
                    let _: kr_protocol::launch_commands::ShellLaunchCommandsSaveParams =
                        parse(&mutation.params)?;
                } else {
                    let _: kr_protocol::launch_commands::ShellLaunchCommandsRemoveParams =
                        parse(&mutation.params)?;
                }
            }
            // The search path belongs to this host, not to one session.
            Method::HostSearchPathReport => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "a search path report is for this host and cannot name a session"
                            .to_owned(),
                    ));
                }
                let _: kr_protocol::agent_programs::HostSearchPathReportParams =
                    parse(&mutation.params)?;
            }
            // A stop acts on this environment's daemon, which serves the whole environment, not on
            // a session.
            Method::HostStop => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "a stop request is for this environment's control daemon and cannot name a \
                         session"
                            .to_owned(),
                    ));
                }
                let _: kr_protocol::update::HostStopParams = parse(&mutation.params)?;
            }
            // A machine group step changes this environment's own record, not a session's. A
            // request that named a session here would be asking for a record scoped to something
            // the record does not have.
            Method::MachineJoin | Method::MachineMerge | Method::MachineSplit => {
                if mutation.target.session_id.as_ref().is_some() {
                    return Err(ControllerError::InvalidArgument(
                        "a machine group belongs to this environment, not to one session"
                            .to_owned(),
                    ));
                }
                super::machine_group::check_step(method, &mutation.params)?;
            }
            _ if crate::voice::VoiceModule::serves(method) => {
                crate::voice::VoiceModule::check_subject(method, mutation)?;
            }
            _ if crate::transfer::TransferModule::serves(method) => {
                crate::transfer::TransferModule::check_subject(method, mutation)?;
            }
            _ if crate::project::ProjectModule::serves(method) => {
                crate::project::ProjectModule::check_subject(method, mutation)?;
            }
            _ if crate::catalogue::CatalogueModule::serves(method) => {
                crate::catalogue::CatalogueModule::check_subject(method, mutation)?;
            }
            _ if crate::changeset::ChangeSetModule::serves(method) => {
                crate::changeset::ChangeSetModule::check_subject(method, mutation)?;
            }
            _ if crate::automation::AutomationModule::serves(method) => {
                crate::automation::AutomationModule::check_subject(method, mutation)?;
            }
            _ if crate::attention::AttentionModule::serves(method) => {
                crate::attention::AttentionModule::check_subject(method, mutation)?;
            }
            // Pairing and owner confirmation act on this host rather than on a session, so the
            // target names this environment and no session inside it.
            _ if net::methods::serves(method) => {
                if mutation.target.session_id.is_present() {
                    return Err(ControllerError::InvalidArgument(format!(
                        "{} acts on this host and names no session",
                        entry.name
                    )));
                }
            }
            _ => {
                return Err(ControllerError::InvalidArgument(format!(
                    "{} is not a mutation this daemon serves",
                    entry.name
                )));
            }
        }
        // A local caller's authority is the operating-system caller the listener authenticated.
        if mutation.grant_id.as_ref().is_some() {
            return Err(ControllerError::InvalidArgument(
                "a local caller acts under its authenticated operating-system identity, not a \
                 grant"
                    .to_owned(),
            ));
        }
        // The requested lifetime is the caller's request, not its decision. A lifetime beyond the
        // protocol maximum is a malformed envelope rather than a longer deadline.
        if mutation.requested_ttl_ms.get() > kr_protocol::limits::MAX_MUTATION_TTL.get() {
            return Err(ControllerError::InvalidArgument(format!(
                "a mutation lifetime is at most {} milliseconds",
                kr_protocol::limits::MAX_MUTATION_TTL.get()
            )));
        }
        // Preconditions belong to the subject, and the subject of a session mutation is the
        // worker. They are forwarded there unchanged; what this daemon checks is that the field is
        // a map at all, so a malformed envelope is refused before a reservation is written.
        if !matches!(
            mutation.expected.as_value(),
            kr_cbor::CanonicalValue::Map(_)
        ) {
            return Err(ControllerError::InvalidArgument(
                "the subject preconditions are a map of the facts the caller depends on".to_owned(),
            ));
        }
        // The accepted deadline is the earliest of what the window has left, receipt time plus the
        // requested lifetime, and any applicable authority deadline. The caller never supplies an
        // authoritative deadline, and nothing downstream lengthens this one. The one local
        // authority that ends is the owner of a host that is exclusively organisation-managed, for
        // a method the host holds to its membership lease: the lease's end bounds the work.
        let authority = self.local_hold(method)?.end;
        self.windows
            .accept_at(
                &mutation.action_window_id,
                connection_id,
                self.boot_epoch,
                received_at,
                mutation.requested_ttl_ms,
                authority,
            )
            // A window that no longer admits anything on the connection that issued it is refused
            // as one that another connection issued is, so a repeat on the same connection can
            // meet this too.
            .map_err(|refusal| ControllerError::WindowExpired {
                detail: window_refusal_detail(refusal).to_owned(),
            })
    }
}

/// Why a dispatch lease was not taken ([`Controller::dispatch_lease`]).
#[derive(Debug)]
pub(crate) enum LeaseDenied {
    /// The worker has not acknowledged the authority revision in force. Asking it to is what
    /// changes this, and the first remote dispatch to a worker is the usual case.
    NotAcknowledged(ControllerError),
    /// Nothing an announcement to the worker could change.
    Stopped(ControllerError),
}

impl From<LeaseDenied> for ControllerError {
    fn from(denied: LeaseDenied) -> Self {
        match denied {
            LeaseDenied::NotAcknowledged(error) | LeaseDenied::Stopped(error) => error,
        }
    }
}

/// The hold on commits ([`Controller::commit_hold`]), for reading by a commit that stands on a
/// registration ([`CommitHold`]) or for writing by a withdrawal or a replacement of registrations
/// ([`WithdrawHold`]).
///
/// A connection that ends while the registrations are held is noted, and its registration goes
/// when the hold is let go of ([`Controller::deregister`]), or when a commit that began first
/// ends, whichever withdraws it. Whoever holds the registrations, and however the hold is let go
/// of, the connections that ended are withdrawn once it is: a holder that had already taken the
/// notes before the connection ended cannot leave the registration standing.
pub(super) struct Held<'a, Guard> {
    guard: Option<Guard>,
    controller: &'a Controller,
}

/// The hold on commits taken for reading by a commit that stands on a registration.
type CommitHold<'a> = Held<'a, std::sync::RwLockReadGuard<'a, ()>>;

/// The hold on commits taken for writing by a withdrawal or a replacement of registrations.
pub(super) type WithdrawHold<'a> = Held<'a, std::sync::RwLockWriteGuard<'a, ()>>;

impl<Guard> Drop for Held<'_, Guard> {
    fn drop(&mut self) {
        drop(self.guard.take());
        self.controller.settle_ended();
    }
}

/// The connection table held to withdraw a registration from it or to move registrations to
/// another revision, with the hold on commits that stand on a registration taken first.
///
/// The registrations of the connections that ended while the hold was taken
/// ([`Controller::deregister`]) go when this is let go of, before the table is, and those that
/// ended after that go when the hold is let go of ([`Held`]).
pub(super) struct Withdrawing<'a> {
    // The fields are let go of in the order they are declared: the table, then the hold. The
    // hold's letting go takes the table again, so a table still held by this thread then would
    // wait for itself.
    table: std::sync::RwLockWriteGuard<'a, BTreeMap<ConnectionId, AdmittedConnection>>,
    hold: WithdrawHold<'a>,
}

impl Drop for Withdrawing<'_> {
    fn drop(&mut self) {
        self.hold.controller.remove_ended(&mut self.table);
        #[cfg(test)]
        self.hold.controller.after_the_ended_are_taken.wait();
    }
}

impl std::ops::Deref for Withdrawing<'_> {
    type Target = BTreeMap<ConnectionId, AdmittedConnection>;

    fn deref(&self) -> &Self::Target {
        &self.table
    }
}

impl std::ops::DerefMut for Withdrawing<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.table
    }
}

/// One connection this daemon has admitted, and the authority it was admitted under.
///
/// The transport's contract names this as the host's to keep: the final validation of the caller's
/// record and the registration of the connection are one step, and the registration stays
/// revocable for the life of the session. A read or a subscription on a connection that was
/// authorised a moment before authority was withdrawn is fenced here; section 9's dispatch barrier
/// covers a worker's dispatch and does not cover this.
///
/// A registration that goes, whichever way it goes, takes the write latch of the connection it
/// admitted with it ([`Controller::latch_registration`]): the latch is set by the registration
/// being dropped, in the critical section that removed it, so no frame begins on a connection
/// whose authority has gone, and no path that removes a registration can forget to say so.
#[derive(Debug)]
pub(super) struct AdmittedConnection {
    /// The principal the daemon assigned to the operating-system caller.
    pub(super) actor_id: ActorId,
    /// The authority revision in force when the connection was registered.
    pub(super) admitted_revision: kr_protocol::ids::AuthorityRevision,
    /// The latch of this registration, when it has one: a local registration has its own from the
    /// start, and a network registration is given the latch of its write boundary when the first
    /// boundary is built.
    latch: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The shares a network connection has decided a request under, noted before the share's
    /// record is read for it. A revocation that reaches a grant withdraws the connections that
    /// decided a request under it, whether they answered from the daemon itself or through a link
    /// to a worker, and no others ([`super::barrier::Reach::Grants`]).
    ///
    /// Noted under the connection table's read lock, so that a request does not wait for a
    /// registration to change; a revocation reads it under the table's write lock, which no
    /// noting is under.
    acting: std::sync::Mutex<std::collections::BTreeSet<kr_protocol::ids::GrantId>>,
    /// The door the connection came through.
    door: Door,
    /// The pairing grant a connection through the network was admitted under, which says whether
    /// the authority feed's removal refuses it ([`Controller::feed_refusal`]).
    grant: Option<kr_protocol::grant::Grant>,
    /// The shares the connection has decided a request under, as the grant store holds them.
    ///
    /// Noted under the connection table's read lock, like `acting`: a share is added
    /// only, by the request that decides under it, before that request does any work, and what
    /// reads it takes a copy under this lock.
    shares: std::sync::Mutex<
        std::collections::BTreeMap<kr_protocol::ids::GrantId, kr_protocol::grant::Grant>,
    >,
}

/// The refusal of a request on a connection whose registration has been withdrawn.
///
/// Only [`Controller::authorised`] makes one: it names no record and no effect, so a door that
/// declines a request with it says what the registration's check found and nothing else. There is
/// no conversion into it from an error, so a refusal that came from anywhere else cannot be
/// passed off as this one.
#[derive(Debug)]
pub(crate) struct Unauthorised {
    error: ControllerError,
}

impl Unauthorised {
    /// The refusal as the protocol states it, for the network door's callers.
    pub(crate) fn to_protocol_error(&self) -> ProtocolError {
        self.error.to_protocol_error()
    }
}

impl std::fmt::Display for Unauthorised {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.error, f)
    }
}

impl From<Unauthorised> for ControllerError {
    fn from(refusal: Unauthorised) -> Self {
        refusal.error
    }
}

/// The refusal of a mutation's envelope: the method, the version, the target, the subject its
/// parameters name, or the window it carries.
///
/// Only [`Controller::check_envelope`] makes one. The checks read nothing a store holds, so the
/// refusal names no record; an error a service kept in a record cannot be given as one.
#[derive(Debug)]
pub(crate) struct EnvelopeRefused {
    error: ControllerError,
}

impl EnvelopeRefused {
    /// Whether the window the mutation carries admits nothing: a copy, or a repeat that claimed an
    /// effect, is still owed what the host holds for it.
    pub(crate) const fn is_window_expired(&self) -> bool {
        matches!(self.error, ControllerError::WindowExpired { .. })
    }
}

impl From<EnvelopeRefused> for ControllerError {
    fn from(refusal: EnvelopeRefused) -> Self {
        refusal.error
    }
}

/// The grants the authority feed's refusal is asked of for one network connection, copied when a
/// writer takes them ([`Controller::feed_grants_on`]) and asked of with no lock afterwards
/// ([`Controller::feed_refusal_in`]).
#[derive(Clone, Debug)]
pub(crate) struct ConnectionGrants {
    grant: Option<kr_protocol::grant::Grant>,
    shares: Vec<kr_protocol::grant::Grant>,
}

/// The grants a remote request stands on, copied when the work starts
/// ([`Controller::feed_standing`]).
#[derive(Clone, Debug)]
pub(crate) struct FeedStanding {
    grants: BTreeMap<kr_protocol::ids::GrantId, kr_protocol::grant::Grant>,
}

/// The door a connection came through, which is where a session it creates takes its
/// environment's origin from.
///
/// The kind a local client declares says whose environment its sessions are started with. It is
/// the client's own word and decides that and nothing else: it is no authority, and a client that
/// declares another kind gets that kind's environment and no more of the host's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Door {
    /// A client on this machine, connected to the host's local endpoint, which declared itself
    /// this kind in its first frame.
    Local(kr_protocol::local::LocalClientKind),
    /// A paired device or another host, through the network ingress.
    Network,
}

impl AdmittedConnection {
    /// A registration of `actor_id`, admitted under `admitted_revision`, through the network
    /// ingress, with no write boundary tied to it yet.
    pub(super) const fn new(
        actor_id: ActorId,
        admitted_revision: kr_protocol::ids::AuthorityRevision,
    ) -> Self {
        Self {
            actor_id,
            admitted_revision,
            latch: None,
            acting: std::sync::Mutex::new(std::collections::BTreeSet::new()),
            door: Door::Network,
            grant: None,
            shares: std::sync::Mutex::new(std::collections::BTreeMap::new()),
        }
    }

    /// The same registration, admitted under `grant`.
    pub(super) fn under(mut self, grant: kr_protocol::grant::Grant) -> Self {
        self.grant = Some(grant);
        self
    }

    /// A registration of `actor_id`, admitted under `admitted_revision`, of a local client that
    /// declared itself `kind`.
    ///
    /// It holds its latch from the start, which the removal of the registration sets: a request on
    /// a local connection stands on it ([`Controller::footing_on`]).
    pub(super) fn local(
        actor_id: ActorId,
        admitted_revision: kr_protocol::ids::AuthorityRevision,
        kind: kr_protocol::local::LocalClientKind,
    ) -> Self {
        Self {
            actor_id,
            admitted_revision,
            latch: Some(Arc::new(std::sync::atomic::AtomicBool::new(false))),
            acting: std::sync::Mutex::new(std::collections::BTreeSet::new()),
            door: Door::Local(kind),
            grant: None,
            shares: std::sync::Mutex::new(std::collections::BTreeMap::new()),
        }
    }
}

impl AdmittedConnection {
    /// Notes that this connection decides a request under `grant_id`.
    fn note(&self, grant_id: kr_protocol::ids::GrantId) {
        self.acting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(grant_id);
    }

    /// The grants this connection has decided a request under.
    fn noted(&self) -> std::collections::BTreeSet<kr_protocol::ids::GrantId> {
        self.acting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether this connection has decided a request under none of `grants`.
    pub(super) fn acts_under_none_of(
        &self,
        grants: &std::collections::BTreeSet<kr_protocol::ids::GrantId>,
    ) -> bool {
        self.acting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_disjoint(grants)
    }
}

impl Drop for AdmittedConnection {
    fn drop(&mut self) {
        if let Some(latch) = &self.latch {
            latch.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Returns the accepted deadline on the machine's own continuous clock, bounded by any lease.
///
/// The daemon decides deadlines on its own anchored clock, which nothing outside this process can
/// read. This converts one of those into the shared reading a worker can compare against. The
/// machine's clock is read **first** and the daemon's own clock second, so a pause between the two
/// readings shortens the answer rather than lengthening it: what is left is measured from the later
/// moment and anchored at the earlier one. `None` means the deadline has already passed, which is
/// never forwarded as though it had time left.
pub(super) fn remaining_deadline(
    shared: &dyn kr_ipc::clock::SharedClock,
    clock: &dyn ContinuousClock,
    accepted: kr_transport::clock::ContinuousInstant,
    lease: Option<kr_transport::clock::ContinuousInstant>,
) -> Option<U64> {
    remaining_deadlines(shared, clock, accepted, lease).map(|(deadline, _)| deadline)
}

/// Returns [`remaining_deadline`] and the lease's own end on the same clock, from one pair of
/// readings.
///
/// A worker is sent both: the deadline the action may run until, and the lease it may run under.
/// Both are converted from the one pair of readings, so the deadline is never later than the
/// lease's end it is bounded by, whatever the clocks do between the readings. `None` means the
/// deadline or the lease has already passed.
pub(super) fn remaining_deadlines(
    shared: &dyn kr_ipc::clock::SharedClock,
    clock: &dyn ContinuousClock,
    accepted: kr_transport::clock::ContinuousInstant,
    lease: Option<kr_transport::clock::ContinuousInstant>,
) -> Option<(U64, Option<U64>)> {
    // The machine's clock first, the daemon's own clock second.
    let shared_now = shared.boot_elapsed_ms();
    let now = clock.now();
    let remaining = accepted.saturating_duration_since(now);
    let lease_remaining = lease.map(|lease| lease.saturating_duration_since(now));
    let deadline = kr_ipc::clock::transferred_deadline(
        shared_now,
        lease_remaining.map_or(remaining, |lease| lease.min(remaining)),
    )
    .map(U64::new)?;
    let lease = match lease_remaining {
        Some(remaining) => {
            Some(kr_ipc::clock::transferred_deadline(shared_now, remaining).map(U64::new)?)
        }
        None => None,
    };
    Some((deadline, lease))
}

const fn window_refusal_detail(refusal: kr_transport::window::WindowRefusal) -> &'static str {
    use kr_transport::window::WindowRefusal;
    match refusal {
        WindowRefusal::Unknown => {
            "this action window is not the one this connection holds, so the request cannot be \
             admitted for the first time"
        }
        WindowRefusal::WrongConnection => {
            "this action window belongs to another connection, so it admits nothing here"
        }
        WindowRefusal::StaleBoot => {
            "this action window was issued in another boot of this host, so it admits nothing"
        }
        WindowRefusal::Expired => {
            "this action window has expired; the host has already replaced it, so submit a new \
             request rather than replaying this one"
        }
    }
}
