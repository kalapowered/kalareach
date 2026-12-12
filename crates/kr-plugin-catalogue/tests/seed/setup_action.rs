use super::*;
use kr_plugin_catalogue::{
    Authority, CatalogueResult, Claimed, Effect, ReceiptClaim, ReceiptKey, Transition,
};
use kr_protocol::agent_programs::SetupPrior;
use kr_protocol::catalogue::PluginSetupParams;
use kr_protocol::confirmation::PluginSetupPlan;
use kr_protocol::ids::{ActionId, ActorId, DeviceId, GrantId};
use kr_protocol::receipt::ReceiptState;
use kr_protocol::scalars::Digest256;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Answer {
    digest: Digest256,
    confirmed: bool,
    stand: bool,
    spent: AtomicUsize,
    published: AtomicBool,
    before_verification: Option<std::path::PathBuf>,
    after_package: Option<Box<dyn Fn() + Send + Sync>>,
}

impl Authority for Answer {
    fn prepare_setup(
        &self,
        files: Option<kr_plugin_catalogue::setup::SetupFiles>,
    ) -> CatalogueResult<()> {
        if let Some(files) = files {
            files.check()?;
            if let Some(file) = &self.before_verification {
                std::fs::write(file, b"changed manifest").expect("replace manifest");
            }
        }
        self.check()
    }
    fn check(&self) -> CatalogueResult<()> {
        if self.published.swap(false, Ordering::SeqCst)
            && let Some(change) = &self.after_package
        {
            change();
        }
        Ok(())
    }
    fn commit(
        &self,
        effect: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        if !self.stand && matches!(effect, Effect::Records) {
            return Err(CatalogueError::InvalidArgument {
                detail: "withdrawn".to_owned(),
            });
        }
        commit()?;
        if matches!(effect, Effect::Package(_)) {
            self.published.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
    fn owner_confirmed(&self) -> bool {
        self.confirmed
    }
    fn confirm_setup(&self, digest: Digest256) -> CatalogueResult<()> {
        if !self.confirmed || digest != self.digest {
            return Err(CatalogueError::InvalidArgument {
                detail: "unconfirmed".to_owned(),
            });
        }
        self.spent.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

async fn fixture(prior: SetupPrior) -> (tempfile::TempDir, Catalogue, PluginSetupPlan, ReceiptKey) {
    let home = tempfile::tempdir().expect("directory");
    let generation = Generation::build(home.path(), agent_spec(1)).await;
    let trust = support::tester_trust_of(&generation);
    let bundle = seed_bundle_trusting(&generation, trust.clone());
    let mut catalogue = offline(home.path());
    catalogue.trust_as(trust);
    if prior == SetupPrior::NeverInstalled {
        catalogue.stop_seed_at(Some(SeedPoint::AfterActivation));
    }
    catalogue.seed(&bundle, environment(), budgets()).await;
    let revision = catalogue.admission_revision().expect("revision");
    let candidate = catalogue
        .discovery(environment(), Some(revision))
        .expect("current")
        .candidates
        .pop()
        .expect("eligible");
    assert_eq!(candidate.offer.prior, prior);
    let params = PluginSetupParams {
        environment_id: environment(),
        catalogue_id: "official".to_owned(),
        plugin_id: plugin(),
        version: candidate.version,
        package_digest: candidate.digest,
        prior,
        grant: candidate.offer.grant,
        action_id: ActionId::new(Uuid::from_bytes([1; 16])),
        device_id: DeviceId::new(Uuid::from_bytes([2; 16])),
        grant_id: GrantId::new(Uuid::from_bytes([3; 16])),
    };
    let actor = ActorId::new("device:setup").expect("actor");
    let plan = catalogue
        .setup_plan(
            &params,
            DeviceId::new(Uuid::from_bytes([4; 16])),
            &actor,
            Digest256::from_bytes([5; 32]),
            Digest256::from_bytes([8; 32]),
        )
        .expect("plan");
    let key = ReceiptKey::new(actor.as_str(), params.action_id.to_string());
    let claim = expected(&key);
    assert!(matches!(
        catalogue.claim(&claim, 1).expect("claimed"),
        Claimed::Fresh
    ));
    (home, catalogue, plan, key)
}

fn expected(key: &ReceiptKey) -> ReceiptClaim {
    ReceiptClaim {
        key: key.clone(),
        digest: vec![6; 32],
        method: "plugin.setup".to_owned(),
        method_version: 1,
        deadline_ms: Some(500),
    }
}

fn apply(
    catalogue: &mut Catalogue,
    plan: &PluginSetupPlan,
    key: &ReceiptKey,
    answer: &dyn Authority,
    render: bool,
) -> CatalogueResult<()> {
    let mut settle = |transition: &Transition| {
        assert!(matches!(transition, Transition::Installed(_)));
        if !render {
            return Err(CatalogueError::InvalidArgument {
                detail: "no result".to_owned(),
            });
        }
        Ok(vec![1, 2, 3])
    };
    let mut change = Change::settling(answer, key.clone(), 2, &mut settle);
    catalogue
        .setup_with(
            plan,
            &expected(&ReceiptKey::new(
                plan.actor_id.as_str(),
                plan.params.action_id.to_string(),
            )),
            &mut change,
        )
        .map(|_| ())
}

#[tokio::test]
async fn setup_settles_one_enabled_installation_and_the_exact_receipt() {
    for prior in [SetupPrior::NeverInstalled, SetupPrior::UntouchedSeed] {
        let (_home, mut catalogue, plan, key) = fixture(prior).await;
        let mut answer = Answer {
            digest: plan.action_digest().expect("digest"),
            confirmed: true,
            stand: true,
            spent: AtomicUsize::new(0),
            published: AtomicBool::new(false),
            before_verification: None,
            after_package: None,
        };
        let before = installed(&catalogue);
        let revision = plan.admission_revision.get();
        assert!(
            catalogue
                .setup_with(&plan, &expected(&key), &mut Change::new(&answer))
                .is_err()
        );
        answer.confirmed = false;
        assert!(apply(&mut catalogue, &plan, &key, &answer, true).is_err());
        answer.confirmed = true;
        answer.digest = Digest256::from_bytes([0; 32]);
        assert!(apply(&mut catalogue, &plan, &key, &answer, true).is_err());
        answer.digest = plan.action_digest().expect("digest");
        answer.stand = false;
        assert!(apply(&mut catalogue, &plan, &key, &answer, true).is_err());
        answer.stand = true;
        assert!(apply(&mut catalogue, &plan, &key, &answer, false).is_err());
        assert_eq!(installed(&catalogue), before);
        assert_eq!(catalogue.admission_revision().expect("revision"), revision);
        assert_eq!(
            catalogue
                .receipt(&key)
                .expect("read")
                .expect("receipt")
                .state,
            ReceiptState::Dispatching
        );
        let applied = apply(&mut catalogue, &plan, &key, &answer, true);
        assert!(applied.is_ok(), "{applied:?}");
        let item = installed(&catalogue);
        assert!(item.is_some());
        let item = item.expect("checked");
        assert!(item.enabled);
        assert_eq!(item.package_digest.to_string(), plan.params.package_digest);
        assert_eq!(
            item.grant
                .capabilities()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            plan.params.grant
        );
        assert_eq!(
            catalogue.admission_revision().expect("revision"),
            revision + 1
        );
        let receipt = catalogue.receipt(&key).expect("read").expect("receipt");
        assert_eq!(receipt.state, ReceiptState::Applied);
        assert_eq!(receipt.result, Some(vec![1, 2, 3]));
        assert!(apply(&mut catalogue, &plan, &key, &answer, true).is_err());
        assert_eq!(
            catalogue.admission_revision().expect("revision"),
            revision + 1
        );
        assert_eq!(catalogue.receipt(&key).expect("read"), Some(receipt));
    }
}

#[tokio::test]
async fn setup_refuses_a_different_offer_or_an_intervening_owner_decision() {
    let (_home, mut catalogue, plan, key) = fixture(SetupPrior::UntouchedSeed).await;
    let params = &plan.params;
    for other in [
        PluginSetupParams {
            catalogue_id: "another".to_owned(),
            ..params.clone()
        },
        PluginSetupParams {
            version: "1.0.0".to_owned(),
            ..params.clone()
        },
        PluginSetupParams {
            package_digest: "0".repeat(64),
            ..params.clone()
        },
        PluginSetupParams {
            prior: SetupPrior::NeverInstalled,
            ..params.clone()
        },
        PluginSetupParams {
            grant: vec![],
            ..params.clone()
        },
    ] {
        assert!(
            catalogue
                .setup_plan(
                    &other,
                    plan.host_device_id,
                    &plan.actor_id,
                    plan.pairing_digest,
                    plan.selection_digest
                )
                .is_err()
        );
    }
    let answer = Answer {
        digest: plan.action_digest().expect("digest"),
        confirmed: true,
        stand: true,
        spent: AtomicUsize::new(0),
        published: AtomicBool::new(false),
        before_verification: None,
        after_package: None,
    };
    catalogue
        .set_enabled(environment(), &plugin(), false)
        .await
        .expect("disable");
    catalogue
        .set_enabled(environment(), &plugin(), true)
        .await
        .expect("enable");
    let revision = catalogue.admission_revision().expect("revision");
    assert!(apply(&mut catalogue, &plan, &key, &answer, true).is_err());
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);
    assert!(
        installed(&catalogue)
            .expect("seed")
            .grant
            .capabilities()
            .is_empty()
    );
}

#[tokio::test]
async fn setup_rechecks_the_snapshot_after_staging_before_any_row_changes() {
    let (home, mut catalogue, plan, key) = fixture(SetupPrior::NeverInstalled).await;
    let path = home.path().to_owned();
    let answer = Answer {
        digest: plan.action_digest().expect("digest"),
        confirmed: true,
        stand: true,
        spent: AtomicUsize::new(0),
        published: AtomicBool::new(false),
        before_verification: None,
        after_package: Some(Box::new(move || {
            let old = old_connection(&path);
            assert_eq!(old.execute("UPDATE settings SET value=CAST(value AS INTEGER)+1 WHERE name='admission_revision'",[]).expect("advance revision"),1);
        })),
    };
    assert!(apply(&mut catalogue, &plan, &key, &answer, true).is_err());
    assert_eq!(
        catalogue.admission_revision().expect("revision"),
        plan.admission_revision.get() + 1
    );
    assert!(installed(&catalogue).is_none());
    assert_eq!(
        catalogue
            .receipt(&key)
            .expect("read")
            .expect("receipt")
            .state,
        ReceiptState::Dispatching
    );
}

#[tokio::test]
async fn setup_never_settles_a_replaced_claim() {
    for sql in [
        "UPDATE receipts SET digest=zeroblob(32)",
        "UPDATE receipts SET method_version=2",
    ] {
        let (home, mut catalogue, plan, key) = fixture(SetupPrior::NeverInstalled).await;
        let path = home.path().to_owned();
        let answer = Answer {
            digest: plan.action_digest().expect("digest"),
            confirmed: true,
            stand: true,
            spent: AtomicUsize::new(0),
            published: AtomicBool::new(false),
            before_verification: None,
            after_package: Some(Box::new(move || {
                assert_eq!(old_connection(&path).execute(sql, []).expect("replace"), 1);
            })),
        };
        assert!(matches!(
            apply(&mut catalogue, &plan, &key, &answer, true),
            Err(CatalogueError::InvalidArgument { .. })
        ));
        assert!(installed(&catalogue).is_none());
        assert_eq!(
            catalogue.admission_revision().expect("revision"),
            plan.admission_revision.get()
        );
        let replaced = catalogue.receipt(&key).expect("read").expect("claim");
        assert_ne!(replaced.claim, expected(&key));
        assert_eq!(replaced.state, ReceiptState::Dispatching);
        let recording = kr_plugin_catalogue::Recording::new(&answer);
        let failure = recording.failure(&kr_protocol::error::ProtocolError::new(
            kr_protocol::error::ErrorCode::PermissionDenied,
            "refused",
        ));
        assert!(
            catalogue
                .settle_failure(&expected(&key), &failure, 3)
                .is_err()
        );
        assert_eq!(catalogue.receipt(&key).expect("read"), Some(replaced));
    }
}

#[tokio::test]
async fn setup_checks_the_claim_and_repository_before_spending_or_staging() {
    for wrong in [
        "key",
        "digest",
        "version",
        "deadline",
        "method",
        "state",
        "enrolment",
        "revision",
        "missing",
    ] {
        let (home, mut catalogue, mut plan, mut key) = fixture(SetupPrior::NeverInstalled).await;
        let old = old_connection(home.path());
        match wrong {
            "key" => key = ReceiptKey::new("device:another", plan.params.action_id.to_string()),
            "digest" => assert_eq!(
                old.execute("UPDATE receipts SET digest=zeroblob(32)", [])
                    .expect("digest"),
                1
            ),
            "version" => assert_eq!(
                old.execute("UPDATE receipts SET method_version=2", [])
                    .expect("version"),
                1
            ),
            "deadline" => assert_eq!(
                old.execute("UPDATE receipts SET deadline_ms=501", [])
                    .expect("deadline"),
                1
            ),
            "method" => assert_eq!(
                old.execute("UPDATE receipts SET method='plugin.install'", [])
                    .expect("method"),
                1
            ),
            "state" => assert_eq!(
                old.execute("UPDATE receipts SET state='rejected'", [])
                    .expect("state"),
                1
            ),
            "enrolment" => plan.enrolment.push('0'),
            "revision" => {
                plan.admission_revision =
                    kr_protocol::scalars::U64::new(plan.admission_revision.get() + 1)
            }
            _ => assert_eq!(
                old.execute("DELETE FROM receipts", [])
                    .expect("remove claim"),
                1
            ),
        }
        let answer = Answer {
            digest: plan.action_digest().expect("digest"),
            confirmed: true,
            stand: true,
            spent: AtomicUsize::new(0),
            published: AtomicBool::new(false),
            before_verification: None,
            after_package: None,
        };
        let result = apply(&mut catalogue, &plan, &key, &answer, true);
        assert!(
            matches!(result, Err(CatalogueError::InvalidArgument { .. })),
            "{wrong}: {result:?}"
        );
        assert_eq!(answer.spent.load(Ordering::SeqCst), 0, "{wrong}");
        assert!(installed(&catalogue).is_none());
        let store = catalogue
            .store(&kr_plugin_catalogue::RepositoryId::new("official").expect("id"))
            .expect("store");
        assert!(store.package_trees().expect("trees").is_empty());
        assert!(store.cached_payloads().expect("payloads").is_empty());
    }
}

#[tokio::test]
async fn setup_requires_the_published_bytes_and_a_readable_seed() {
    for (prior, corrupt) in [
        (SetupPrior::NeverInstalled, false),
        (SetupPrior::UntouchedSeed, false),
        (SetupPrior::UntouchedSeed, true),
    ] {
        let (home, mut catalogue, plan, key) = fixture(prior).await;
        let store = catalogue
            .store(&kr_plugin_catalogue::RepositoryId::new("official").expect("repo"))
            .expect("store");
        let digest = plan
            .params
            .package_digest
            .parse::<PayloadDigest>()
            .expect("digest");
        let directory = store.package_dir(digest);
        let moved = home.path().join("moved");
        let manifest = directory.join("plugin.json");
        let displace = move || std::fs::rename(&directory, &moved).expect("move");
        let before = installed(&catalogue);
        let mut answer = Answer {
            digest: plan.action_digest().expect("digest"),
            confirmed: true,
            stand: true,
            spent: AtomicUsize::new(0),
            published: AtomicBool::new(false),
            before_verification: None,
            after_package: None,
        };
        if corrupt {
            answer.before_verification = Some(manifest);
        } else if prior == SetupPrior::UntouchedSeed {
            displace();
        } else {
            answer.after_package = Some(Box::new(displace));
        }
        let result = apply(&mut catalogue, &plan, &key, &answer, true);
        assert!(
            matches!(result, Err(CatalogueError::InvalidArgument { .. })),
            "{prior:?}: {result:?}"
        );
        assert_eq!(
            answer.spent.load(Ordering::SeqCst),
            usize::from(corrupt || prior == SetupPrior::NeverInstalled)
        );
        assert_eq!(
            catalogue.admission_revision().expect("revision"),
            plan.admission_revision.get()
        );
        assert_eq!(installed(&catalogue), before);
        assert_eq!(
            catalogue
                .receipt(&key)
                .expect("read")
                .expect("receipt")
                .state,
            ReceiptState::Dispatching
        );
    }
}

#[tokio::test]
async fn setup_rejects_a_reversed_owner_write_even_at_the_original_revision() {
    let (home, mut catalogue, plan, key) = fixture(SetupPrior::UntouchedSeed).await;
    let revision = plan.admission_revision.get();
    let read = catalogue
        .discovery(environment(), Some(revision))
        .expect("offer");
    assert_eq!(read.candidates.len(), 1);
    let before = installed(&catalogue).expect("seed");
    let writer = old_connection(home.path());
    for enabled in [false, true] {
        assert_eq!(
            writer
                .execute("UPDATE installations SET enabled=?1", [enabled])
                .expect("owner write"),
            1
        );
        assert_eq!(installed(&catalogue).expect("installed").enabled, enabled);
    }
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);
    assert_eq!(installed(&catalogue).as_ref(), Some(&before));
    assert!(
        !catalogue
            .discovery_current(environment(), &read.evidence)
            .expect("recheck")
    );
    assert!(suggestions(&catalogue).is_empty());
    let replanned = catalogue.setup_plan(
        &plan.params,
        plan.host_device_id,
        &plan.actor_id,
        plan.pairing_digest,
        plan.selection_digest,
    );
    assert!(
        matches!(replanned, Err(CatalogueError::InvalidArgument { detail })
        if detail == "the verified setup offer no longer matches this action")
    );
    let answer = Answer {
        digest: plan.action_digest().expect("digest"),
        confirmed: true,
        stand: true,
        spent: AtomicUsize::new(0),
        published: AtomicBool::new(false),
        before_verification: None,
        after_package: None,
    };
    assert!(matches!(apply(&mut catalogue, &plan, &key, &answer, true),
        Err(CatalogueError::InvalidArgument { detail })
        if detail == "the verified setup offer no longer matches this action"));
    assert_eq!(answer.spent.load(Ordering::SeqCst), 0);
    assert_eq!(catalogue.admission_revision().expect("revision"), revision);
    assert_eq!(installed(&catalogue), Some(before));
    assert_eq!(
        catalogue.receipt(&key).expect("read").expect("claim").state,
        ReceiptState::Dispatching
    );
}

#[tokio::test]
async fn damaged_setup_refuses_each_read_before_recovery_and_a_failed_write_cannot_undo_it() {
    const SUBSTITUTE: &str = "DROP TABLE setup_history;
        CREATE TABLE setup_history (env TEXT, plugin TEXT,
        FOREIGN KEY(env,plugin) REFERENCES installations(environment_id,plugin_id) ON DELETE RESTRICT);
        INSERT INTO setup_history SELECT environment_id,plugin_id FROM installations";
    const SUPPRESS: &str = "CREATE TRIGGER extra BEFORE UPDATE ON settings
        WHEN NEW.name GLOB 'setup:decision:*' BEGIN SELECT RAISE(IGNORE); END";
    const BLOCK: &str = "CREATE TRIGGER blocker BEFORE DELETE ON installations
        BEGIN SELECT RAISE(ABORT, 'blocked'); END";
    for damage in [
        "DROP TABLE setup_history",
        "DROP TRIGGER setup_delete",
        "PRAGMA user_version=3",
        SUPPRESS,
        BLOCK,
        SUBSTITUTE,
    ] {
        let (home, mut catalogue, plan, _) = fixture(SetupPrior::UntouchedSeed).await;
        let revision = plan.admission_revision.get();
        let view = catalogue
            .discovery(environment(), Some(revision))
            .expect("control");
        assert_eq!(view.candidates.len(), 1);
        let writer = old_connection(home.path());
        let version = || {
            writer
                .pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
                .expect("version")
        };
        let origin = || {
            writer
                .query_row(
                    "SELECT value FROM settings WHERE name='setup:origin'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .expect("origin")
        };
        let witness = kr_ipc::paths::allocation_path(home.path(), environment());
        let checkpoint = std::fs::read(&witness).expect("checkpoint");
        writer.execute_batch(damage).expect("damage");
        let before = version();
        assert_eq!(origin(), environment().to_string());
        assert!(suggestions(&catalogue).is_empty(), "{damage}");
        assert!(
            !catalogue
                .discovery_current(environment(), &view.evidence)
                .expect("recheck"),
            "{damage}"
        );
        let planned = catalogue.setup_plan(
            &plan.params,
            plan.host_device_id,
            &plan.actor_id,
            plan.pairing_digest,
            plan.selection_digest,
        );
        assert!(
            matches!(planned, Err(CatalogueError::InvalidArgument { .. })),
            "{damage}"
        );
        assert_eq!(
            history(
                &catalogue,
                installed(&catalogue).expect("installation").package_digest
            ),
            None
        );
        assert_eq!(version(), before, "{damage}");
        assert_eq!(std::fs::read(&witness).expect("unchanged"), checkpoint);

        let pin = catalogue.pin_package(
            environment(),
            &plugin(),
            Some(PayloadDigest::of(b"wrong hash")),
        );
        assert!(
            matches!(pin, Err(CatalogueError::InvalidArgument { .. })),
            "{damage}: {pin:?}"
        );
        assert_eq!(origin(), "retired", "{damage}");
        assert!(!witness.exists(), "independent retirement for {damage}");
        assert!(!has_checkpoint(home.path()));
        assert_eq!(recorded_format(home.path()), 4);
        assert!(suggestions(&catalogue).is_empty());
        let removed = catalogue.uninstall(environment(), &plugin());
        assert!(removed.is_ok(), "{damage}: {removed:?}");
        drop(catalogue);
        let reopened = offline(home.path());
        assert!(installed(&reopened).is_none());
        assert_eq!(origin(), "retired");
    }
}

#[tokio::test]
async fn uncertain_checkpoint_rolls_back_setup_and_its_receipt() {
    for prior in [SetupPrior::NeverInstalled, SetupPrior::UntouchedSeed] {
        let (home, mut catalogue, plan, key) = fixture(prior).await;
        let before = installed(&catalogue);
        let receipt = catalogue.receipt(&key).expect("receipt");
        let answer = Answer {
            digest: plan.action_digest().expect("digest"),
            confirmed: true,
            stand: true,
            spent: AtomicUsize::new(0),
            published: AtomicBool::new(false),
            before_verification: None,
            after_package: None,
        };
        let fault = kr_flush::testing::refuse_flushes_of(home.path());
        let error = apply(&mut catalogue, &plan, &key, &answer, true).expect_err("no setup");
        drop(fault);
        assert!(
            matches!(error, CatalogueError::Unreconciled { .. }),
            "{error}"
        );
        assert_eq!(installed(&catalogue), before);
        assert_eq!(
            catalogue.admission_revision().expect("revision"),
            plan.admission_revision.get()
        );
        assert_eq!(catalogue.receipt(&key).expect("receipt"), receipt);
        assert!(suggestions(&catalogue).is_empty());
        assert!(!kr_ipc::paths::allocation_path(home.path(), environment()).exists());
        assert!(!has_checkpoint(home.path()));
    }
}

struct LateAnswer<'a> {
    digest: Digest256,
    witness: &'a std::path::Path,
    before: &'a [u8],
    outcome: &'static str,
    reached: AtomicBool,
}

impl Authority for LateAnswer<'_> {
    fn check(&self) -> CatalogueResult<()> {
        Ok(())
    }

    fn owner_confirmed(&self) -> bool {
        true
    }

    fn confirm_setup(&self, digest: Digest256) -> CatalogueResult<()> {
        assert_eq!(digest, self.digest);
        Ok(())
    }

    fn commit(
        &self,
        effect: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        if !matches!(effect, Effect::Records) {
            return commit();
        }
        assert!(!self.reached.swap(true, Ordering::SeqCst));
        assert_ne!(
            std::fs::read(self.witness).expect("new checkpoint"),
            self.before,
            "the final authority must see the completed rotation"
        );
        match self.outcome {
            "refused" => {}
            "lost" => std::fs::remove_file(self.witness).expect("lose the new marker"),
            "unknown" => {
                return Err(CatalogueError::PublicationUncertain {
                    detail: "authority outcome unknown".to_owned(),
                });
            }
            "after" => commit()?,
            _ => unreachable!(),
        }
        Err(CatalogueError::InvalidArgument {
            detail: "withdrawn".to_owned(),
        })
    }
}

#[tokio::test]
async fn only_a_definite_refusal_keeps_the_rotated_setup_offer() {
    for prior in [SetupPrior::NeverInstalled, SetupPrior::UntouchedSeed] {
        for outcome in ["refused", "lost", "unknown", "after"] {
            let (home, mut catalogue, plan, key) = fixture(prior).await;
            let witness = kr_ipc::paths::allocation_path(home.path(), environment());
            let before = std::fs::read(&witness).expect("initial checkpoint");
            let installation = installed(&catalogue);
            let receipt = catalogue.receipt(&key).expect("before");
            let answer = LateAnswer {
                digest: plan.action_digest().expect("digest"),
                witness: &witness,
                before: &before,
                outcome,
                reached: AtomicBool::new(false),
            };
            let error =
                apply(&mut catalogue, &plan, &key, &answer, true).expect_err("late refusal");
            assert!(
                answer.reached.load(Ordering::SeqCst),
                "{prior:?} {outcome}: {error}"
            );
            assert_eq!(
                matches!(error, CatalogueError::PublicationUncertain { .. }),
                matches!(outcome, "unknown" | "after")
            );
            let now = catalogue.receipt(&key).expect("after");
            if outcome == "after" {
                assert_eq!(now.expect("committed receipt").state, ReceiptState::Applied);
                assert!(
                    installed(&catalogue)
                        .expect("committed installation")
                        .grant
                        .holds(PluginCapability::TerminalInput)
                );
                assert_eq!(
                    catalogue.admission_revision().expect("revision"),
                    plan.admission_revision.get() + 1
                );
            } else {
                assert_eq!(now, receipt, "the setup savepoint includes the receipt");
                assert_eq!(
                    installed(&catalogue),
                    installation,
                    "the setup savepoint includes the grant"
                );
                assert_eq!(
                    catalogue.admission_revision().expect("revision"),
                    plan.admission_revision.get()
                );
            }
            assert_eq!(
                suggestions(&catalogue).len(),
                usize::from(outcome == "refused"),
                "{prior:?} {outcome}"
            );
            if outcome == "lost" {
                assert!(!has_checkpoint(home.path()));
                assert!(!witness.exists());
            }
            drop(catalogue);
            let opened = offline(home.path());
            assert_eq!(
                has_checkpoint(home.path()),
                matches!(outcome, "refused" | "after")
            );
            assert_eq!(
                opened
                    .receipt(&key)
                    .expect("reopen")
                    .expect("receipt")
                    .state,
                if outcome == "after" {
                    ReceiptState::Applied
                } else {
                    ReceiptState::Dispatching
                }
            );
        }
    }
}
