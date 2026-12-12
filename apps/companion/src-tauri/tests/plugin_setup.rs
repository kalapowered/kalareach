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

async fn paired(outcome: CeremonyOutcome) {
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
    let phone = support::phone_with_ceremony(host, ceremony.clone());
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
        let view = page.call("setup_ask", ask.clone()).expect("one request");
        assert!(page.call("setup_ask", ask.clone()).is_err());
        assert_eq!(view["requests"].as_array().expect("requests").len(), 1);
        assert_eq!(view["requests"][0]["checkable"], true);
        assert!(page.call("setup_finish", ask.clone()).is_err());
        let review = json!({"request":{"reference":view["requests"][0]["reference"]}});
        let answer = page
            .call("owner_confirmation_review", review.clone())
            .expect("review");
        assert_eq!(ceremony.asked().len(), 1);
        assert!(page.call("owner_confirmation_review", review).is_err());
        if outcome == CeremonyOutcome::Confirmed {
            assert_eq!(answer, "confirmed");
            assert_eq!(
                page.call("setup_finish", ask.clone()).expect("spend"),
                "completed"
            );
            let after = list().expect("read after setup");
            assert_eq!(after["rows"][0]["status"], "completed");
            assert!(after["rows"][0]["reference"].is_null());
        } else {
            assert_eq!(answer, "not_confirmed");
            assert!(page.call("setup_finish", ask.clone()).is_err());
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
    tokio::time::timeout(Duration::from_secs(180), paired(CeremonyOutcome::Confirmed))
        .await
        .expect("bounded setup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_declined_setup_cannot_be_spent() {
    tokio::time::timeout(
        Duration::from_secs(180),
        paired(CeremonyOutcome::NotConfirmed),
    )
    .await
    .expect("bounded decline");
}
