//! Privacy mode where the restore list and the account listing meet.
//!
//! Turning privacy mode on clears the restore list's last folders. The report that follows still
//! lists what the account service was told of this computer, as a copy that this host cannot
//! delete, beside the line that says what the list keeps. These cases hold both at once: a clear
//! that is lost leaves a folder in the list, and a listing that is lost leaves the report without
//! its item or the keeper's row without its answer. The root process of each case is this test's
//! own, so the folder that the sweep finds is the folder this test runs in.

use kr_protocol::privacy::{PrivacyExported, PrivacyReport};
use kr_protocol::scalars::TimestampMs;

use super::a_read_that_meets_a_worker_on_its_way_out::{Scripted, reported_late_in};
use super::a_sweep_that_reads_the_shells_folders::{
    here, last_folder_of, looks_have_ended, real_path,
};
use crate::machine_listing::record::Confirmed;
use crate::service::Controller;

/// The sign-in that the keeper's request was made under.
const SIGN_IN: &str = "sign-in-1";

/// The account service that the request went to.
const SERVICE: &str = "https://account.example";

/// When the request was about to leave.
const SENT_MS: u64 = 4_000;

/// When the service answered it.
const ANSWERED_MS: u64 = 5_000;

/// What `privacy.status` answers now, as the report a person reads.
async fn status_of(controller: &Controller) -> PrivacyReport {
    controller
        .privacy_status()
        .await
        .expect("privacy mode's report")
        .to_typed()
        .expect("the report decodes")
}

/// What a report says of this computer's listing in the account.
fn listing_in(report: &PrivacyReport) -> Option<PrivacyExported> {
    report
        .exported
        .iter()
        .find(|item| item.kind == "account list")
        .cloned()
}

/// The item the report holds for the request that `SENT_MS` names: a copy that this host cannot
/// delete.
fn told() -> PrivacyExported {
    PrivacyExported {
        kind: "account list".to_owned(),
        reference: "this computer".to_owned(),
        left_at_ms: TimestampMs::new(SENT_MS),
        deletable: false,
    }
}

/// Privacy mode on clears the last folder of the listed shell and leaves the listing as it was:
/// the report still names what the account service was told, the kept line of the restore list is
/// in it, and the sweep that follows puts no folder back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn privacy_mode_clears_the_last_folder_and_still_lists_what_the_account_was_told() {
    let directory = tempfile::tempdir().expect("a directory");
    let script = Scripted::new();
    let world = reported_late_in(&script, &real_path(directory.path())).await;
    let controller = &world.controller;
    looks_have_ended(controller).await;
    controller.restore.read_folders_once().await;
    assert_eq!(
        last_folder_of(controller),
        Some(here()),
        "control: with privacy mode off the list holds the folder"
    );

    let record = &controller.machine_listing_record;
    record
        .sending(SIGN_IN, SERVICE, SENT_MS)
        .expect("the request is written down");
    record
        .confirmed(SIGN_IN, Confirmed::Listed, ANSWERED_MS)
        .expect("the answer is written down");
    let before = status_of(controller).await;
    assert!(!before.enabled, "control: privacy mode is off");
    assert_eq!(
        listing_in(&before),
        Some(told()),
        "control: the report lists what the account service was told"
    );

    controller
        .privacy
        .enable(&[world.session_id], kr_ipc::now_ms(), &|write| write())
        .expect("privacy mode starts");
    assert_eq!(
        last_folder_of(controller),
        None,
        "enabling privacy mode cleared the last folder"
    );

    let after = status_of(controller).await;
    assert!(after.enabled, "the report says privacy mode is on");
    assert_eq!(
        listing_in(&after),
        Some(told()),
        "the report still lists what the account service was told, as a copy not deletable here"
    );
    assert!(
        after
            .kept
            .iter()
            .any(|kept| kept.what.contains("folders sessions started in")),
        "the report says what the restore list keeps: {:?}",
        after.kept
    );
    assert!(
        after
            .unlisted
            .iter()
            .all(|unlisted| unlisted.subsystem != "account list" && unlisted.subsystem != "restore"),
        "neither the listing nor the restore list is unlisted: {:?}",
        after.unlisted
    );
    let row = record
        .row_of(SIGN_IN)
        .expect("the record reads")
        .expect("the keeper's row stands");
    assert_eq!(row.first_sent_ms, SENT_MS);
    assert_eq!(
        row.last_result,
        Some(Confirmed::Listed),
        "privacy mode left what the service answered as it was"
    );

    controller.restore.read_folders_once().await;
    assert_eq!(
        last_folder_of(controller),
        None,
        "the sweep read no folder while privacy mode was on"
    );
    assert_eq!(
        listing_in(&status_of(controller).await),
        Some(told()),
        "the listing is still in the report after the sweep"
    );
    world.serving.abort();
}
