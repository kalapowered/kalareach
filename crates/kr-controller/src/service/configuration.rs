//! Putting the configuration document into force, and what is in force.

use std::sync::Arc;

use kr_protocol::action::RevocationBarrier;
use kr_protocol::hostinfo::export::{ContentClass, Sentence};

use crate::error::{ControllerError, Result};

use super::Controller;
use super::barrier::Reach;
use super::capabilities::DESKTOP_REREAD_INTERVAL;

impl Controller {
    /// The session number admission enforces now, which a new workflow chain's created-session
    /// ceiling does not exceed.
    pub(crate) fn sessions_in_force(&self) -> u64 {
        self.sessions_in_force
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// What this host measures about itself: how long paired devices were without a connection, and
    /// what its sessions and adapters counted, once those reach it.
    #[must_use]
    pub fn metrics(&self) -> &Arc<kr_protocol::metrics::Recorder> {
        &self.metrics
    }

    /// Reads this environment's configuration.
    ///
    /// One reader, so the value a check reports and the value the host acts on cannot be two
    /// different readings of the same document.
    #[must_use]
    pub fn configuration(&self) -> kr_worker::config::Resolver {
        crate::config::open(&self.paths)
    }

    /// Whether the configuration document lets one package start in ACP mode, and the cause when it
    /// does not.
    ///
    /// The answer is read from the document on disk at each call and from nothing else: the copy
    /// the registry records of the document it accepted can lack the section after a release that
    /// does not read it has run, so it never decides. Nothing is written. A caller that also reads
    /// another member of the document, or the reading's status, takes one reading through
    /// [`Self::configuration`] and asks that reading, so every answer comes from one reading of
    /// the file.
    #[must_use]
    pub fn acp_answer(&self, package: &str) -> kr_protocol::hostinfo::configuration::AcpAnswer {
        self.configuration().loaded().acp_answer(package)
    }

    /// The ordinary preferences the last acceptance put in force.
    pub(super) fn in_force(&self) -> crate::config::InForce {
        self.in_force
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns what this host's configuration currently resolves to.
    ///
    /// The document is put into force first and the report is built from that same reading, so a
    /// value a person is shown is the value this host is acting on rather than a second reading of
    /// a file that may since have moved. A document edited outside this daemon therefore takes
    /// effect - ceiling, fence and capability invalidation alike - the next time anything asks
    /// this question, rather than at the next restart.
    #[cfg(any(test, feature = "testing"))]
    pub async fn effective_configuration(&self) -> kr_protocol::hostinfo::EffectiveConfiguration {
        let accepted = self.accept_configuration().await;
        self.report_configuration(&accepted).await
    }

    /// Builds the effective-value report from one accepted configuration.
    ///
    /// The running sessions that cannot say what limits they hold are counted here, after the
    /// acceptance has let go of its lock.
    pub(super) async fn report_configuration(
        &self,
        accepted: &crate::config::Accepted,
    ) -> kr_protocol::hostinfo::EffectiveConfiguration {
        let workers = {
            let registry = self.registry.lock().await;
            // A registry that cannot be read gives a count that says so: no read is not a count of
            // none, and the rows must not read as if every worker held the value.
            self.workers_lacking_the_limits_in(&registry)
                .unwrap_or_else(|_| crate::config::ceilings::LimitWorkers {
                    // Whether they still run cannot be told, so every one found at the start may.
                    earlier_run: self.earlier_sessions.len() as u64,
                    ..crate::config::ceilings::LimitWorkers::unread()
                })
        };
        crate::config::effective(
            accepted,
            self.hard_limits(),
            crate::desktop::default_profile(&self.desktop().await.0),
            workers,
            &self.started.followed,
        )
    }

    /// Puts the limits a reading decides in force, and returns what is in force.
    ///
    /// The reading decides each limit it can use, and leaves the one it refuses at the number last
    /// accepted. The sequence advances by one exactly when the numbers differ from the cell's, so
    /// a hand edit that changes nothing orders nothing.
    fn accept_limits(
        &self,
        resolver: &kr_worker::config::Resolver,
    ) -> crate::config::EnforcedLimits {
        let mut held = self
            .limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decided = crate::config::limits_in_force(resolver, held.accepted);
        if let Some(decided) = decided
            && decided != held.accepted
        {
            *held = crate::config::HeldLimits {
                sequence: held.sequence.saturating_add(1),
                accepted: decided,
                narrowed: held.narrowed.with(decided),
            };
        }
        crate::config::EnforcedLimits {
            value: held.accepted,
            from_document: decided.is_some(),
            narrowed: held.narrowed,
        }
    }

    /// The limits this host last accepted, with their sequence.
    #[must_use]
    pub fn limits_in_force(&self) -> crate::config::HeldLimits {
        *self
            .limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How many running sessions cannot say what limits their worker holds, as the registry stands,
    /// and how many of them an earlier run of the daemon started.
    ///
    /// The walk is the local-access one ([`sessions_with_a_worker`]). No worker confirms a limit
    /// yet, so each one walked is unconfirmed, and none is counted as unable to read the limits at
    /// all; the later step that carries the limits to a worker changes only the line that decides a
    /// worker's state. A session found at this run's start, and open still, is one an earlier run
    /// started.
    ///
    /// # Errors
    ///
    /// Returns a registry error when the rows cannot be read.
    pub(crate) fn workers_lacking_the_limits_in(
        &self,
        registry: &crate::registry::Registry,
    ) -> Result<crate::config::ceilings::LimitWorkers> {
        let sessions = sessions_with_a_worker(registry, |reservation_id| {
            self.local_access.made_here(reservation_id)
        })?;
        Ok(crate::config::ceilings::LimitWorkers {
            unsupported: 0,
            unconfirmed: sessions.len() as u64,
            earlier_run: sessions.intersection(&self.earlier_sessions).count() as u64,
            unread: false,
        })
    }

    /// Puts the configuration document on disk into force, and returns what is in force.
    ///
    /// The one ordered path, and the whole of the ordering is this lock: it is taken *before* the
    /// document is read, so an edit applying its own effects and a reader accepting what it found
    /// cannot interleave, and whichever of them runs last is the one that read the document that
    /// is actually on disk. The effects are derived from what moved since the last acceptance
    /// rather than from the request that caused it, which is what makes a document edited in a
    /// text editor owe exactly what the same edit made through this daemon owes; and they are
    /// applied on every acceptance rather than only when the revision number moved, because a
    /// document edited by hand can change what it says without changing what it calls itself.
    ///
    /// Nothing here returns an error. A failure is what the returned value carries, because the
    /// report is built from it and a report that quietly dropped the failure would describe a
    /// document this host is not acting on.
    pub(super) async fn accept_configuration(&self) -> crate::config::Accepted {
        let mut state = self.accepted_configuration.lock().await;
        let resolver = self.configuration();
        let mut owed = kr_protocol::hostinfo::configuration::owed(
            state.document.as_ref(),
            resolver.loaded().document.as_ref(),
        );
        // The ordinary preferences take effect by being read, so this reading is what the things
        // that act on them read until the next acceptance replaces it. It is written whatever the
        // effects below do: a sleep policy is in force because the document says it, not because
        // a registry write succeeded.
        *self
            .in_force
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            crate::config::InForce::of(&resolver);
        // The owner's settings for descriptions apply at once, with no fence to raise: the host
        // takes them at its next turn, and a reading that changed nothing changes nothing there.
        // The budgets are decided by this reading when it loaded a document, and are the ones this
        // host last accepted when it did not; the settings come from this reading and from no
        // second one of the file.
        let decided_budgets = crate::config::description_budgets_in_force(&resolver);
        let description_budgets = {
            let mut held = self
                .description_budgets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(decided) = decided_budgets {
                *held = decided;
            }
            crate::config::EnforcedDescriptionBudgets {
                value: *held,
                from_document: decided_budgets.is_some(),
            }
        };
        let limits = self.accept_limits(&resolver);
        self.descriptions
            .apply_settings(self.description_settings_of(&resolver));
        // The enrolment budgets the catalogue acts on, by the session number's rule: this reading
        // decides them when it loaded a document, and leaves them as they are when it did not.
        let mut budget_failure = None;
        let budgets = match crate::config::catalogue::budgets_in_force(&resolver) {
            Some(budgets) => match self.catalogue.put_budgets_in_force(budgets).await {
                // Package limits that moved raised the admission revision with them, in one step:
                // every worker is sent a round.
                Ok(moved) => {
                    if moved {
                        self.admissions_due();
                    }
                    crate::config::EnforcedBudgets {
                        value: budgets,
                        from_document: true,
                    }
                }
                // Budgets whose package limits moved do not move when the revision cannot be
                // raised for them: the acceptance reports that, and the next one tries again,
                // since the budgets in force still differ from this document's.
                Err(error) => {
                    budget_failure = Some(
                        Sentence::new()
                            .stated(
                                "the enrolment budgets did not change, because the admission \
                                 revision their package limits move could not be written: ",
                            )
                            .withheld(ContentClass::Message, &error.message),
                    );
                    crate::config::EnforcedBudgets {
                        value: self.catalogue.budgets_in_force(),
                        from_document: false,
                    }
                }
            },
            None => crate::config::EnforcedBudgets {
                value: self.catalogue.budgets_in_force(),
                from_document: false,
            },
        };
        // The disable policy the catalogue enforces, by the budgets' rule: this reading decides it
        // when it loaded a document, whether the document names one or leaves the default, and
        // leaves it as it is when it did not. It is recorded with the admission revision it moves,
        // so a change sends every worker a round; one that cannot be recorded changes nothing.
        let mut policy_failure = None;
        let disable_policy = match crate::config::catalogue::disable_policy_in_force(&resolver) {
            Some(policy) => match self.catalogue.put_disable_policy_in_force(policy).await {
                Ok(moved) => {
                    if moved {
                        self.admissions_due();
                    }
                    crate::config::EnforcedDisablePolicy {
                        value: Some(policy),
                        from_document: true,
                    }
                }
                Err(error) => {
                    policy_failure = Some(
                        Sentence::new()
                            .stated(
                                "the disable policy did not change, because it could not be \
                                 recorded with the admission revision it moves: ",
                            )
                            .withheld(ContentClass::Message, &error.message),
                    );
                    crate::config::EnforcedDisablePolicy {
                        value: self.held_disable_policy(&mut policy_failure).await,
                        from_document: false,
                    }
                }
            },
            None => crate::config::EnforcedDisablePolicy {
                value: self.held_disable_policy(&mut policy_failure).await,
                from_document: false,
            },
        };
        // The rights ceiling a paired device's request is decided against, from this reading when
        // it produced a document and as it was when it did not. Before the fence below, so a
        // narrower ceiling decides every request from here on while the work admitted under the
        // wider one is fenced; a reading that decided nothing lifts nothing.
        //
        // A ceiling that moves is a restrictive change: its debt is written before the ceiling
        // moves, and published once it has. A ceiling whose debt cannot be written does not move:
        // the acceptance reports that, and is attempted again by the next one, since the record of
        // what this environment accepted advances only once every effect landed.
        let mut ceiling_debt = None;
        let mut ceiling_failure = None;
        let (rights, ceiling_moved, ceiling_barrier) = {
            let mut held = self
                .rights_ceiling
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let decided = resolver.loaded().document.as_ref();
            let mut moved = false;
            if let Some(document) = decided {
                let configured = crate::config::ceilings::configured_rights(&document.ceilings);
                moved = *held != configured;
                if moved {
                    match self.owe_debt("a change of the rights ceiling", Reach::Host) {
                        Ok(debt) => {
                            ceiling_debt = Some(debt);
                            *held = configured;
                            self.advance_authority_epoch();
                        }
                        Err(error) => {
                            moved = false;
                            ceiling_failure = Some(
                                Sentence::new()
                                    .stated(
                                        "the rights ceiling did not change, because the fence its \
                                         change owes could not be written down: ",
                                    )
                                    .withheld(ContentClass::Message, &error.to_string()),
                            );
                        }
                    }
                }
            }
            // Covered by the barrier below, which this acceptance raises once the ceiling has
            // moved, whatever else it does first.
            let own = ceiling_debt.map(|debt| self.publish_debts(&[(debt, Reach::Host)]));
            (
                crate::config::EnforcedRights {
                    ceiling: held.clone(),
                    // A ceiling kept because its change could not be written down is not the one
                    // this document names.
                    from_document: decided.is_some() && ceiling_failure.is_none(),
                },
                moved,
                own,
            )
        };
        // The fence answers for the ceiling in force as well as for the document last accepted.
        // The two part when an acceptance put its ceiling in force and an effect after it failed:
        // the document stays the one before, while devices are served under the new ceiling. A
        // later document that matches the old one then moves nothing against it, and it still
        // withdraws what the ceiling in force allowed, so the work admitted under that ceiling is
        // fenced like any other.
        //
        // And a fence an earlier reading owed and could not raise is owed until one is raised.
        // Nothing else settles it: once the ceiling it answered for is in force, no reading moves
        // anything, and a reading that let the debt go would leave the work admitted under the
        // withdrawn ceiling admitted.
        // A fence this acceptance owes for its own change: its ceiling moved, or the document it
        // reads withdrew something the ceiling in force already matched. A ceiling that could not
        // move withdrew nothing, so it owes none. A debt an earlier barrier left published is
        // raised too, and its own debt is never created for it: if another barrier captures that
        // debt first, this one captures nothing and reports the barrier as it stands.
        let owes_own = (owed.fences_dispatch || ceiling_moved) && ceiling_failure.is_none();
        let owed_elsewhere = !self.debts().published.is_empty();
        owed.fences_dispatch = owes_own || owed_elsewhere;
        let fence_now = owed.fences_dispatch;
        let (sessions, mut failure) = self.apply_session_limit(&resolver, &state).await;
        // The push gateways the document lists, and what is let go of that it no longer lists.
        // A reading that decided nothing leaves the list as it is.
        let gateway_failure = self.apply_push_gateways(&resolver).await;
        // Read here, while the lock that orders acceptances is held: another acceptance can move
        // the list as soon as it is let go, and this report is of this reading.
        let push_gateways = self.gateways.listed();
        for problem in [
            ceiling_failure,
            budget_failure,
            policy_failure,
            gateway_failure,
        ]
        .into_iter()
        .flatten()
        {
            failure = Some(match failure {
                Some(earlier) => earlier.stated("; ").sentence(&problem),
                None => problem,
            });
        }
        if sessions.from_document {
            // Recorded the moment the registry took it, separately from everything below. A later
            // effect that fails does not put this number back, and a state that said it had would
            // make the next report describe a ceiling admission is no longer enforcing.
            state.sessions = sessions.value;
            self.sessions_in_force
                .store(sessions.value, std::sync::atomic::Ordering::SeqCst);
        }
        // The durable fact, read before anything acts on it. The flag this process used to keep
        // decided nothing that survived it.
        let (owed_before, mut unreadable) = self.fence_owed().await;
        let mut barrier = None;
        if fence_now {
            // Attempted whatever else failed, because the values above are already in force: the
            // narrower ceiling decides every request from here on, and the work admitted under the
            // one it replaced is dispatchable until the revision advances. An effect that failed
            // earlier is a reason to fence rather than a reason to skip it.
            //
            // Before anything is told the ceiling moved. Work admitted under the ceiling this
            // document withdrew has to stop being dispatchable first, whoever wrote the document.
            // The revision advance writes the worker debt with it, so the fence is recorded as
            // owed before the announcement travels and before any effect below runs. A fence owed
            // with no debt of this acceptance's own, for a document whose ceiling the one in force
            // already matched, is raised under a debt held in memory.
            let own = match ceiling_barrier {
                Some(own) => own,
                None if owes_own => {
                    self.publish_debts(&[(crate::grants::store::DebtId::fresh(), Reach::Host)])
                }
                None => self.publish_debts(&[]),
            };
            match self.barrier(own).await {
                Ok(raised) => {
                    barrier = Some(raised);
                }
                Err(error) => {
                    // The debt stays published, so every admission and forward is refused before
                    // the report is read: work admitted under the ceiling this document withdrew is
                    // still dispatchable until the revision advances, and the revision is exactly
                    // what did not advance. It is left to the debt pass, which is woken for it.
                    let fenced = Sentence::new()
                        .stated("dispatch could not be fenced: ")
                        .withheld(ContentClass::Message, &error.to_string());
                    // Beside whatever failed before it rather than instead of it. Both are
                    // effects this document owed, and a report that named one of them would send
                    // a person to fix half of what is wrong.
                    failure = Some(match failure {
                        Some(earlier) => earlier.stated("; ").sentence(&fenced),
                        None => fenced,
                    });
                }
            }
        }
        if failure.is_none() && !owed.fences_dispatch && owed_before.is_some() {
            // A fence this environment raised earlier that a worker had not acknowledged. The debt
            // is this host's, not the document's: the document has not moved since, so nothing
            // above would raise it again, and a change asked for a second time would otherwise be
            // told it was done. Announcing again is how a worker that has since answered, or since
            // ended, settles it, and it advances no revision.
            match self.announce_authority_revision().await {
                Ok(reported) => barrier = Some(reported),
                Err(error) => {
                    failure = Some(
                        Sentence::new()
                            .stated("the outstanding fence could not be checked: ")
                            .withheld(ContentClass::Message, &error.to_string()),
                    );
                }
            }
        }
        if failure.is_none()
            && owed
                .invalidated
                .contains(&kr_protocol::desktop::CapabilityInvalidation::WorkerProfile)
            && let Err(error) = self.invalidate_profile_evidence(&resolver).await
        {
            failure = Some(
                Sentence::new()
                    .stated(
                        "the capability evidence taken under the old profile could not be \
                         replaced: ",
                    )
                    .withheld(ContentClass::Message, &error.to_string()),
            );
        }
        let effects_applied = failure.is_none();
        // A reading that produced no document decided nothing, so there is nothing to record. An
        // absent or unusable file leaves what was in force in force, which is the rule `owed`
        // follows on the way in; replacing the accepted document with nothing would break it on
        // the way out, because the next usable document would then be compared against empty
        // defaults and a ceiling removed while the file could not be read would be lifted without
        // a fence.
        let decided = resolver.loaded().document.is_some();
        if effects_applied && decided {
            // Recorded once every effect has landed, so a failed acceptance is retried by the
            // next one instead of being remembered as done. What this records is which document
            // was accepted; the fence debt is not here, because a value this process holds cannot
            // outlive it and only a worker answering settles one.
            state.revision = resolver.revision();
            // As this host keeps it: a limit the reading refused holds the number in force, so
            // that the next start finds what was last accepted and not the refused number.
            state.document = resolver
                .loaded()
                .document
                .as_ref()
                .map(|document| crate::config::held_in(document, limits.value));
            // And durably, because the next daemon has to be able to tell a document this host
            // acted on from one it never reached. It is the same record in the registry row that
            // holds the fence debt, written in the opposite order: the debt before the effects,
            // because it says what is still owed, and this after them, because it says what is
            // done.
            let accepted = crate::registry::AcceptedConfiguration {
                revision: state.revision,
                document: crate::config::recorded(state.document.as_ref()),
            };
            if let Err(error) = self
                .registry
                .lock()
                .await
                .record_accepted_configuration(&accepted)
            {
                failure = Some(
                    Sentence::new()
                        .stated(
                            "this host applied the document and could not record that it had, so \
                             it will apply it again when it next starts: ",
                        )
                        .withheld(ContentClass::Message, &error.to_string()),
                );
            }
        }
        drop(state);
        // Read back after the effects rather than derived from them. A fence raised above is owed
        // whatever happened afterwards, and one raised by an earlier daemon is owed although
        // nothing in this process raised it.
        let (fence_owed, unreadable_now) = self.fence_owed().await;
        unreadable = unreadable.or(unreadable_now);
        if failure.is_none() {
            failure = unreadable;
        }
        crate::config::Accepted {
            resolver,
            sessions,
            budgets,
            disable_policy,
            owed,
            barrier,
            fence_owed,
            effects_applied,
            not_in_force: failure,
            description_budgets,
            limits,
            rights,
            push_gateways,
        }
    }

    /// Puts the document's list of push gateways where the delivery service reads it, and lets go
    /// of the credentials held for a gateway the list no longer allows. Returns why it could not
    /// let go of them, if it could not.
    ///
    /// A document that decided nothing, because it is absent or this build cannot use it, leaves
    /// the list in force as it was, so a file nobody can read retires nothing. The list comes from
    /// the document on disk, never from the copy the registry records of the one it accepted: a
    /// release that does not read the section records that copy without it, and a list taken from
    /// it after a rollback and a move forward would retire every gateway the owner listed.
    ///
    /// Taken with the registry, which a registration holds while it writes its destination and
    /// keeps its credential: a registration is either written before the list moves, and then
    /// found and let go of here, or refused after it.
    pub(super) async fn apply_push_gateways(
        &self,
        resolver: &kr_worker::config::Resolver,
    ) -> Option<Sentence> {
        let document = resolver.loaded().document.as_ref()?;
        let registry = self.registry.lock().await;
        // In the journal's lock, which the sweep of owed revocations reads the list under, so a
        // debt is never given up for a gateway after this has taken it out.
        self.delivery.replace_gateways(document.push.gateways());
        let failure = self.let_go_of_credentials_outside_the_gateways();
        drop(registry);
        failure
    }

    /// The disable policy already in force, for a reading that decided none, or `None` with the
    /// reason added to `failure` where the policy this host holds cannot be read: an unreadable
    /// policy is never reported as the default.
    async fn held_disable_policy(
        &self,
        failure: &mut Option<Sentence>,
    ) -> Option<kr_protocol::admission::RevocationPolicy> {
        match self.catalogue.disable_policy_in_force().await {
            Ok(policy) => Some(policy),
            Err(error) => {
                let problem = Sentence::new()
                    .stated("the disable policy this host holds could not be read: ")
                    .withheld(ContentClass::Message, &error.message);
                *failure = Some(match failure.take() {
                    Some(earlier) => earlier.stated("; ").sentence(&problem),
                    None => problem,
                });
                None
            }
        }
    }

    /// Puts the document's session ceiling where admission reads it, and returns what is in force.
    ///
    /// A document this host can read decides the number admission enforces, whether it names one
    /// or leaves it to the product default: both are things the document says. A document that is
    /// absent, one this build cannot read and one whose write failed decide nothing, and then the
    /// number admission already enforces stays exactly as it is and is what the report prints: a
    /// restriction the owner accepted must not be lifted because a later build could not read the
    /// file it was in, and it must not be *reported* as lifted either.
    async fn apply_session_limit(
        &self,
        resolver: &kr_worker::config::Resolver,
        state: &crate::config::AcceptedState,
    ) -> (crate::config::Enforced, Option<Sentence>) {
        let retained = crate::config::Enforced {
            value: state.sessions,
            from_document: false,
        };
        let Some(limit) = crate::config::session_limit_in_force(resolver, self.hard_limits())
        else {
            return (retained, None);
        };
        match self.registry.lock().await.set_session_limit(limit) {
            Ok(()) => (
                crate::config::Enforced {
                    value: limit,
                    from_document: true,
                },
                None,
            ),
            Err(error) => (
                retained,
                Some(
                    Sentence::new()
                        .stated("this host still admits ")
                        .number(state.sessions)
                        .stated(
                            " sessions, because the number this document asks for could not be \
                             recorded: ",
                        )
                        .withheld(ContentClass::Message, &error.to_string()),
                ),
            ),
        }
    }

    /// Replaces the capability evidence taken under a profile this host no longer creates sessions
    /// in.
    ///
    /// Nothing migrates a worker: a running session keeps the profile it was created in, and the
    /// new value applies to sessions created afterwards. What is replaced is the evidence, because
    /// evidence about a profile this host has stopped using is no longer about this host.
    ///
    /// # Errors
    ///
    /// Returns an error when the replacement evidence could not be recorded. Reporting success
    /// would publish records under a revision that no longer describes them, which is the one
    /// thing a revision exists to prevent.
    async fn invalidate_profile_evidence(
        &self,
        resolver: &kr_worker::config::Resolver,
    ) -> Result<()> {
        // Taken from the configuration this acceptance read, so the evidence is replaced under
        // the profile the report describes rather than under whatever is on disk a moment later.
        *self
            .in_force
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            crate::config::InForce::of(resolver);
        let mut reading = self.desktop.lock().await;
        reading.read_at = std::time::Instant::now()
            .checked_sub(DESKTOP_REREAD_INTERVAL)
            .unwrap_or_else(std::time::Instant::now);
        drop(reading);
        self.capability_report().await?;
        Ok(())
    }

    /// Applies one validated configuration edit made under no admission, as a test makes it: the
    /// write of [`Self::apply_configuration_standing`] always stands.
    ///
    /// # Errors
    ///
    /// As `apply_configuration_standing`, without an admission's refusal.
    #[cfg(any(test, feature = "testing"))]
    pub async fn apply_configuration(
        self: &Arc<Self>,
        change: &kr_protocol::hostinfo::configuration::Change,
    ) -> Result<crate::config::Applied> {
        self.apply_configuration_standing(change, &|write| write())
            .await
    }

    /// Applies one validated configuration edit made under an admission and does what the change
    /// owes: `standing` runs the write once everything the change waited for is behind it, and
    /// refuses it when the admission no longer stands ([`crate::config::apply_standing`]).
    ///
    /// A change that affects authority fences dispatch *before* this returns, which is section
    /// 26's "changes affecting authority fence dispatch before acknowledgement": the caller is
    /// told the change is in force only once work admitted under the old authority can no longer
    /// be dispatched. Nothing migrates a worker: a running session keeps the profile it was
    /// created in, and the evidence taken under the old one is invalidated rather than reused.
    ///
    /// # Errors
    ///
    /// Returns an error when the edit is refused, when an effect could not be applied, or when a
    /// worker has not yet acknowledged the fence the change raised, and the admission's refusal,
    /// in which case nothing was written.
    pub(crate) async fn apply_configuration_standing(
        self: &Arc<Self>,
        change: &kr_protocol::hostinfo::configuration::Change,
        standing: crate::config::Standing<'_>,
    ) -> Result<crate::config::Applied> {
        let edit =
            crate::config::apply_standing(&self.paths, change, self.hard_limits(), standing)?;
        // Inside the edit lock, and through the one path every other revision takes: what this
        // daemon does with a document it wrote is what it does with a document somebody else
        // wrote. Holding the lock across it is what keeps the effects and the write together, so
        // a slower older edit cannot put its number back after a newer one has landed.
        let accepted = self.accept_configuration().await;
        let applied = crate::config::Applied {
            revision: edit.revision,
            effect: edit.effect,
            invalidated: accepted.owed.invalidated.clone(),
            fences_dispatch: accepted.owed.fences_dispatch,
            authority_revision: accepted
                .barrier
                .as_ref()
                .map(|barrier| barrier.authority_revision),
            barrier_holds: accepted
                .barrier
                .as_ref()
                .is_none_or(RevocationBarrier::holds),
            pending_workers: accepted
                .barrier
                .as_ref()
                .map_or(0, |barrier| barrier.pending().len() as u64),
        };
        // The durable debt, not the barrier this call happens to hold. A fence an earlier daemon
        // raised and no worker answered is owed by this environment, and a caller told its change
        // is in force would be told something that is not yet true of that worker.
        let outstanding = accepted.fence_outstanding();
        let not_in_force = accepted.not_in_force.clone();
        drop(accepted);
        drop(edit);
        if let Some(problem) = not_in_force {
            return Err(ControllerError::Configuration(format!(
                "revision {} is written and is not in force: {problem}",
                applied.revision
            )));
        }
        if let Some(outstanding) = outstanding {
            // Section 26 says a change affecting authority fences dispatch *before* it is
            // acknowledged. A worker that has not acknowledged its fence still holds work admitted
            // under the authority this change withdrew, so the revision is recorded and the caller
            // is told what is outstanding rather than told it is done.
            return Err(ControllerError::Configuration(format!(
                "revision {} is written and dispatch is fenced: {outstanding}; the change is in \
                 force for dispatch once they answer",
                applied.revision
            )));
        }
        Ok(applied)
    }

    /// The resource limits a configured ceiling is intersected with on this machine.
    ///
    /// This host does not turn its own headroom into a session number, so nothing is established
    /// and an owner's configured number applies; a create that finds storage, terminals or
    /// processes short is refused on its own (`service::resources`). The value is here rather than
    /// at each call site so the day a number is measured there is one place to answer from.
    #[must_use]
    pub fn hard_limits(&self) -> crate::config::HardLimits {
        crate::config::HardLimits {
            sessions_per_environment: None,
            physical_memory_bytes: kr_describe::resource::platform::physical_memory_bytes(),
        }
    }
}

/// The sessions whose worker may still run, as `registry` stands: every recorded worker, and every
/// claimed or fenced reservation that `made_here` does not say this run of the daemon made, whose
/// worker may still be alive.
///
/// # Errors
///
/// Returns a registry error when the rows cannot be read.
pub(super) fn sessions_with_a_worker(
    registry: &crate::registry::Registry,
    made_here: impl Fn(kr_protocol::worker::ReservationId) -> bool,
) -> Result<std::collections::BTreeSet<kr_protocol::ids::SessionId>> {
    use crate::registry::LaunchPhase;
    let mut sessions = std::collections::BTreeSet::new();
    for worker in registry.workers()? {
        sessions.insert(worker.session_id);
    }
    for phase in [LaunchPhase::Claimed, LaunchPhase::Fenced] {
        for reservation in registry.reservations_in(phase)? {
            // A reservation fenced before any worker claimed it handed nobody a specification,
            // so there is no worker behind it.
            if phase == LaunchPhase::Fenced && reservation.claimed_key.is_none() {
                continue;
            }
            if !made_here(reservation.reservation_id) {
                sessions.insert(reservation.session_id);
            }
        }
    }
    Ok(sessions)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use kr_ipc::peer::PeerIdentity;
    use kr_protocol::describe::DescriptionConfigureParams;
    use kr_protocol::envelope::{ActionTarget, MutationRequest, ParamsValue};
    use kr_protocol::ids::{ActionId, ActionWindowId, ConnectionId, RequestId};
    use kr_protocol::method::{Method, MethodVersion};
    use kr_protocol::scalars::{DurationMs, Nullable};

    use crate::authority::AdmittedMutation;
    use crate::error::ControllerError;
    use crate::service::Controller;
    use crate::service::a_floor_owed_its_record::daemon;

    /// A request to turn descriptions off.
    fn turn_off(controller: &Controller) -> MutationRequest {
        MutationRequest {
            request_id: RequestId::new(1),
            method: Method::DescriptionConfigure.into(),
            method_version: MethodVersion::V1,
            action_id: ActionId::new(kr_ipc::new_uuid()),
            grant_id: Nullable::null(),
            target: ActionTarget::environment(controller.paths.environment_id()),
            expected: ParamsValue::empty(),
            action_window_id: ActionWindowId::new("local:test").expect("a window"),
            requested_ttl_ms: DurationMs::new(30_000),
            params: ParamsValue::from_typed(&DescriptionConfigureParams {
                enabled: Nullable::some(false),
                on_battery: Nullable::null(),
            })
            .expect("encodes"),
        }
    }

    /// A connection the daemon has admitted, and the admission a setting change carries from it,
    /// good for `deadline_in`.
    async fn admission(
        controller: &Controller,
        deadline_in: Option<Duration>,
    ) -> (ConnectionId, AdmittedMutation) {
        let connection_id = ConnectionId::new(kr_ipc::new_uuid());
        controller
            .admit_connection(
                connection_id,
                &kr_protocol::ids::ActorId::new("local:test").expect("a principal"),
                &PeerIdentity {
                    uid: kr_ipc::paths::current_uid(),
                    gid: 0,
                    pid: None,
                },
                kr_protocol::local::LocalClientKind::Cli,
            )
            .await
            .expect("the connection is registered");
        let admitted_revision = controller
            .admitted_revision(connection_id)
            .expect("the connection is registered");
        let deadline = deadline_in.map(|within| {
            controller
                .clock
                .now()
                .checked_add(within)
                .expect("a deadline")
        });
        (
            connection_id,
            AdmittedMutation {
                connection_id,
                admitted_revision,
                deadline,
            },
        )
    }

    /// KR-REQ-22.01: a description setting is written only while the admission it was accepted
    /// under still stands at the write. The admission is asked once the edit is ready and its
    /// waits are behind it, and the registration is held until the document is written: a
    /// registration withdrawn, or a window spent, between the first admission and the write
    /// refuses it with the document untouched. The control is an admission that stands, whose
    /// write is made.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_description_setting_is_written_only_while_its_admission_stands_at_the_write() {
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        assert!(controller.description_settings().enabled, "on by default");

        // Control: an admission that stands, at the write as before it.
        let (_standing, carried) = admission(&controller, Some(Duration::from_secs(60))).await;
        controller
            .description_write(
                Method::DescriptionConfigure,
                &turn_off(&controller),
                carried,
            )
            .await
            .expect("the setting is written");
        assert!(!controller.description_settings().enabled);
        controller
            .apply_configuration(
                &kr_protocol::hostinfo::configuration::Change::Descriptions {
                    enabled: Some(true),
                    on_battery: None,
                },
            )
            .await
            .expect("the setting is put back");
        assert!(controller.description_settings().enabled);

        // The registration is withdrawn after the change was admitted and before its write: the
        // write is the one place that can see it.
        let (connection_id, carried) = admission(&controller, Some(Duration::from_secs(60))).await;
        let (arrived, release) = controller.descriptions().pauses.before_configuration.arm();
        let writing = {
            let controller = Arc::clone(&controller);
            tokio::spawn(async move {
                controller
                    .description_write(
                        Method::DescriptionConfigure,
                        &turn_off(&controller),
                        carried,
                    )
                    .await
            })
        };
        tokio::task::spawn_blocking(move || arrived.recv_timeout(Duration::from_secs(30)))
            .await
            .expect("the wait ends")
            .expect("the change reached its write");
        controller.deregister(connection_id);
        release.send(()).expect("the change goes on");
        let refused = writing.await.expect("the change ends");
        assert!(
            matches!(refused, Err(ControllerError::PermissionDenied { .. })),
            "{refused:?}"
        );
        assert!(
            controller.description_settings().enabled,
            "nothing was written for a registration that was gone"
        );

        // A window that is spent by the write refuses it as freshness.
        let (_spent, carried) = admission(&controller, Some(Duration::ZERO)).await;
        let expired = controller
            .description_write(
                Method::DescriptionConfigure,
                &turn_off(&controller),
                carried,
            )
            .await;
        assert!(
            matches!(expired, Err(ControllerError::WindowExpired { .. })),
            "{expired:?}"
        );
        assert!(controller.description_settings().enabled);
    }

    /// KR-REQ-22.10: an acceptance reads the configuration document once, and what it derives from
    /// the document, the settings the description host takes among it, comes from that reading: a
    /// second reading is a second chance for the file to have moved between the two.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_acceptance_reads_the_configuration_document_once() {
        use kr_protocol::hostinfo::configuration::{
            ConfigurationCeilings, ConfigurationDocument, DescriptionBudgets, contents,
        };

        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let document = ConfigurationDocument {
            ceilings: ConfigurationCeilings {
                description_budgets: Some(DescriptionBudgets {
                    process_memory_bytes: Nullable::some(2 << 30),
                    reserve_bytes: Nullable::null(),
                }),
                ..ConfigurationCeilings::default()
            },
            ..ConfigurationDocument::empty()
        };
        kr_ipc::paths::write_owner_only_file(
            controller.configuration().document(),
            contents(&document).as_bytes(),
        )
        .expect("writes the document");

        let before = crate::config::reads::of(&controller.paths);
        controller.accept_configuration().await;
        assert_eq!(
            crate::config::reads::of(&controller.paths) - before,
            1,
            "one acceptance, one reading of the document"
        );
    }

    /// KR-REQ-22.10: the settings an acceptance gives the description host come from the reading
    /// that acceptance took, and from no second reading of the file: a document edited between the
    /// reading and the settings does not make the host take other budgets than the ones its report
    /// describes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_settings_the_host_takes_are_those_of_the_reading_the_acceptance_took() {
        use kr_protocol::hostinfo::configuration::{
            ConfigurationCeilings, ConfigurationDocument, DescriptionBudgets, contents,
        };

        const GIB: u64 = 1 << 30;
        let temp = kr_ipc::testing::TempHost::create();
        let controller = daemon(&temp).await;
        let write = |ceiling: u64| {
            let document = ConfigurationDocument {
                ceilings: ConfigurationCeilings {
                    description_budgets: Some(DescriptionBudgets {
                        process_memory_bytes: Nullable::some(ceiling),
                        reserve_bytes: Nullable::null(),
                    }),
                    ..ConfigurationCeilings::default()
                },
                ..ConfigurationDocument::empty()
            };
            kr_ipc::paths::write_owner_only_file(
                controller.configuration().document(),
                contents(&document).as_bytes(),
            )
            .expect("writes the document");
        };

        write(2 * GIB);
        let reading = controller.configuration();
        // The owner edits the file after the reading was taken.
        write(GIB);
        assert_eq!(
            controller
                .description_settings_of(&reading)
                .owner_ceiling_bytes,
            Some(2 * GIB),
            "the settings are the reading's, not the file's now"
        );
        assert_eq!(
            controller.description_settings().owner_ceiling_bytes,
            Some(GIB),
            "a reading taken now is the file as it is now"
        );
    }

