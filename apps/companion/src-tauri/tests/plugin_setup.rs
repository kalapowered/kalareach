//! A device sets up one release through its own session and local owner review.
#![cfg(unix)]

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;

use kr_client::pairing::owner::CeremonyOutcome;
use kr_protocol::rights::ActionRight;
use net_support::worker::Adopted;
use serde_json::json;
use std::time::{Duration, Instant};

use kr_client::transport::SendOutcome;
use kr_protocol::method::Method;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scenario {
    BackgroundSpend,
    BackgroundWaiting,
    CancelSpendRead,
    CancelProofWriter,
    CancelSpendWriter,
    CutSpendWriter,
    PermitSpendWriter,
    LeaseSpendWriter,
    GrantSpendWriter,
    SignOutWriter,
    CancelAtRead,
    Hidden,
    Busy,
    Confirm,
    WritableAncestor,
    InterruptedSeed,
    PendingSeed,
    Decline,
    Cancel,
    NoCeremony,
    LostAsk,
    LostCompletion,
    CancelCompletion,
    SignOutProof,
    LoseLeaseSpend,
    ChangeGrantSpend,
    PreviewRevision,
    LostSpend,
    CancelAsk,
    ReplaceSpend,
    InterruptedSpend,
    ReplacePrompt,
    ForgetPrompt,
    ForgetCommand,
    ChangedAsk,
    MissingProgram,
    ChangedSpend,
    LostWrite,
    RefusedSpend,
}

struct SeedRestart {
    history: Option<kr_plugin_catalogue::db::SetupHistory>,
    grant: kr_plugin_catalogue::InstallationGrant,
    requests: usize,
    launches: usize,
    started: bool,
}

#[derive(Default)]
struct Observed {
    restart: Option<SeedRestart>,
    trusted: bool,
    fresh: serde_json::Value,
    after: serde_json::Value,
    outcome: serde_json::Value,
    sent: usize,
    prompts: usize,
    spends: usize,
    written: Option<(SendOutcome, bool)>,
    off_thread: bool,
    original: Vec<kr_protocol::ids::ActionId>,
    replacement: Vec<kr_protocol::ids::ActionId>,
}

async fn paired(scenario: Scenario) -> Observed {
    let mut observed = Observed::default();
    exercise(scenario, &mut observed).await;
    observed
}

