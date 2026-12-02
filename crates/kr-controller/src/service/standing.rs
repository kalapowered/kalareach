//! Whether a grant stands now: membership leases, grant lifetimes and lapses, the clock floor.

use kr_protocol::scalars::{CanonicalSet, TimestampMs};

use crate::error::{ControllerError, Result};

use super::{Controller, net};

/// Whether a device may present a membership lease for an organisation
/// ([`Controller::present_membership_lease`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    /// It holds a live grant that answers to the organisation, and its pairing stands.
    Holds,
    /// It does not.
    Lacks,
    /// A lapse decides it, and the clock floor that lapse was found on is not on disk yet.
    Unrecorded,
}

/// Whose clock anchor holds a grant's end on the continuous clock when it is decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Anchor {
    /// This host's own record of the grant, anchored the first time anything asks.
    Host,
    /// The connection that presents the grant, which anchored it when it was admitted and checks
    /// it before every request.
    Connection,
}

impl Controller {
    /// Arms the pause a lease presentation stops at once it has read the clock, before it waits
    /// for the policy's lock. Returns the end that says the presentation has arrived, and the end
    /// that lets it go. The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_presentation_before_lock(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.before_presentation_lock.arm()
    }

    /// Decides a membership lease a device presents to this host, with the organisation's chain
    /// when it has moved, and installs the lease when it is new.
    ///
    /// A paired device presents on its pairing's standing: paired, and its grant in force on both
    /// clocks. The device has to hold a live grant on this host that requires the lease's
    /// organisation at the revision this host enrolled at, and admits this host's environment: its
    /// pairing grant, or a redeemed grant naming it as recipient that is neither revoked nor
    /// expired. On a host that is exclusively organisation-managed a live personal grant stands as
    /// well, since its owner's own access answers to a lease there and could never have one
    /// otherwise. Standing is decided under the policy's lock, which is held until the lease is
    /// published; a revocation records the device revoked before it removes the device's bindings
    /// under the same lock, so a presentation either finds the device revoked or makes a binding the
    /// revocation then removes. Everything the lease itself states is then
    /// [`crate::grants::HostPolicy::install_lease`]'s, at this host's reading of UTC while its
    /// clock is trusted and on the continuous clock every deadline here is measured on. The first
    /// lease a device presents in an organisation binds it to that lease's account and key; a lease
    /// for another member on a bound device is refused, and the attempt is logged.
    ///
    /// A chain beside the lease is followed on the same copy of the policy before the lease is
    /// judged, so a lease signed by a revision the chain brings in is judged against it. A chain
    /// that is not newer changes nothing, and a newer one that does not verify refuses the whole
    /// presentation. The copy is written down before it is published, so a lease's record, a new
    /// binding and a followed chain are on disk before anything decides from them; a binding is
    /// written in the same transaction as its retained event. A repeat that binds nothing and
    /// follows nothing writes nothing and publishes nothing. An expired lease is answered as
    /// expired only once the floor it was found expired on is written down.
    ///
    /// A renewal that narrows a lease still in force, and a chain that drops a lease, restrict
    /// access some copy may still hold, so each owes the fence of a restriction: the debt is
    /// written before the policy, and published once the policy is in force or the write was
    /// refused. A renewal's debt reaches the presenting device alone; a dropped lease may be
    /// anyone's, and its debt reaches the host. The barrier that retires the debt is the debt
    /// pass's, so the answer does not wait for it: except that `present_lease` hands the
    /// barrier of a debt that reaches the host to its caller, which may wait for it as a request
    /// that withdraws the host does (the local door's presentation does; the paired door drops it).
    ///
    /// `admission` is the admission of the mutation this serves, with the registry it was decided
    /// against. It is asked again inside the transaction that writes the policy, once the store's
    /// lock is held and before the first write, so the wait for that lock cannot outlast it. A
    /// caller with no mutation window passes none.
    ///
    /// `proven_key` is the authorisation key the presenting connection proved.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the device's grants, the clock's record or the policy cannot be
    /// read or written, what the admission refuses with, and why a newer chain does not verify;
    /// nothing is installed or bound then. A lease a rule refuses is the inner error.
    #[cfg(any(test, feature = "testing"))]
    pub fn present_membership_lease(
        &self,
        device_id: kr_protocol::ids::DeviceId,
        proven_key: &kr_protocol::scalars::AuthorisationKey,
        lease: &kr_protocol::account::MembershipLease,
        chain: Option<&kr_protocol::account::PolicyAuthority>,
        admission: Option<(
            &crate::registry::Registry,
            &crate::authority::AdmittedMutation,
        )>,
    ) -> Result<
        std::result::Result<
            crate::grants::organisation::LeaseInstalled,
            crate::grants::LeaseRefused,
        >,
    > {
        let mut own_barrier = None;
        let presented = self.present_lease(
            device_id,
            proven_key,
            lease,
            chain,
            admission,
            &mut own_barrier,
        );
        // Dropped, a barrier hands its debt to the debt pass.
        drop(own_barrier);
        presented
    }

    /// Puts `candidate` in force in place of the policy `held` holds. It is the one place a
    /// written policy becomes the policy in force, for a change of the policy and for the
    /// presentation of a lease alike, and runs under the policy's lock, once the policy is
    /// written down.
    ///
    /// In this order: the policy's leases in their cells, which a reader that loads a cell must
    /// find saying what the policy it could read says; `between`, with the policy about to be put
    /// in force, for whatever else is published before it; the local owner's standing, one value
    /// that holds the ends of the leases; and last the policy itself. A change whose write was
    /// refused never gets here, so it publishes nothing.
    pub(super) fn put_in_force(
        &self,
        held: &mut std::sync::MutexGuard<'_, crate::grants::HostPolicy>,
        candidate: crate::grants::HostPolicy,
        between: impl FnOnce(&crate::grants::HostPolicy),
    ) {
        candidate.publish_leases(held);
        between(&candidate);
        self.local_owner_standing.store(std::sync::Arc::new(
            candidate.local_owner_standing(self.local_owner_device()),
        ));
        **held = candidate;
    }

    /// [`Self::present_membership_lease`], handing back in `own_barrier` the barrier of the debt
    /// that the presentation owes the whole host, when it owes one, instead of leaving it to the debt
    /// pass: the caller raises it, or drops it to leave the debt to the pass.
    pub(super) fn present_lease(
        &self,
        device_id: kr_protocol::ids::DeviceId,
        proven_key: &kr_protocol::scalars::AuthorisationKey,
        lease: &kr_protocol::account::MembershipLease,
        chain: Option<&kr_protocol::account::PolicyAuthority>,
        admission: Option<(
            &crate::registry::Registry,
            &crate::authority::AdmittedMutation,
        )>,
        own_barrier: &mut Option<super::barrier::OwnBarrier>,
    ) -> Result<
        std::result::Result<
            crate::grants::organisation::LeaseInstalled,
            crate::grants::LeaseRefused,
        >,
    > {
        use crate::grants::LeaseRefused;
        use crate::grants::organisation::{ChainOutcome, LeaseChange, LeasePresentation};

        let organisation_id = lease.payload.organisation_id;
        if chain.is_some_and(|authority| authority.organisation_id != organisation_id) {
            return Err(ControllerError::InvalidArgument(
                "the chain presented beside a lease is another organisation's than the lease's"
                    .to_owned(),
            ));
        }
        let reading = self.lifetimes.clock_trust().sample(&self.devices)?;
        #[cfg(feature = "testing")]
        self.before_presentation_lock.wait();
        let mut held = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The lease is judged at a reading no older than the lock it is decided under: a fresh
        // one, raised into the floor its judgement reads, so a lease that ran out while this
        // waited is found run out.
        self.settled_utc_now();
        if held.enrolment(organisation_id).is_none() {
            return Ok(Err(LeaseRefused::NotEnrolled));
        }
        // The host's own local owner answers to a lease only on a host that is exclusively
        // organisation-managed, and is told so rather than that it lacks a grant.
        if device_id == self.local_owner_device() && !held.is_exclusively_managed() {
            return Ok(Err(LeaseRefused::HostNotExclusive));
        }
        match self.organisation_standing(&held, device_id, organisation_id)? {
            Standing::Holds => {}
            Standing::Lacks => return Ok(Err(LeaseRefused::NoOrganisationGrant)),
            Standing::Unrecorded => return Ok(Err(LeaseRefused::FloorUnrecorded)),
        }
        let mut candidate = held.clone();
        let mut advanced = false;
        let mut dropped_a_lease = false;
        if let Some(authority) = chain {
            match candidate
                .accept_chain(authority, reading.as_ref())
                .map_err(super::organisation::chain_refusal)?
            {
                ChainOutcome::Advanced { dropped, .. } => {
                    advanced = true;
                    dropped_a_lease = !dropped.is_empty();
                }
                ChainOutcome::Unchanged | ChainOutcome::Stale { .. } => {}
            }
        }
        let installed = match candidate.install_lease(LeasePresentation {
            lease,
            device_id,
            proven_key,
            reading,
            now: self.clock.now(),
            generation: self.generation,
        }) {
            Ok(installed) => installed,
            Err(LeaseRefused::Expired) => {
                // The clock decided it, so it is answered only once the floor it stood on is on
                // disk: a clock wound back before the next start would otherwise decide the other
                // way.
                let floor = held.utc_floor_ms();
                self.sharing.grants().record_floor(&held);
                return Ok(Err(if self.utc_floor.written() < floor {
                    LeaseRefused::FloorUnrecorded
                } else {
                    LeaseRefused::Expired
                }));
            }
            Err(refused) => {
                if refused == LeaseRefused::AccountMismatch {
                    eprintln!(
                        "kr-controller: device {device_id} presented a lease for another member of \
                         an organisation than the one it is bound to"
                    );
                }
                return Ok(Err(refused));
            }
        };
        if !installed.bound && installed.change == LeaseChange::Repeat && !advanced {
            return Ok(Ok(installed));
        }
        let narrowed = matches!(installed.change, LeaseChange::Installed { narrowed: true });
        // The host's own local owner is no device: a lease for it that ends earlier shortens what
        // every session worker may serve its local callers, which only the host-wide barrier
        // carries to them (it announces the bound before the revision). A narrower set of rights
        // means nothing to the local owner and owes nothing here.
        let host_owner_tightened = device_id == self.local_owner_device()
            && matches!(installed.change, LeaseChange::Installed { .. })
            && {
                // What the policy gave the local owner before this lease, against this lease's two
                // ends: the new lease is not in its cell until the policy is put in force.
                let before =
                    held.local_owner_bound(device_id, self.clock.now(), self.settled_utc_now());
                matches!(before, crate::grants::policy::LocalOwnerBound::Until { continuous, utc_ms }
                    if installed.continuous_deadline < continuous || installed.expires_at_ms < utc_ms)
            };
        let restriction = if dropped_a_lease {
            Some((
                super::barrier::Reach::Host,
                "a policy-signing chain that dropped membership leases".to_owned(),
            ))
        } else if host_owner_tightened {
            Some((
                super::barrier::Reach::Host,
                "a membership lease for the host's own local owner that ends sooner than the one \
                 before it"
                    .to_owned(),
            ))
        } else if narrowed && device_id != self.local_owner_device() {
            Some((
                super::barrier::Reach::Device(device_id),
                format!("a membership lease that narrows device {device_id}'s access"),
            ))
        } else {
            None
        };
        // The debt is on disk before the restriction it covers is.
        let owed = restriction
            .map(|(reach, covers)| {
                self.owe_debt(&covers, reach.clone())
                    .map(|debt| (debt, reach))
            })
            .transpose()?;
        let snapshot = candidate.snapshot();
        let binding = installed
            .bound
            .then(|| {
                candidate
                    .enrolment(organisation_id)
                    .and_then(|enrolment| enrolment.binding(device_id))
            })
            .flatten()
            .map(|binding| crate::grants::store::BindingEvent {
                organisation_id,
                device_id,
                account_id: binding.account_id.clone(),
                device_key: binding.device_key,
                lease_digest: binding.lease_digest,
                bound_at_ms: binding.bound_at_ms,
            });
        let written = self
            .sharing
            .grants()
            .store_presentation(&snapshot, binding.as_ref(), || {
                self.still_admitted(
                    admission.map(|(registry, _)| registry),
                    admission.map(|(_, carried)| carried),
                )
            });
        if written.is_ok() {
            self.utc_floor.wrote(snapshot.utc_floor_ms.get());
            // The lease's snapshot in its cell and the local owner's standing, under the policy's
            // lock, as the policy holding the lease is put in force.
            self.put_in_force(&mut held, candidate, |_| {});
            // Published with the policy, under its lock, as every change of the policy is.
            self.advance_authority_epoch();
        }
        // Published whether or not the policy was written: a barrier for a restriction that did not
        // land fences once more than it needed, and a debt left pending would never be retired.
        // The barrier is the debt pass's, which dropping this hands the debt to, unless the debt
        // reaches the whole host: that barrier is the caller's to raise.
        if let Some(owed) = owed {
            let reaches_the_host = matches!(owed.1, super::barrier::Reach::Host);
            let barrier = self.publish_debts(&[owed]);
            if reaches_the_host {
                *own_barrier = Some(barrier);
            } else {
                drop(barrier);
            }
        }
        written?;
        Ok(Ok(installed))
    }

    /// Whether `device_id` may present a lease for `organisation_id`, decided while the caller holds
    /// the policy's lock, which `held` is.
    ///
    /// A paired device needs its pairing to stand: paired, and its grant in force on both clocks
    /// (UTC through this host's floor, the continuous clock through the grant's anchor in this
    /// boot). Then it needs a live grant that answers to the organisation at the revision this host
    /// enrolled at and admits this host's environment: its pairing grant, or a redeemed grant
    /// naming it as recipient that is not revoked and is in force on both clocks by its own
    /// anchor, and has no end on record. On a host that is exclusively organisation-managed a live
    /// personal grant stands too, because it answers to a lease there. An end found here is
    /// written down before it is answered, and answered as unrecorded until it is.
    fn organisation_standing(
        &self,
        held: &crate::grants::HostPolicy,
        device_id: kr_protocol::ids::DeviceId,
        organisation_id: kr_protocol::ids::OrganisationId,
    ) -> Result<Standing> {
        use net::lifetimes::GrantStanding;

        let Some(enrolment) = held.enrolment(organisation_id) else {
            return Ok(Standing::Lacks);
        };
        // The host's own local owner is no paired device and holds no grant: its standing is that
        // the host is exclusively organisation-managed and enrolled in the lease's organisation,
        // which is the only case a lease for it binds anything. A paired device never has this
        // identifier, which is the host's own and is never issued to a device.
        if device_id == self.local_owner_device() {
            return Ok(if held.is_exclusively_managed() {
                Standing::Holds
            } else {
                Standing::Lacks
            });
        }
        let revision = enrolment.enrolment_revision();
        let environment_id = self.paths.environment_id();
        let exclusive = held.is_exclusively_managed();
        let answers = |grant: &kr_protocol::grant::Grant| {
            grant.environment_selector.admits(environment_id)
                && match grant.organisation.as_ref() {
                    Some(requirement) => {
                        requirement.organisation_id == organisation_id
                            && requirement.policy_revision == revision
                    }
                    None => exclusive,
                }
        };
        if let Some(record) = self.devices.record_for_device(device_id)? {
            if !record.is_paired() {
                return Ok(Standing::Lacks);
            }
            match self.lifetimes.paired_standing(&record)? {
                GrantStanding::InForce => {}
                GrantStanding::OutOfForce => return Ok(Standing::Lacks),
                GrantStanding::Unrecorded => return Ok(Standing::Unrecorded),
            }
            if answers(&record.grant) {
                return Ok(Standing::Holds);
            }
        }
        let grants = self.sharing.grants();
        let mut unrecorded = false;
        for stored in grants.records_for_device(device_id)? {
            if stored.revoked_at_ms.is_some() || !stored.is_active() || !answers(&stored.grant) {
                continue;
            }
            match self.lifetimes.stored_standing(grants, &stored)? {
                GrantStanding::InForce => return Ok(Standing::Holds),
                GrantStanding::OutOfForce => {}
                GrantStanding::Unrecorded => unrecorded = true,
            }
        }
        Ok(if unrecorded {
            Standing::Unrecorded
        } else {
            Standing::Lacks
        })
    }

    /// A grant's own bound in this boot, anchoring it the first time anything asks: a grant in the
    /// grant store through that store, a paired device's pairing grant through its record. A grant
    /// neither holds is not this host's, and nothing is in force under it.
    fn grant_anchor(
        &self,
        record: &crate::grants::GrantRecord,
    ) -> Result<net::lifetimes::Anchored> {
        // A grant that does not expire has no deadline on either clock.
        if record.grant.expiry == kr_protocol::grant::GrantExpiry::Never {
            return Ok(net::lifetimes::Anchored::Unlimited);
        }
        let grants = self.sharing.grants();
        if let Some(stored) = grants.record(record.grant.grant_id)? {
            return self.lifetimes.stored(grants, &stored);
        }
        match self
            .devices
            .devices()?
            .into_iter()
            .find(|device| device.grant.grant_id == record.grant.grant_id)
        {
            Some(device) => self.lifetimes.paired(&device),
            None => Ok(net::lifetimes::Anchored::Over),
        }
    }

    /// Writes down that a grant ran out on the continuous clock: a stored grant's tombstone in the
    /// grant store, a paired device's in its record, each owed until the write lands. Returns
    /// whether the end is on disk.
    fn note_grant_lapse(&self, record: &crate::grants::GrantRecord) -> bool {
        let grants = self.sharing.grants();
        if matches!(grants.record(record.grant.grant_id), Ok(Some(_))) {
            self.lifetimes.owe_stored_expiry(record.grant.grant_id);
            self.lifetimes.settle_stored(grants);
            !self.lifetimes.stored_expiry_owed(record.grant.grant_id)
        } else {
            let device_id = record.grant.recipient_device_id;
            self.lifetimes
                .pending_expiry()
                .owe(device_id, TimestampMs::new(self.wall_now_ms()));
            self.lifetimes.settle();
            !self.lifetimes.pending_expiry().is_owed(device_id)
        }
    }

    /// The reading this daemon's own requests start from, written down before it is used.
    ///
    /// The later of this machine's clock and the highest reading this host has already decided
    /// from, and the floor rises with it. A clock wound back past a deadline therefore does not
    /// revive a grant this host has already refused. The floor is written down here, before the
    /// caller decides anything from it, so a grant found expired at this reading is found expired
    /// by every later start too.
    ///
    /// A write that fails leaves the floor raised in memory, because a floor only moves forward
    /// and keeping it is the stricter answer, and leaves it owed its record. The reading still
    /// dates what the caller writes: a revocation takes authority away whatever the clock says.
    /// What it no longer does is decide a time bound. Every decision that reads the clock goes
    /// through [`crate::grants::policy::UtcFloor::bound`], which refuses while the floor is owed
    /// its record, so a store that cannot take the floor stops expiry decisions rather than
    /// letting them stand on a floor the next start will not find.
    pub(crate) fn settled_now_ms(&self) -> u64 {
        let now_ms = self.wall_now_ms();
        let mut policy = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        policy.observe_utc(now_ms);
        let settled = policy.settled_now(now_ms);
        self.sharing.grants().record_floor(&policy);
        settled
    }

    /// Writes the clock floor down when a decision taken on it is still owed that record.
    ///
    /// Nothing is written when nothing is owed, so the ordinary decision costs no write. A write
    /// that fails leaves the debt for the next caller: every decision on the floor tries again,
    /// and so does the network's record task, so storage that recovers settles it.
    pub(crate) fn write_owed_floor(
        &self,
        policy: &std::sync::MutexGuard<'_, crate::grants::HostPolicy>,
    ) {
        if !self.utc_floor.is_owed() {
            return;
        }
        // The floor as it stands is never below what is owed: the debt was taken from it, and it
        // only rises.
        let snapshot = policy.snapshot();
        match self.sharing.grants().store_policy(&snapshot) {
            Ok(()) => self.utc_floor.wrote(snapshot.utc_floor_ms.get()),
            Err(error) => eprintln!(
                "kr-controller: could not record the clock floor this host decided from: {error}"
            ),
        }
    }

    /// This host's reading of UTC for a caller that cannot wait: the later of the wall clock and
    /// the policy's floor.
    ///
    /// The reading raises the floor, so whatever the caller decides from it holds for every later
    /// decision. It never waits, so it may be called from inside a poll.
    pub(crate) fn settled_utc_now(&self) -> u64 {
        self.utc_floor.observe(self.wall_now_ms())
    }

    /// The wall clock this daemon reads UTC on, in milliseconds. A decision raises the floor with
    /// the reading before it stands on it ([`Self::settled_utc_now`]).
    pub(crate) fn wall_now_ms(&self) -> u64 {
        self.wall.now_ms()
    }

    /// Records a lapse found at `at_ms`: this host's reading of UTC is at least that from here
    /// on, and a floor that says so is owed its record.
    ///
    /// It never waits, so a poll may call it. The record is written by the next caller that can
    /// write: the relay once its batch is refused, the next decision, or the network's record
    /// task. What is owed is the moment itself, so a lapse found again once it is written down
    /// owes nothing more.
    pub(crate) fn keep_lapse(&self, at_ms: u64) {
        self.utc_floor.observe(at_ms);
        self.utc_floor.owe(at_ms);
    }

    /// The epoch a paired device's authority is decided at now.
    pub(crate) fn authority_epoch(&self) -> u64 {
        self.authority_epoch
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Moves the epoch, after a change to something a paired device's authority is decided from.
    pub(crate) fn advance_authority_epoch(&self) {
        self.authority_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // What the host's local owner may do is computed from the same policy, so the workers are
        // told again whenever it may have moved.
        self.local_access.wake();
    }

    /// Writes down a clock floor still owed its record, and the time the offline bound has spent
    /// when that is owed, for a caller holding no decision of its own.
    pub(crate) fn settle_floor(&self) {
        let policy = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.write_owed_floor(&policy);
        if self.lifetimes.offline_time_owed() {
            self.lifetimes.write_offline_time(&policy);
        }
    }

    /// Records a reading of the host's order counter in this boot's row, in a transaction of the
    /// grant store, for the pass that runs while the host is on the network.
    ///
    /// The row's high is what a later boot, or a restored copy, is compared with, so the more often
    /// it is raised the shorter the stretch of this boot that it does not cover. A failed write
    /// records nothing; the pass writes a line and tries again at its next turn.
    pub(crate) fn observe_boot(&self) {
        let boot = crate::boots::BootClock::new(
            std::sync::Arc::clone(&self.shared_clock),
            self.boot_epoch,
        );
        if let Err(error) = self.sharing.grants().observe_boot(&boot) {
            eprintln!("kr-controller: could not record the host's boot reading: {error}");
        }
    }

    /// Gives every grant that has no start point the start of this daemon, and re-points the grants
    /// whose point is in a boot the host can no longer tell apart, once the daemon has started in a
    /// boot it can tell apart. A grant that names sessions is given the start only when the host
    /// holds the worker of every one of them at that moment.
    ///
    /// It runs at every start, whether or not the host joins the network, before the first device
    /// request is served. The settled reading of UTC is taken here, outside the grant store's
    /// transaction, because taking it takes the policy lock and may write through that store. A
    /// pass that fails writes one line and the start goes on: the grants that had no point still
    /// have none, and they are served no attention text until the host next starts.
    pub(crate) async fn give_starts_at_start(&self) {
        let settled = self.settled_now_ms();
        let boot = crate::boots::BootClock::new(
            std::sync::Arc::clone(&self.shared_clock),
            self.boot_epoch,
        );
        // Taken after the directory is rebuilt and recovery has adopted what it can, and before
        // the store's transaction: the store is handed the set and never asks for the directory.
        let reached = self.directory.lock().await.reached();
        if let Err(error) = self
            .sharing
            .grants()
            .start_points_at_start(&boot, settled, &reached)
        {
            eprintln!(
                "kr-controller: could not give the devices a new start point at this start: \
                 {error}. A device with no start point is served no attention text until the \
                 host next starts."
            );
        }
    }

    /// Decides whether the grant a workflow names stands for one of its dispatches, the way a
    /// paired device's request is decided.
    ///
    /// The grant is narrowed to the rights this host's configuration lets a grant carry before
    /// anything else is decided, then intersected with this host's policy
    /// ([`crate::grants::standing_at_dispatch`]). A holder that reaches this host over the network
    /// under a personal grant is held to the bounded offline validity on the continuous clock the
    /// bound was anchored on as well as in UTC, so a wall clock wound back after the bound ran out
    /// does not bring it back, and a lapse found there is written down as a device's is.
    ///
    /// `now_ms` is the wall clock as the caller read it at `read_at` on the continuous clock. A
    /// workflow runs unattended, so nothing that reads the clock is decided while the clock floor
    /// is still owed its record: that write is made first, and while it cannot be, the answer is
    /// that authority is unavailable. A personal grant that never expires, under no time bound of
    /// this host's policy, reads no clock and is decided as before
    /// ([`crate::grants::HostPolicy::stands_on_the_clock`]). Every wait is therefore over before the decision, and the
    /// decision is taken at the caller's reading advanced by the time those waits took, so a
    /// deadline that passed while this waited for the policy or for storage is decided as passed.
    /// Nothing waits between a permission and the caller's use of it. A refusal the clock decided
    /// owes its own floor, and is answered only once that is written.
    ///
    /// # Errors
    ///
    /// Returns [`kr_automation::AutomationError::PermissionDenied`] naming the rule that refused,
    /// and [`kr_automation::AutomationError::AuthorityUnavailable`] while a floor a refusal stood on
    /// cannot be written down.
    pub(crate) fn decide_for_workflow(
        &self,
        record: &crate::grants::GrantRecord,
        ingress: kr_protocol::actor::ActorIngress,
        now_ms: u64,
        read_at: kr_transport::clock::ContinuousInstant,
    ) -> kr_automation::Result<CanonicalSet<kr_protocol::rights::ActionRight>> {
        self.decide_standing(record, ingress, now_ms, read_at, Anchor::Host)
            .map(|intersection| intersection.rights)
    }

    /// Decides a workflow's grant like [`Self::decide_for_workflow`], and answers how long it
    /// stands from the moment of the answer, on the continuous clock.
    ///
    /// The end is the earliest of three: the grant's own expiry as this boot anchored it, the
    /// organisation lease the decision was taken under, and the bounded offline validity it was
    /// taken under. It is for a caller that starts something at a later moment than it asks, and
    /// holds that moment to the authority's end as well as to its own wait. `None` says the
    /// decision stood on no end.
    ///
    /// # Errors
    ///
    /// As [`Self::decide_for_workflow`].
    pub(crate) fn decide_for_workflow_until(
        &self,
        record: &crate::grants::GrantRecord,
        ingress: kr_protocol::actor::ActorIngress,
        now_ms: u64,
        read_at: kr_transport::clock::ContinuousInstant,
    ) -> kr_automation::Result<(
        CanonicalSet<kr_protocol::rights::ActionRight>,
        Option<std::time::Duration>,
    )> {
        let intersection = self.decide_standing(record, ingress, now_ms, read_at, Anchor::Host)?;
        let own = match self.grant_anchor(record) {
            Ok(net::lifetimes::Anchored::Until(end)) => Some(end),
            Ok(net::lifetimes::Anchored::Unlimited) => None,
            // Run out between the decision and this look: it ends now.
            Ok(net::lifetimes::Anchored::Over) => Some(self.clock.now()),
            Err(error) => {
                return Err(kr_automation::AutomationError::AuthorityUnavailable(
                    error.to_string(),
                ));
            }
        };
        let end = [
            own,
            intersection
                .lease
                .as_ref()
                .and_then(crate::grants::policy::HeldBound::continuous_deadline),
            intersection
                .offline
                .as_ref()
                .and_then(crate::grants::policy::HeldBound::continuous_deadline),
        ]
        .into_iter()
        .flatten()
        .min();
        let now = self.clock.now();
        Ok((
            intersection.rights,
            end.map(|end| end.saturating_duration_since(now)),
        ))
    }

    /// Decides whether a paired device's pairing grant stands under this host's policy, for a
    /// request decided under a share the device holds, and returns what it was decided under.
    ///
    /// The same decision as [`Self::decide_for_workflow`], except that the grant's own end on the
    /// continuous clock is the connection's: it anchored the deadline when it was admitted and
    /// checks it before every request, so this neither reads the grant store nor the device
    /// directory again while the policy is locked. What comes back carries the membership lease
    /// and the bounded offline validity the grant stands under, which bound the request as they
    /// bound one decided under the pairing grant itself.
    ///
    /// # Errors
    ///
    /// As [`Self::decide_for_workflow`].
    pub(crate) fn decide_pairing_standing(
        &self,
        record: &crate::grants::GrantRecord,
        now_ms: u64,
        read_at: kr_transport::clock::ContinuousInstant,
    ) -> kr_automation::Result<crate::grants::policy::PolicyIntersection> {
        self.decide_standing(
            record,
            kr_protocol::actor::ActorIngress::PairedDevice,
            now_ms,
            read_at,
            Anchor::Connection,
        )
    }

    /// The decision behind [`Self::decide_for_workflow`] and [`Self::decide_pairing_standing`].
    fn decide_standing(
        &self,
        record: &crate::grants::GrantRecord,
        ingress: kr_protocol::actor::ActorIngress,
        now_ms: u64,
        read_at: kr_transport::clock::ContinuousInstant,
        anchor: Anchor,
    ) -> kr_automation::Result<crate::grants::policy::PolicyIntersection> {
        let grant_id = record.grant.grant_id;
        let unwritten = || {
            kr_automation::AutomationError::AuthorityUnavailable(
                crate::grants::FLOOR_UNRECORDED.to_owned(),
            )
        };
        let ceiling = self
            .rights_ceiling
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        // The ceiling narrows the grant itself, as it does before a device's request is decided: a
        // right this host's configuration removed is not one the workflow may use, whatever the
        // grant was issued with.
        let narrowed = ceiling.map(|ceiling| crate::grants::GrantRecord {
            grant: crate::config::ceilings::narrowed_by(&record.grant, &ceiling),
            ..record.clone()
        });
        let record = narrowed.as_ref().unwrap_or(record);
        let mut policy = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.write_owed_floor(&policy);
        if self.utc_floor.is_owed() && policy.stands_on_the_clock(&record.grant, ingress) {
            return Err(unwritten());
        }
        // The grant's own bound in this boot, anchored the first time anything asks, on the floor
        // just written. It is read against the continuous clock after every wait.
        let anchored = match anchor {
            Anchor::Host => Some(self.grant_anchor(record).map_err(|error| match error {
                ControllerError::ClockUntrusted { detail } => {
                    kr_automation::AutomationError::PermissionDenied(format!(
                        "grant {grant_id}: {detail}"
                    ))
                }
                other => kr_automation::AutomationError::AuthorityUnavailable(other.to_string()),
            })?),
            Anchor::Connection => None,
        };
        // The decision stands on a reading no older than the lock it is taken under: the caller's,
        // carried forward by the time it waited on the continuous clock, and never earlier than
        // the wall clock read now.
        let waited = self.clock.now().saturating_duration_since(read_at);
        let now_ms = now_ms
            .saturating_add(u64::try_from(waited.as_millis()).unwrap_or(u64::MAX))
            .max(self.wall_now_ms());
        let decided = crate::grants::standing_at_dispatch(
            record,
            &mut policy,
            self.paths.environment_id(),
            ingress,
            now_ms,
            self.clock.now(),
        );
        // Its anchor on the continuous clock, read now: a grant that ran out there is refused
        // whatever the wall clock says, once its end is written down. Until then authority is
        // unavailable, because a daemon started in a new boot, where this anchor means nothing,
        // could find the grant in force by UTC.
        let decided = match decided {
            Ok(_) if anchored.is_some_and(|anchored| !anchored.holds_at(self.clock.now())) => {
                if !self.note_grant_lapse(record) {
                    return Err(unwritten());
                }
                Err(crate::grants::Refusal::Expired {
                    expired_at_ms: match record.grant.expiry {
                        kr_protocol::grant::GrantExpiry::At { expires_at_ms } => {
                            expires_at_ms.get()
                        }
                        kr_protocol::grant::GrantExpiry::Never => now_ms,
                    },
                })
            }
            decided => decided,
        };
        // The offline bound the decision loaded, held to its continuous end as well, as a paired
        // device's request is: run out on the clock that cannot be wound back, it is refused, and
        // the time it spent is written down.
        let decided = match decided {
            Ok(intersection)
                if self.lifetimes.offline_bound_ended(
                    intersection.offline.as_ref(),
                    self.clock.now(),
                    &policy,
                ) =>
            {
                Err(crate::grants::Refusal::OfflineValidityLapsed {
                    last_synchronised_at_ms: policy
                        .offline_validity()
                        .and_then(|offline| offline.last_synchronised_at_ms.as_ref())
                        .map(|at| at.get()),
                })
            }
            decided => decided,
        };
        decided.map_err(|refusal| {
            if refusal.is_clock_decided() {
                // A refusal the clock decided is one a clock wound back before the next start
                // would otherwise revive, so it is answered only once its floor is on disk.
                let floor = policy.utc_floor_ms();
                self.sharing.grants().record_floor(&policy);
                if self.utc_floor.written() < floor {
                    return unwritten();
                }
            }
            kr_automation::AutomationError::PermissionDenied(format!(
                "grant {grant_id}: {}",
                refusal.detail()
            ))
        })
    }

    /// Runs `effect` while this daemon's registry is held and no fence is owed, for work that
    /// stands on a grant rather than on a connection's admission.
    ///
    /// A workflow node's effect is admitted by the grant its definition names, and the change-set
    /// service asks for that admission around each transaction that commits the effect. A
    /// revocation completes by advancing the authority revision, which takes the registry, so one
    /// that begins while `effect` runs finishes after it; `effect` reads the grant as it stands, so
    /// one that finished before is refused there. Nothing inside `effect` may wait on this daemon.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::PermissionDenied`] while a fence is owed, in which case `effect`
    /// did not run.
    pub(crate) async fn hold_registry<T>(&self, effect: impl FnOnce() -> T) -> Result<T> {
        let _registry = self.registry.lock().await;
        self.check_fence()?;
        Ok(effect())
    }

    /// Holds this daemon's registry until the returned guard is dropped, for a suite that checks
    /// what a wait for the registry does when the stream it serves ends.
    #[cfg(feature = "testing")]
    pub async fn hold_the_registry(
        &self,
    ) -> tokio::sync::MutexGuard<'_, crate::registry::Registry> {
        self.registry.lock().await
    }
}