    /// The answer for ACP mode, as the daemon gives it from the document on disk.
    mod acp_answer {
        use kr_protocol::hostinfo::configuration::{
            AcpAnswer, AcpCause, ConfigurationDocument, DocumentState, MAX_LEN, READS_THROUGH,
        };

        use crate::registry::AcceptedConfiguration;
        use crate::service::Controller;
        use crate::service::a_floor_owed_its_record::{daemon, until};
        use crate::service::net::tests::daemon_after_its_first_passes;

        const LISTED: &str = "kalareach/gemini-cli";
        const OTHER: &str = "kalareach/qoder-cli";

        /// A document an owner wrote by hand, with its own spacing, listing both packages.
        const BOTH: &str = "{ \"version\": 3, \"level\": 8,\n  \"acp\": { \"packages\": [\n    \
                            \"kalareach/gemini-cli\", \"kalareach/qoder-cli\" ] } }\n";

        /// The same hand-written document after the owner takes the first package off the list.
        const ONLY_THE_OTHER: &str = "{ \"version\": 3, \"level\": 8,\n  \"acp\": { \"packages\": \
                                      [ \"kalareach/qoder-cli\" ] } }\n";

        fn write_document(controller: &Controller, bytes: &[u8]) {
            kr_ipc::paths::write_owner_only_file(
                &kr_worker::config::document_path(&controller.paths),
                bytes,
            )
            .expect("writes the document");
        }