async fn exercise(scenario: Scenario, observed: &mut Observed) {
    let outcome = match scenario {
        Scenario::Decline => CeremonyOutcome::NotConfirmed,
        Scenario::NoCeremony => CeremonyOutcome::Unavailable,
        _ => CeremonyOutcome::Confirmed,
    };
    let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("bundle");
    let trusted = bundle.trust().names_a_root();
    observed.trusted = trusted;
    if let Ok(mode) = std::env::var("KR_SETUP_TRUST") {
        assert_eq!(trusted, mode != "none");
        assert_eq!(bundle.trust().tester().is_some(), mode == "tester");
    }
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let first = net_support::Host::start(&owner).await;
    let restart_before_seed = matches!(scenario, Scenario::InterruptedSeed | Scenario::PendingSeed);
    if restart_before_seed {
        // A restart alone preserves the pending claim. Move its witness only for the loss case.
        let witness = kr_ipc::paths::allocation_path(
            first.environment_paths().state_root(),
            first.environment_id,
        );
        assert!(witness.is_file());
        if scenario == Scenario::InterruptedSeed {
            std::fs::rename(&witness, witness.with_extension("held"))
                .expect("set aside allocation witness");
            assert!(!witness.try_exists().expect("check witness"));
        }
    } else {
        let initial = first.controller().seed_catalogue(&bundle).await;
        if trusted {
            assert!(
                initial.failure.is_none() && initial.enrolled,
                "{}",
                initial.report()
            );
            assert!(
                initial
                    .installed
                    .iter()
                    .any(|id| id.as_str() == "kalareach/codex"),
                "{}",
                initial.report()
            );
        }
    }
    let adopted = Adopted::adopt(first, owner, 1, None, false, None).await;
    let host = &adopted.host;
    let worker = &adopted.workers[0];
    // Each daemon loads its own embedded release, including after adoption.
    let seed = host.controller().seed_catalogue(&bundle).await;
    use kr_ipc::testing::PrivateTempDir;
    use std::os::unix::fs::PermissionsExt;
    let private = PrivateTempDir::create_in(&std::env::home_dir().expect("home directory"));
    let root = net_support::program_root(host, &private);
    let ancestor = PrivateTempDir::create_in(private.path());
    let programs = PrivateTempDir::create_in(ancestor.path());
    let marker = programs.path().join("started");
    kr_ipc::testing::place_script(
        &programs.path().join("codex"),
        "#!/bin/sh\ntouch \"$(dirname \"$0\")/started\"\n",
    );
    let check = || {
        kr_client::writers::check(
            &programs.path().join("codex"),
            root,
            kr_ipc::paths::current_uid(),
            cfg!(target_os = "macos").then_some(kr_client::writers::ADMIN_GROUP),
        )
    };
    check().expect("the executable and every ancestor must pass the host writer check");
    host.controller()
        .catalogue()
        .search_path()
        .report_at(&[programs.path().display().to_string()], Instant::now())
        .expect("search path");
    let ceremony = support::ScriptedCeremony::new();
    ceremony.answer_with(outcome);
    let control = std::sync::Arc::new(support::LinkControl::default());
    if scenario == Scenario::Busy {
        use kr_pairing::platform::{PairingClock, TestClock};
        let clock = std::sync::Arc::new(TestClock::new());
        clock.advance(kr_ipc::now_ms().get().saturating_sub(clock.wall_clock_ms()));
        control.setup_clock.set(clock).expect("clock");
    }
    use kr_client::services::account::AccountStatus;
    let (account, status) = tokio::sync::watch::channel(AccountStatus::SignedIn {
        email: None,
        name: None,
        scopes: Vec::new(),
        generation: "first".into(),
    });
    if matches!(
        scenario,
        Scenario::SignOutProof
            | Scenario::LoseLeaseSpend
            | Scenario::LeaseSpendWriter
            | Scenario::SignOutWriter
    ) {
        assert!(control.account.set(status).is_ok());
    }
    let phone = support::controlled_with_ceremony(host, &control, ceremony.clone());
    support::pair(
        &phone,
        host,
        &adopted.owner,
        &[ActionRight::HostManage, ActionRight::SessionView],
    )
    .await;
    let page = &phone.companion;
    support::connected(page).await;
    let opening = "plugin-setup";
    let session = worker.session_id;
    let opened = page
        .call(
            "session_open",
            json!({"sessionId":session,"opening":opening,"grantId":null}),
        )
        .expect("open");
    assert_eq!(opened["via"], "pairing");
    let list = || {
        page.call(
            "setup_list",
            json!({"request":{"session_id":session,"opening":opening}}),
        )
    };
    if trusted {
        assert!(seed.failure.is_none(), "{}", seed.report());
        assert!(
            page.call(
                "setup_list",
                json!({"request":{"session_id":session,"opening":null}})
            )
            .is_err()
        );
        assert!(
            page.call(
                "setup_list",
                json!({"request":{"session_id":session,"opening":"stale"}})
            )
            .is_err()
        );
        if restart_before_seed {
            assert!(seed.enrolled, "{}", seed.report());
            observed.fresh = list().expect("first visit after restart");
            {
                let catalogue = host.controller().catalogue().catalogue().lock().await;
                let installed = catalogue.installations().expect("seeded packages");
                let codex = installed
                    .iter()
                    .find(|item| item.plugin_id.as_str() == "kalareach/codex")
                    .expect("seeded Codex");
                observed.restart = Some(SeedRestart {
                    history: catalogue
                        .setup_history(
                            host.environment_id,
                            &codex.plugin_id,
                            &codex.enrolment,
                            codex.package_digest,
                        )
                        .expect("creation history"),
                    grant: codex.grant.clone(),
                    requests: control.sent(Method::OwnerConfirmationRequest),
                    launches: worker.launches_received(),
                    started: marker.exists(),
                });
            }
            observed.sent = control.sent(Method::OwnerConfirmationComplete);
            observed.spends = control.sent(Method::PluginSetup);
            observed.prompts = ceremony.asked().len();
            drop(phone);
            adopted.stop().await;
            return;
        }
        if scenario == Scenario::WritableAncestor {
            let permissions = |mode| {
                std::fs::set_permissions(ancestor.path(), std::fs::Permissions::from_mode(mode))
                    .expect("ancestor permissions")
            };
            permissions(0o702);
            assert!(check().is_err());
            assert_eq!(list().expect("untrusted path")["rows"], json!([]));
            permissions(0o700);
            check().expect("trusted again");
            assert_eq!(
                list().expect("private path")["rows"][0]["status"],
                "available"
            );
            if root == private.path() {
                let uid = kr_ipc::paths::current_uid();
                assert_ne!(uid, 0);
                assert!(kr_client::writers::check(ancestor.path(), root, 0, None).is_err());
                let alias = private.path().join("alias");
                std::os::unix::fs::symlink(programs.path(), &alias).expect("program alias");
                host.controller()
                    .catalogue()
                    .search_path()
                    .report_at(&[alias.display().to_string()], Instant::now())
                    .expect("alias search path");
                assert_eq!(list().expect("indirect path")["rows"], json!([]));
            }
            assert!(ceremony.asked().is_empty());
            assert_eq!(worker.launches_received(), 0);
            assert!(!marker.exists());
            drop(phone);
            adopted.stop().await;
            return;
        }
        let old = list().expect("first visit");
        let new = list().expect("fresh visit");
        assert_eq!(new["rows"].as_array().expect("rows").len(), 1, "{new}");
        assert_eq!(new["rows"][0]["status"], "available");
        assert_eq!(
            new["rows"][0].get("previous"),
            Some(&serde_json::Value::Null)
        );
        let reference = &new["rows"][0]["reference"];
        let ask = json!({"request":{"reference":reference}});
        assert_ne!(old["rows"][0]["reference"], *reference);
        assert!(
            page.call(
                "setup_ask",
                json!({"request":{"reference":old["rows"][0]["reference"]}})
            )
            .is_err()
        );
        assert!(
            page.call(
                "setup_ask",
                json!({"request":{"reference":reference,"grant":[]}})
            )
            .is_err()
        );
        let before = control.sent(Method::HostAgentProgramsList);
        assert_eq!(before, 2);
        page.call("setup_cancel", json!({"request":{"visit":old["visit"]}}))
            .expect("late cancel");
        let remove_winner = || {
            host.controller()
                .catalogue()
                .search_path()
                .report_at(&[], Instant::now())
                .expect("empty search path");
        };
        if scenario == Scenario::MissingProgram {
            // The page's list names the agents whose program the host looked for and did not find. Other
            // bundled agents have no program on this path either, so the case reads for Codex alone.
            let names_codex = |listed: &serde_json::Value| {
                listed["not_found"]
                    .as_array()
                    .expect("the agents not found")
                    .iter()
                    .any(|id| id.as_str() == Some("kalareach/codex"))
            };
            assert!(
                !names_codex(&new),
                "a program that stands is not named: {new}"
            );
            remove_winner();
            let gone = list().expect("visit after the program went");
            assert!(
                names_codex(&gone),
                "a program that is gone is named: {gone}"
            );
            assert_eq!(control.sent(Method::HostAgentProgramsList), before + 1);
            assert_eq!(control.sent(Method::OwnerConfirmationRequest), 0);
            assert!(ceremony.asked().is_empty());
            assert!(!marker.exists());
            assert_eq!(worker.launches_received(), 0);
            drop(phone);
            adopted.stop().await;
            return;
        }
        if scenario == Scenario::ChangedAsk {
            remove_winner();
            assert!(page.call("setup_ask", ask).is_err());
            assert_eq!(control.sent(Method::OwnerConfirmationRequest), 0);
            assert_eq!(control.sent(Method::HostAgentProgramsList), before + 1);
            drop(phone);
            adopted.stop().await;
            return;
        }
        if scenario == Scenario::CancelAsk {
            control.hold_next_request(Method::OwnerConfirmationRequest);
            let queued = page.start_call("setup_ask", ask);
            control.until_request_held().await;
            page.call("setup_cancel", json!({"request":{"visit":new["visit"]}}))
                .expect("cancel");
            control.release_request();
            assert!(queued.await.expect("ask").is_err());
            assert_eq!(control.sent(Method::OwnerConfirmationRequest), 0);
            assert_eq!(
                list().expect("new decision")["rows"][0]["status"],
                "available"
            );
            drop(phone);
            adopted.stop().await;
            return;
        }
        if scenario == Scenario::LostAsk {
            control.garble_the_answer_to(Some(Method::OwnerConfirmationRequest));
            assert!(page.call("setup_ask", ask.clone()).is_err());
            control.garble_the_answer_to(None);
            let reads = control.sent(Method::ActionRead);
            assert_eq!(
                list().expect("read lost ask")["rows"][0]["status"],
                "pending"
            );
            assert_eq!(control.sent(Method::ActionRead), reads);
            assert_eq!(control.sent(Method::OwnerConfirmationRequest), 1);
            assert!(page.call("setup_finish", ask).is_err());
            assert_eq!(control.sent(Method::PluginSetup), 0);
            drop(phone);
            adopted.stop().await;
            return;
        }
        let view = page.call("setup_ask", ask.clone()).expect("one request");
        if matches!(scenario, Scenario::Hidden | Scenario::Busy) {
            use std::sync::atomic::Ordering;
            page.call("setup_cancel", json!({"request":{"visit":new["visit"]}}))
                .expect("cancel");
            control.hide_setup.store(true, Ordering::Release);
            control
                .setup_busy
                .store(scenario == Scenario::Busy, Ordering::Release);
            let hidden = list().expect("filtered");
            let next = &hidden["rows"][0];
            assert_eq!(next["status"], "available");
            assert!(
                page.call(
                    "setup_ask",
                    json!({"request":{"reference":next["reference"]}})
                )
                .is_err()
            );
            assert_eq!(control.sent(Method::OwnerConfirmationRequest), 2);
            assert!(ceremony.asked().is_empty());
            assert_eq!(control.sent(Method::PluginSetup), 0);
            observed.fresh = list().expect("after refusal");
            if let Some(clock) = control.setup_clock.get() {
                clock.advance(121_000);
                host.controller()
                    .owner_authority()
                    .pass(Duration::from_secs(121));
                observed.after = list().expect("expired");
            }
            drop(phone);
            adopted.stop().await;
            return;
        }
        let grant = page
            .device()
            .read_owner_hosts()
            .expect("owner records")
            .pop()
            .expect("owner")
            .grant_id;
        assert_eq!(
            control.last_grant(Method::OwnerConfirmationRequest),
            Some(grant)
        );
        assert_eq!(control.sent(Method::HostAgentProgramsList), before + 1);
        assert_eq!(control.sent(Method::OwnerConfirmationRequest), 1);
        assert!(page.call("owner_confirmation_review", ask.clone()).is_err());
        assert!(page.call("setup_ask", ask.clone()).is_err());
        assert_eq!(view["requests"].as_array().expect("requests").len(), 1);
        assert_eq!(view["requests"][0]["checkable"], true);
        assert!(page.call("setup_finish", ask.clone()).is_err());
        let review = json!({"request":{"reference":view["requests"][0]["reference"]}});
        assert!(
            page.call(
                "setup_finish",
                json!({"request":{"reference":reference,"proof":"forged"}})
            )
            .is_err()
        );
        assert!(page.call("setup_finish", review.clone()).is_err());
        let completions = control.sent(Method::OwnerConfirmationComplete);
        if scenario == Scenario::BackgroundWaiting {
            use tauri::Manager;
            let state = page.app.state::<companion_tauri::AppState>();
            let released = state.setup_release().expect("waiting");
            let caller = std::thread::current().id();
            state.background();
            observed.off_thread = tokio::time::timeout(support::WATCHDOG, released)
                .await
                .expect("release deadline")
                .expect("released reservation")
                != caller;
            let _ = page.call("owner_confirmation_review", review);
            observed.prompts = ceremony.asked().len();
            observed.sent = control.sent(Method::OwnerConfirmationComplete) - completions;
            drop(phone);
            adopted.stop().await;
            return;
        }
        if matches!(
            scenario,
            Scenario::CancelProofWriter | Scenario::SignOutWriter
        ) {
            let held = support::WriterHold::install(&control, Method::OwnerConfirmationComplete, 2);
            let queued = page.start_call("owner_confirmation_review", review);
            held.reached().await;
            if scenario == Scenario::SignOutWriter {
                account.send_replace(AccountStatus::SignedOut);
            } else {
                page.call("setup_cancel", json!({"request":{"visit":new["visit"]}}))
                    .expect("cancel");
            }
            held.release();
            observed.outcome = queued.await.expect("review").unwrap_or_default();
            observed.written = *held.written.lock().expect("writer");
            observed.prompts = ceremony.asked().len();
            observed.sent = control.sent(Method::OwnerConfirmationComplete) - completions;
            observed.spends = control.sent(Method::PluginSetup);
            drop(phone);
            adopted.stop().await;
            return;
        }
        if scenario == Scenario::CancelAtRead {
            use tauri::Manager;
            let state = page.app.state::<companion_tauri::AppState>();
            let mut held = state.hold_setup_read();
            let queued = page.start_call("owner_confirmation_review", review.clone());
            held.reached().await;
            page.call("setup_cancel", json!({"request":{"visit":new["visit"]}}))
                .expect("cancel");
            held.release();
            observed.outcome = queued.await.expect("review").unwrap_or_default();
            observed.sent = control.sent(Method::OwnerConfirmationComplete) - completions;
            observed.prompts = ceremony.asked().len();
            observed.spends = control.sent(Method::PluginSetup);
            drop(phone);
            adopted.stop().await;
            return;
        }
        if matches!(
            scenario,
            Scenario::CancelCompletion | Scenario::SignOutProof
        ) {
            control.hold_next_request(Method::OwnerConfirmationComplete);
            let queued = page.start_call("owner_confirmation_review", review.clone());
            control.until_request_held().await;
            if scenario == Scenario::SignOutProof {
                account.send_replace(AccountStatus::SignedOut);
            } else {
                page.call("setup_cancel", json!({"request":{"visit":new["visit"]}}))
                    .expect("cancel");
            }
            control.release_request();
            let reply = queued.await.expect("review");
            observed.outcome = reply.unwrap_or_default();
            observed.sent = control.sent(Method::OwnerConfirmationComplete) - completions;
            assert_eq!(ceremony.asked().len(), 1);
            if observed.sent == 0 {
                assert!(page.call("owner_confirmation_review", review).is_err());
                assert!(page.call("setup_finish", ask).is_err());
            }
            assert_eq!(control.sent(Method::PluginSetup), 0);
            drop(phone);
            adopted.stop().await;
            return;
        }
        if scenario == Scenario::LostCompletion {
            control.lose_the_answer_to(Some(Method::OwnerConfirmationComplete));
        }
        if matches!(
            scenario,
            Scenario::Cancel
                | Scenario::ReplacePrompt
                | Scenario::ForgetPrompt
                | Scenario::ForgetCommand
        ) {
            ceremony.hold();
            let prompt = page.start_call("owner_confirmation_review", review.clone());
            ceremony.until_asked(1).await;
            assert!(page.call("owner_confirmation_review", review).is_err());
            match scenario {
                Scenario::ReplacePrompt => {
                    list().expect("replace");
                }
                Scenario::ForgetPrompt | Scenario::ForgetCommand => {
                    let device = page.device();
                    let owner = device
                        .read_owner_hosts()
                        .expect("owner records")
                        .pop()
                        .expect("owner");
                    assert_eq!(
                        device
                            .host_in_use()
                            .expect("choice")
                            .expect("host")
                            .host_device_id,
                        owner.host_device_id
                    );
                    if scenario == Scenario::ForgetCommand {
                        let reference = companion_tauri::device::hosts::reference_of(&owner);
                        page.call_within(
                            "hosts_forget",
                            json!({ "reference": reference }),
                            support::WATCHDOG,
                        )
                        .await
                        .expect("forget");
                        assert!(device.host_in_use().expect("choice").is_none());
                    } else {
                        // Change the records alone so ending the visit cannot mask a stale proof.
                        device
                            .pairing()
                            .hosts
                            .forget(owner.host_device_id)
                            .expect("remove record");
                    }
                    assert!(device.read_owner_hosts().expect("owner records").is_empty());
                }
                _ => {
                    page.call("setup_cancel", json!({"request":{"visit":new["visit"]}}))
                        .expect("cancel");
                }
            }
            ceremony.release();
            let reply = prompt.await.expect("finished");
            assert!(reply.is_err() || reply.expect("answer") == "cannot_check");
            assert_eq!(control.sent(Method::OwnerConfirmationComplete), completions);
            assert!(page.call("setup_finish", ask).is_err());
            assert_eq!(control.sent(Method::PluginSetup), 0);
            drop(phone);
            adopted.stop().await;
            return;
        }
        let answer = page
            .call("owner_confirmation_review", review.clone())
            .expect("review");
        assert_eq!(ceremony.asked().len(), 1);
        assert!(
            page.call("owner_confirmation_review", review.clone())
                .is_err()
        );
        if scenario == Scenario::LostCompletion {
            control
                .until_the_host_answers(1, Method::OwnerConfirmationComplete)
                .await;
            assert_eq!(answer, "unknown");
            assert_eq!(
                control.sent(Method::OwnerConfirmationComplete),
                completions + 1
            );
            assert!(page.call("setup_finish", ask).is_err());
            assert_eq!(control.sent(Method::PluginSetup), 0);
            assert!(!marker.exists());
            drop(phone);
            adopted.stop().await;
            return;
        }
        if outcome == CeremonyOutcome::Confirmed {
            assert_eq!(answer, "confirmed");
            assert!(
                page.call("setup_finish", json!({"request":{"reference":"wrong"}}))
                    .is_err()
            );
            assert!(
                page.call(
                    "setup_finish",
                    json!({"request":{"reference":reference,"action_id":"forged"}})
                )
                .is_err()
            );
            assert_eq!(
                control.sent(Method::OwnerConfirmationComplete),
                completions + 1
            );
            if scenario == Scenario::CancelSpendRead {
                use tauri::Manager;
                let state = page.app.state::<companion_tauri::AppState>();
                let mut held = state.hold_setup_read();
                let queued = page.start_call("setup_finish", ask);
                tokio::time::timeout(support::WATCHDOG, held.reached())
                    .await
                    .expect("spend guard");
                page.call("setup_cancel", json!({"request":{"visit":new["visit"]}}))
                    .expect("cancel");
                held.release();
                observed.outcome = queued.await.expect("finish").unwrap_or_default();
                observed.sent = control.sent(Method::PluginSetup);
                observed.after = list().expect("after cancellation");
                drop(phone);
                adopted.stop().await;
                return;
            }
            if matches!(
                scenario,
                Scenario::CancelSpendWriter
                    | Scenario::CutSpendWriter
                    | Scenario::PermitSpendWriter
                    | Scenario::LeaseSpendWriter
                    | Scenario::GrantSpendWriter
            ) {
                let admission = if scenario == Scenario::CutSpendWriter {
                    3
                } else {
                    2
                };
                let held = support::WriterHold::install(&control, Method::PluginSetup, admission);
                let queued = page.start_call("setup_finish", ask);
                held.reached().await;
                if scenario == Scenario::LeaseSpendWriter {
                    control
                        .lease_lost
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                } else if scenario == Scenario::GrantSpendWriter {
                    let device = page.device();
                    let mut paired = device
                        .read_owner_hosts()
                        .expect("owner records")
                        .pop()
                        .expect("pairing");
                    paired.grant_id = kr_protocol::ids::GrantId::new(kr_ipc::new_uuid());
                    device
                        .pairing()
                        .hosts
                        .record(paired)
                        .expect("replace grant");
                } else if scenario != Scenario::PermitSpendWriter {
                    use tauri::Manager;
                    page.app.state::<companion_tauri::AppState>().background();
                }
                held.release();
                observed.outcome = queued.await.expect("finish").unwrap_or_default();
                observed.written = *held.written.lock().expect("writer");
                observed.sent = control.sent(Method::PluginSetup);
                observed.prompts = ceremony.asked().len();
                drop(phone);
                adopted.stop().await;
                return;
            }
            if scenario == Scenario::ChangedSpend {
                remove_winner();
                assert_eq!(
                    page.call("setup_finish", ask).expect("no winner"),
                    "not_sent"
                );
                assert_eq!(control.sent(Method::PluginSetup), 0);
                assert_eq!(control.sent(Method::HostAgentProgramsList), before + 2);
                drop(phone);
                adopted.stop().await;
                return;
            }
            if matches!(
                scenario,
                Scenario::ChangeGrantSpend | Scenario::LoseLeaseSpend | Scenario::BackgroundSpend
            ) {
                control.hold_next_request(Method::PluginSetup);
                let queued = page.start_call("setup_finish", ask);
                control.until_request_held().await;
                if scenario == Scenario::BackgroundSpend {
                    use tauri::Manager;
                    page.app.state::<companion_tauri::AppState>().background();
                } else if scenario == Scenario::ChangeGrantSpend {
                    let device = page.device();
                    let mut paired = device
                        .read_owner_hosts()
                        .expect("owner records")
                        .pop()
                        .expect("pairing");
                    paired.grant_id = kr_protocol::ids::GrantId::new(kr_ipc::new_uuid());
                    device
                        .pairing()
                        .hosts
                        .record(paired)
                        .expect("replace grant");
                } else {
                    control
                        .lease_lost
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                control.release_request();
                observed.outcome = queued.await.expect("finish").unwrap_or_default();
                observed.sent = control.sent(Method::PluginSetup);
                if scenario == Scenario::BackgroundSpend {
                    observed.after = list().expect("after suspension");
                }
                drop(phone);
                adopted.stop().await;
                return;
            }
            if scenario == Scenario::PreviewRevision {
                let device = page.device();
                let owner = device
                    .read_owner_hosts()
                    .expect("owner records")
                    .pop()
                    .expect("pairing");
                device
                    .pairing()
                    .hosts
                    .raise_revision(
                        owner.host_device_id,
                        owner.device_id,
                        kr_protocol::ids::DeviceKeyRevision::new(2),
                    )
                    .expect("preview revision");
            }
            if scenario == Scenario::InterruptedSpend {
                // Capture exactly the bytes a process crash at the writer leaves behind.
                control.hold_next_request(Method::PluginSetup);
                let queued = page.start_call("setup_finish", ask.clone());
                control.until_request_held().await;
                let store = kr_client::attempt::AttemptStore::open(
                    phone
                        .data
                        .path()
                        .join("kept-attempts")
                        .join(host.environment_id.to_string()),
                )
                .expect("store");
                let interrupted = store.setup_journal(None).expect("dispatch record");
                page.call("setup_cancel", json!({"request":{"visit":new["visit"]}}))
                    .expect("stop");
                control.release_request();
                assert_eq!(queued.await.expect("writer").expect("withheld"), "not_sent");
                assert_eq!(control.sent(Method::PluginSetup), 0);
                use tauri::Manager;
                let first_actions = control.sent_actions(Method::OwnerConfirmationRequest);
                observed.original = control.setup_spends.lock().expect("original").clone();
                assert_eq!(first_actions.len(), 1);
                control.unreachable(true);
                page.call(
                    "session_leave",
                    json!({"sessionId":session,"opening":opening}),
                )
                .expect("leave original session");
                let (_, _, link, _) = page
                    .app
                    .state::<companion_tauri::AppState>()
                    .paired_snapshot()
                    .expect("original connection");
                link.close();
                drop(phone.companion);
                let control = std::sync::Arc::new(support::LinkControl::default());
                let clean = store.setup_journal(None).expect("after cancellation");
                assert_ne!(interrupted, clean);
                store
                    .setup_journal(Some((&clean, &interrupted)))
                    .expect("restore crash image");
                let mut parts = support::parts(phone.secrets.clone(), phone.room.clone());
                support::govern(&mut parts, &control);
                let restarted = support::Companion::start(
                    phone.data.path(),
                    parts,
                    ceremony.clone(),
                    phone.paste.clone(),
                );
                support::took_up(restarted.app.handle()).await;
                support::connected(&restarted).await;
                restarted
                    .call(
                        "session_open",
                        json!({"sessionId":session,"opening":opening,"grantId":null}),
                    )
                    .expect("open again");
                let read = || {
                    restarted
                        .call(
                            "setup_list",
                            json!({"request":{"session_id":session,"opening":opening}}),
                        )
                        .expect("reconcile")
                };
                let held = read();
                assert_eq!(held["rows"][0]["status"], "unknown");
                assert!(held["rows"][0]["reference"].is_null());
                assert!(restarted.call("setup_finish", ask).is_err());
                assert_eq!(control.sent(Method::PluginSetup), 0);
                host.controller()
                    .owner_authority()
                    .pass(Duration::from_secs(121));
                let fresh = read();
                let row = &fresh["rows"][0];
                assert_eq!(row["status"], "available", "{fresh}");
                observed.fresh = row.clone();
                assert_eq!(row["previous_attempt"], new["rows"][0]["attempt"]);
                assert!(row["previous"].is_null());
                assert_ne!(row["reference"], *reference);
                let next = json!({"request":{"reference":row["reference"]}});
                let view = restarted
                    .call("setup_ask", next.clone())
                    .expect("fresh challenge");
                let second = &view["requests"][0]["reference"];
                assert_ne!(*second, review["request"]["reference"]);
                assert!(restarted.call("setup_finish", next.clone()).is_err());
                assert_eq!(
                    restarted
                        .call(
                            "owner_confirmation_review",
                            json!({"request":{"reference":second}})
                        )
                        .expect("new consent"),
                    "confirmed"
                );
                assert_eq!(
                    restarted
                        .call("setup_finish", next.clone())
                        .expect("fresh spend"),
                    "completed"
                );
                assert!(restarted.call("setup_finish", next).is_err());
                let finished = read();
                assert_eq!(finished["rows"][0]["status"], "completed");
                observed.after = finished["rows"][0].clone();
                observed.replacement = control.setup_spends.lock().expect("replacement").clone();
                assert_eq!(ceremony.asked().len(), 2);
                let requests = control.sent_actions(Method::OwnerConfirmationRequest);
                assert_eq!(requests.len(), 1);
                assert_ne!(requests[0], first_actions[0]);
                assert_eq!(control.sent(Method::PluginSetup), 1);
                assert_eq!(control.last_grant(Method::PluginSetup), Some(grant));
                assert_eq!(control.sent(Method::OwnerConfirmationComplete), 1);
                assert!(!marker.exists());
                drop(restarted);
                adopted.stop().await;
                return;
            }
            if matches!(scenario, Scenario::ReplaceSpend | Scenario::RefusedSpend) {
                control.hold_next_request(Method::PluginSetup);
                let queued = page.start_call("setup_finish", ask);
                control.until_request_held().await;
                if scenario == Scenario::ReplaceSpend {
                    assert_eq!(list().expect("replace")["rows"][0]["status"], "unknown");
                } else {
                    remove_winner();
                }
                control.release_request();
                let outcome = queued.await.expect("finish");
                if scenario == Scenario::ReplaceSpend {
                    assert_eq!(outcome.expect("withheld"), "not_sent");
                    assert_eq!(control.sent(Method::PluginSetup), 0);
                } else {
                    assert_eq!(outcome.expect("host refused"), "refused");
                    assert_eq!(control.sent(Method::PluginSetup), 1);
                    host.controller()
                        .catalogue()
                        .search_path()
                        .report_at(&[programs.path().display().to_string()], Instant::now())
                        .expect("restore offer");
                }
                let pending = list().expect("old challenge");
                assert_eq!(pending["rows"][0]["status"], "pending");
                assert!(pending["rows"][0]["reference"].is_null());
                host.controller()
                    .owner_authority()
                    .pass(Duration::from_secs(121));
                let next = list().expect("new decision");
                assert_eq!(next["rows"][0]["status"], "available");
                assert_eq!(
                    next["rows"][0]["previous"],
                    if scenario == Scenario::RefusedSpend {
                        json!("refused")
                    } else {
                        json!(null)
                    }
                );
                if scenario == Scenario::RefusedSpend {
                    let second = &next["rows"][0];
                    assert_eq!(second["previous_attempt"], new["rows"][0]["attempt"]);
                    let again = json!({"request":{"reference":second["reference"]}});
                    let review = page
                        .call("setup_ask", again.clone())
                        .expect("new challenge");
                    let consent =
                        json!({"request":{"reference":review["requests"][0]["reference"]}});
                    assert_eq!(
                        page.call("owner_confirmation_review", consent)
                            .expect("confirm"),
                        "confirmed"
                    );
                    control.hold_next_request(Method::PluginSetup);
                    let queued = page.start_call("setup_finish", again);
                    control.until_request_held().await;
                    remove_winner();
                    control.release_request();
                    assert_eq!(
                        queued.await.expect("finish").expect("second refusal"),
                        "refused"
                    );
                    host.controller()
                        .catalogue()
                        .search_path()
                        .report_at(&[programs.path().display().to_string()], Instant::now())
                        .expect("restore offer");
                    observed.fresh = second.clone();
                    observed.after = list().expect("both refusals")["rows"][0].clone();
                    assert_eq!(ceremony.asked().len(), 2);
                    assert_eq!(control.sent(Method::PluginSetup), 2);
                }
                assert!(!marker.exists());
                drop(phone);
                adopted.stop().await;
                return;
            }
            if scenario == Scenario::LostWrite {
                control.lose_the_answer_to(Some(Method::PluginSetup));
                assert_eq!(
                    page.call("setup_finish", ask).expect("uncertain"),
                    "unknown"
                );
                control.until_the_host_answers(1, Method::PluginSetup).await;
                assert_eq!(
                    list().expect("read receipt")["rows"][0]["status"],
                    "completed"
                );
                assert_eq!(control.sent(Method::PluginSetup), 1);
                drop(phone);
                adopted.stop().await;
                return;
            }
            let lost = scenario == Scenario::LostSpend;
            if lost {
                control.garble_the_answer_to(Some(Method::PluginSetup));
            }
            let reads = control.sent(Method::ActionRead);
            assert_eq!(
                page.call("setup_finish", ask.clone()).expect("spend"),
                if lost { "unknown" } else { "completed" }
            );
            control.garble_the_answer_to(None);
            assert_eq!(control.sent(Method::HostAgentProgramsList), before + 2);
            assert_eq!(control.sent(Method::PluginSetup), 1);
            assert_eq!(control.last_grant(Method::PluginSetup), Some(grant));
            assert_ne!(
                control.sent_actions(Method::PluginSetup),
                control.sent_actions(Method::OwnerConfirmationRequest)
            );
            let after = list().expect("read after setup");
            assert_eq!(after["rows"][0]["status"], "completed");
            assert_eq!(after["rows"][0]["previous"], "completed");
            assert!(after["rows"][0]["reference"].is_null());
            assert_eq!(control.sent(Method::ActionRead), reads + usize::from(lost));
            assert_eq!(control.sent(Method::PluginSetup), 1);
        } else {
            assert_eq!(
                answer,
                if scenario == Scenario::NoCeremony {
                    "no_ceremony"
                } else {
                    "not_confirmed"
                }
            );
            assert_eq!(control.sent(Method::OwnerConfirmationComplete), completions);
            assert_eq!(control.sent(Method::PluginSetup), 0);
            assert!(page.call("setup_finish", ask.clone()).is_err());
            assert_eq!(control.sent(Method::HostAgentProgramsList), before + 1);
            assert_eq!(
                page.call("owner_confirmations", json!({}))
                    .expect("general")["requests"],
                json!([])
            );
            let waiting = list().expect("unanswered challenge");
            assert_eq!(waiting["rows"][0]["status"], "pending");
            observed.fresh = waiting["rows"][0].clone();
            host.controller()
                .owner_authority()
                .pass(Duration::from_secs(121));
            assert_eq!(
                list().expect("new decision")["rows"][0]["status"],
                "available"
            );
            page.call("setup_cancel", json!({"request":{"visit":new["visit"]}}))
                .expect("cancel");
        }
        assert!(page.call("setup_finish", ask).is_err());
    } else {
        assert!(list().is_err());
        assert!(ceremony.asked().is_empty());
    }
    assert!(!marker.exists());
    assert_eq!(worker.launches_received(), 0);
    drop(phone);
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_local_answer_spends_one_setup_without_a_launch() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::Confirm))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_declined_setup_cannot_be_spent() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::Decline))
        .await
        .expect("bounded decline");
    if seen.trusted {
        assert!(seen.fresh["reference"].is_null());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn setup_needs_a_local_ceremony() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::NoCeremony))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert!(seen.fresh["reference"].is_null());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cancellation_during_the_prompt_prevents_a_signature() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::Cancel))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_challenge_stays_pending_without_receipt_lookup() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::LostAsk))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_setup_result_is_read_without_a_second_write() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::LostSpend))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cancelling_a_queued_ask_sends_nothing() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::CancelAsk))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn replacing_a_visit_with_a_queued_spend_sends_nothing() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::ReplaceSpend))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn replacing_a_visit_during_presence_prevents_a_signature() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::ReplacePrompt))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn forgetting_the_pairing_during_presence_prevents_a_signature() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::ForgetPrompt))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn forgetting_through_the_page_during_presence_prevents_a_signature() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::ForgetCommand))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_missing_program_stops_the_challenge() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::ChangedAsk))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_missing_program_is_named_to_the_page() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::MissingProgram))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_missing_program_stops_the_spend() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::ChangedSpend))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_uncertain_write_needs_an_exact_receipt() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::LostWrite))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_definite_host_refusal_allows_a_fresh_decision() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::RefusedSpend))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.after["previous"], "refused");
        assert_eq!(seen.after["previous_attempt"], seen.fresh["attempt"]);
        assert_ne!(
            seen.after["previous_attempt"],
            seen.fresh["previous_attempt"]
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cancelling_a_queued_completion_withholds_the_signature() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::CancelCompletion))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.outcome, "cannot_check");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_completion_does_not_authorise_setup() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::LostCompletion))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_writable_ancestor_withholds_the_setup_offer() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::WritableAncestor))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restart_before_the_first_seed_lacks_creation_evidence() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::InterruptedSeed))
        .await
        .expect("bounded setup");
    if seen.trusted {
        let restart = seen.restart.expect("restart observations");
        assert_eq!(seen.fresh["rows"], json!([]));
        assert_eq!(restart.history, None);
        assert_eq!(
            restart.grant,
            kr_plugin_catalogue::InstallationGrant::none()
        );
        assert_eq!(restart.requests, 0);
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.spends, 0);
        assert_eq!(seen.prompts, 0);
        assert_eq!(restart.launches, 0);
        assert!(!restart.started);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restart_with_a_matching_pending_claim_offers_setup_without_granting_it() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::PendingSeed))
        .await
        .expect("bounded setup");
    if seen.trusted {
        let restart = seen.restart.expect("restart observations");
        assert_eq!(
            restart.history,
            Some(kr_plugin_catalogue::db::SetupHistory::UntouchedSeed)
        );
        let rows = seen.fresh["rows"].as_array().expect("setup offers");
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row["plugin_id"], "kalareach/codex");
        assert_eq!(row["label"], "Codex CLI");
        assert_eq!(row["status"], "available");
        for field in ["attempt", "reference"] {
            assert!(row[field].as_str().is_some_and(|value| !value.is_empty()));
        }
        assert_eq!(row.get("previous"), Some(&serde_json::Value::Null));
        assert_eq!(row["earlier_unknown"], false);
        assert_eq!(
            restart.grant,
            kr_plugin_catalogue::InstallationGrant::none()
        );
        assert_eq!(restart.requests, 0);
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.spends, 0);
        assert_eq!(seen.prompts, 0);
        assert_eq!(restart.launches, 0);
        assert!(!restart.started);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sign_out_withholds_a_queued_owner_proof() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::SignOutProof))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.outcome, "cannot_check");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn lease_loss_withholds_a_queued_setup() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::LoseLeaseSpend))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.outcome, "not_sent");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replacement_grant_stops_a_queued_setup() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::ChangeGrantSpend))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.outcome, "not_sent");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_preview_key_revision_preserves_the_reviewed_authority() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::PreviewRevision))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn interrupted_setup_needs_a_fresh_challenge_after_restart() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::InterruptedSpend))
        .await
        .expect("bounded restart");
    if seen.trusted {
        assert_eq!(seen.fresh["earlier_unknown"], true);
        assert_eq!(seen.after["earlier_unknown"], true);
        assert_eq!(seen.after["previous_attempt"], seen.fresh["attempt"]);
        assert_eq!(seen.original.len(), 1);
        assert_eq!(seen.replacement.len(), 1);
        assert_ne!(seen.original, seen.replacement);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cancellation_during_the_final_pairing_read_withholds_proof() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::CancelAtRead))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.prompts, 0);
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.spends, 0);
        assert_eq!(seen.outcome, "cannot_check");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn background_withholds_the_queued_spend_without_page_cancellation() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::BackgroundSpend))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.outcome, "not_sent");
        assert_eq!(seen.after["rows"][0]["status"], "pending");
        assert!(seen.after["rows"][0]["previous"].is_null());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_hidden_challenge_refuses_the_ask_without_a_local_prompt() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::Hidden))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.fresh["rows"][0]["status"], "available");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_busy_ask_holds_the_reservation_until_expiry() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::Busy))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.fresh["rows"][0]["status"], "pending");
        assert_eq!(seen.after["rows"][0]["status"], "available");
        assert!(seen.after["rows"][0]["previous"].is_null());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn background_releases_a_waiting_reservation_off_the_calling_thread() {
    let seen = tokio::time::timeout(
        Duration::from_secs(180),
        paired(Scenario::BackgroundWaiting),
    )
    .await
    .expect("bounded setup");
    if seen.trusted {
        assert!(seen.off_thread);
        assert_eq!(seen.prompts, 0);
        assert_eq!(seen.sent, 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cancellation_at_the_proof_writer_withholds_the_first_byte() {
    let seen = tokio::time::timeout(
        Duration::from_secs(180),
        paired(Scenario::CancelProofWriter),
    )
    .await
    .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.written, Some((SendOutcome::NoneWent, false)));
        assert_eq!(seen.prompts, 1);
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.spends, 0);
        assert_eq!(seen.outcome, "cannot_check");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cancellation_after_the_spend_pairing_read_withholds_setup() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::CancelSpendRead))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.outcome, "not_sent");
        assert_eq!(seen.after["rows"][0]["status"], "pending");
        assert!(seen.after["rows"][0]["previous"].is_null());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn background_at_the_spend_writer_withholds_the_first_byte() {
    let seen = tokio::time::timeout(
        Duration::from_secs(180),
        paired(Scenario::CancelSpendWriter),
    )
    .await
    .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.written, Some((SendOutcome::NoneWent, false)));
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.outcome, "not_sent");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn background_after_the_prefix_cuts_the_spend_and_ends_the_connection() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::CutSpendWriter))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.written, Some((SendOutcome::PartWent, true)));
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.outcome, "not_sent");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_unchanged_visit_at_the_writer_sends_one_whole_spend() {
    let seen = tokio::time::timeout(
        Duration::from_secs(180),
        paired(Scenario::PermitSpendWriter),
    )
    .await
    .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.written, Some((SendOutcome::Whole, false)));
        assert_eq!(seen.prompts, 1);
        assert_eq!(seen.sent, 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn lease_loss_at_the_spend_writer_prevents_submission() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::LeaseSpendWriter))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.written, Some((SendOutcome::NoneWent, true)));
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.outcome, "not_sent");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_changed_grant_at_the_spend_writer_withholds_the_first_byte() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::GrantSpendWriter))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.written, Some((SendOutcome::NoneWent, false)));
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.outcome, "not_sent");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sign_out_at_the_proof_writer_withholds_the_first_byte() {
    let seen = tokio::time::timeout(Duration::from_secs(180), paired(Scenario::SignOutWriter))
        .await
        .expect("bounded setup");
    if seen.trusted {
        assert_eq!(seen.written, Some((SendOutcome::NoneWent, true)));
        assert_eq!(seen.prompts, 1);
        assert_eq!(seen.sent, 0);
        assert_eq!(seen.spends, 0);
    }
}
