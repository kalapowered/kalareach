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

use kr_protocol::method::Method;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scenario {
    Confirm,
    Decline,
    Cancel,
    NoCeremony,
    LostAsk,
    LostSpend,
}

async fn paired(scenario: Scenario) {
    let outcome = match scenario {
        Scenario::Decline => CeremonyOutcome::NotConfirmed,
        Scenario::NoCeremony => CeremonyOutcome::Unavailable,
        _ => CeremonyOutcome::Confirmed,
    };
    let adopted = Adopted::start(1).await;
    let host = &adopted.host;
    let worker = &adopted.workers[0];
    let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("bundle");
    let tester = bundle.trust().tester().is_some();
    let seed = host.controller().seed_catalogue(&bundle).await;
    let marker = host.work().join("started");
    kr_ipc::testing::place_script(
        &host.work().join("codex"),
        "#!/bin/sh\ntouch \"$(dirname \"$0\")/started\"\n",
    );
    host.controller()
        .catalogue()
        .search_path()
        .report_at(&[host.work().display().to_string()], Instant::now())
        .expect("search path");
    let ceremony = support::ScriptedCeremony::new();
    ceremony.answer_with(outcome);
    let control = std::sync::Arc::new(support::LinkControl::default());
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
    if tester {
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
        let old = list().expect("first visit");
        let new = list().expect("fresh visit");
        assert_eq!(new["rows"].as_array().expect("rows").len(), 1, "{new}");
        assert_eq!(new["rows"][0]["status"], "available");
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
        if scenario == Scenario::LostAsk {
            control.garble_the_answer_to(Some(Method::OwnerConfirmationRequest));
            assert!(page.call("setup_ask", ask.clone()).is_err());
            control.garble_the_answer_to(None);
            let reads = control.sent(Method::ActionRead);
            assert_eq!(
                list().expect("read lost ask")["rows"][0]["status"],
                "pending"
            );
            assert_eq!(control.sent(Method::ActionRead), reads + 1);
            assert_eq!(control.sent(Method::OwnerConfirmationRequest), 1);
            assert!(page.call("setup_finish", ask).is_err());
            assert_eq!(control.sent(Method::PluginSetup), 0);
            drop(phone);
            adopted.stop().await;
            return;
        }
        let view = page.call("setup_ask", ask.clone()).expect("one request");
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
        if scenario == Scenario::Cancel {
            ceremony.hold();
            let prompt = page.start_call("owner_confirmation_review", review.clone());
            ceremony.until_asked(1).await;
            assert!(page.call("owner_confirmation_review", review).is_err());
            page.call("setup_cancel", json!({"request":{"visit":new["visit"]}}))
                .expect("cancel");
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
        assert!(page.call("owner_confirmation_review", review).is_err());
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
            assert_ne!(
                control.sent_actions(Method::PluginSetup),
                control.sent_actions(Method::OwnerConfirmationRequest)
            );
            let after = list().expect("read after setup");
            assert_eq!(after["rows"][0]["status"], "completed");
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
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::Decline))
        .await
        .expect("bounded decline");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn setup_needs_a_local_ceremony() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::NoCeremony))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cancellation_during_the_prompt_prevents_a_signature() {
    tokio::time::timeout(Duration::from_secs(180), paired(Scenario::Cancel))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_challenge_is_read_without_repeating_the_request() {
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