        /// Makes the registry's copy of the accepted document the one a release that does not read
        /// the section records: a document with no `acp` member.
        async fn record_a_copy_without_the_section(controller: &Controller) {
            let accepted = AcceptedConfiguration {
                revision: 9,
                document: crate::config::recorded(Some(&ConfigurationDocument::empty())),
            };
            controller
                .registry
                .lock()
                .await
                .record_accepted_configuration(&accepted)
                .expect("records the copy");
        }

        async fn accepted_copy(controller: &Controller) -> (u64, Option<String>) {
            let copy = controller
                .registry
                .lock()
                .await
                .accepted_configuration()
                .expect("reads the copy");
            (copy.revision, copy.document)
        }

        /// What a case takes of the document's folder and of the registry's copy: the document's
        /// bytes and the folder's names, then the copy's revision and text.
        type Stored = ((Vec<u8>, Vec<String>), (u64, Option<String>));

        /// Says which part of two snapshots differs, with the names that came or went, so that a
        /// failure names its cause.
        fn what_differs(before: &Stored, after: &Stored) -> String {
            let ((document_before, names_before), copy_before) = before;
            let ((document_after, names_after), copy_after) = after;
            let mut parts = Vec::new();
            if document_before != document_after {
                parts.push(format!(
                    "the document's bytes ({} before, {} after)",
                    document_before.len(),
                    document_after.len()
                ));
            }
            if names_before != names_after {
                let came: Vec<&String> = names_after
                    .iter()
                    .filter(|name| !names_before.contains(name))
                    .collect();
                let went: Vec<&String> = names_before
                    .iter()
                    .filter(|name| !names_after.contains(name))
                    .collect();
                parts.push(format!("the folder's names (came {came:?}, went {went:?})"));
            }
            if copy_before != copy_after {
                parts.push(format!(
                    "the registry's copy ({copy_before:?} before, {copy_after:?} after)"
                ));
            }
            parts.join("; ")
        }

        fn too_large() -> Vec<u8> {
            vec![b'x'; usize::try_from(MAX_LEN).expect("a usize") + 1]
        }

        /// The answer is read from the file at each call, and the registry's copy of the document
        /// the daemon accepted never decides it. After a release that does not read the section has
        /// run and the host has moved forward again, the copy can lack a section that the file
        /// holds, until a start records it; an edit of the file reaches the next answer without a
        /// restart, and each answer reads the document once.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn the_answer_follows_the_file_at_each_call_and_not_the_registrys_copy() {
            let temp = kr_ipc::testing::TempHost::create();
            let controller = daemon(&temp).await;

            // The two are made to differ after the start, because a start accepts a file that
            // differs from the copy and records the section again.
            write_document(&controller, BOTH.as_bytes());
            record_a_copy_without_the_section(&controller).await;
            let (_, copy) = accepted_copy(&controller).await;
            let copy = copy.expect("a copy is recorded");
            assert!(!copy.contains("acp"), "the copy has no section: {copy}");

            let before = crate::config::reads::of(&controller.paths);
            assert_eq!(
                controller.acp_answer(LISTED),
                AcpAnswer::On,
                "the file lists it and the copy does not"
            );
            assert_eq!(
                crate::config::reads::of(&controller.paths) - before,
                1,
                "one answer reads the document once"
            );

            // The owner edits the file and the daemon is not restarted.
            write_document(&controller, ONLY_THE_OTHER.as_bytes());
            let before = crate::config::reads::of(&controller.paths);
            assert_eq!(
                controller.acp_answer(LISTED),
                AcpAnswer::Off(AcpCause::NotListed),
                "the next answer is the file as it now is"
            );
            assert_eq!(
                crate::config::reads::of(&controller.paths) - before,
                1,
                "the next answer reads the document once again"
            );
            assert_eq!(controller.acp_answer(OTHER), AcpAnswer::On);
        }

        /// A file the daemon cannot read answers off with that state, even after a call read a
        /// usable list from it, and the first call after the file is put right answers from it
        /// again.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn an_unreadable_file_answers_off_with_its_state() {
            let temp = kr_ipc::testing::TempHost::create();
            let controller = daemon(&temp).await;
            let unreadable = AcpAnswer::Off(AcpCause::DocumentUnusable(DocumentState::Unreadable));

            write_document(&controller, BOTH.as_bytes());
            assert_eq!(
                controller.acp_answer(LISTED),
                AcpAnswer::On,
                "the file lists it and the daemon reads it"
            );

            write_document(&controller, &too_large());
            assert_eq!(
                controller.acp_answer(LISTED),
                unreadable,
                "a file larger than the bound is not read, and the list read before is not kept"
            );

            write_document(&controller, BOTH.as_bytes());
            assert_eq!(
                controller.acp_answer(LISTED),
                AcpAnswer::On,
                "the control: the file as it now is"
            );

            write_document(&controller, &too_large());
            assert_eq!(
                controller.acp_answer(LISTED),
                unreadable,
                "a file larger than the bound once more"
            );
        }

        /// Answering changes no byte of the document, no file beside it and nothing
        /// the registry records of the accepted document, whatever state the document is in. The
        /// document is hand-written with its own spacing and the registry's copy differs from it, so
        /// a write-back of the canonical text or a record of the reading would show.
        ///
        /// The daemon starts once its first passes are over. They write the host's clock floor and
        /// the automation journal into the folder that this case lists, and a write that landed
        /// between the two snapshots would show as a change that answering did not make.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn answering_writes_nothing() {
            let temp = kr_ipc::testing::TempHost::create();
            let controller = daemon_after_its_first_passes(&temp).await;
            // The automation journal (`workflows.db`, with its journal file) is written by the
            // sweep and dispatch tasks that the start spawns last, which the wait above does not
            // cover.
            until(
                "the daemon's first automation passes are over",
                async || {
                    controller.automation().dispatch_passes() >= 1
                        && controller.automation().sweep_passes() >= 1
                },
            )
            .await;
            let folder = kr_worker::config::document_path(&controller.paths)
                .parent()
                .expect("a folder")
                .to_path_buf();
            let newer_version = format!(
                "{{ \"version\": {}, \"level\": 8,\n  \"acp\": {{ \"packages\": [ \
                 \"kalareach/gemini-cli\" ] }} }}\n",
                READS_THROUGH + 1
            );

            let states: [(&str, Vec<u8>); 7] = [
                ("a section that is unset", b"{ \"version\": 3 }\n".to_vec()),
                (
                    "an empty list",
                    b"{ \"version\": 3, \"level\": 8,\n  \"acp\": { \"packages\": [ ] } }\n"
                        .to_vec(),
                ),
                ("a listed package", BOTH.as_bytes().to_vec()),
                (
                    "a package that is not listed",
                    ONLY_THE_OTHER.as_bytes().to_vec(),
                ),
                (
                    "an invalid document",
                    b"{ \"version\": 3, \"level\": 7,\n  \"acp\": { \"packages\": [ \
                      \"kalareach/gemini-cli\" ] } }\n"
                        .to_vec(),
                ),
                ("a version that is not read", newer_version.into_bytes()),
                ("a file that cannot be read", too_large()),
            ];
            for (state, bytes) in states {
                write_document(&controller, &bytes);
                record_a_copy_without_the_section(&controller).await;
                let stored = |controller: &Controller| {
                    let mut names: Vec<String> = std::fs::read_dir(&folder)
                        .expect("reads the folder")
                        .map(|entry| {
                            entry
                                .expect("an entry")
                                .file_name()
                                .to_string_lossy()
                                .into_owned()
                        })
                        .collect();
                    names.sort();
                    (
                        std::fs::read(kr_worker::config::document_path(&controller.paths))
                            .expect("reads the document"),
                        names,
                    )
                };

                let before = (stored(&controller), accepted_copy(&controller).await);
                let _ = controller.acp_answer(LISTED);
                let after = (stored(&controller), accepted_copy(&controller).await);
                assert!(
                    before == after,
                    "answering changed what is stored for {state}: {}",
                    what_differs(&before, &after)
                );
            }
        }
    }
}
