//! Section 24's privacy mode: the generation, what it disables, what it fences and cancels, what
//! it reconciles before it reports complete, and what it keeps and shows rather than erases.
//!
//! The contract is one trait, so the tests are about the trait as much as about any subsystem:
//! what matters is that every part of the host answers the same four questions, and that privacy
//! mode's answer to a person depends on all of them rather than on the first one that replied.
//!
//! Two of the subsystems act on stores this crate owns, and those are driven through a real
//! session with a real journal and a real spool. The other four are seams for work that lives
//! elsewhere, and what is tested of them is the contract they implement.
//!
//! The test that matters most is the one section 24 names by name: privacy is enabled while
//! upload, notification and inference work is in flight.

use kr_protocol::action::{ActionObservation, ObservationProvenance, ObservedResult};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{ActionId, ActorId, SessionEpoch, SessionId};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::receipt::ReceiptState;
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::journal::Submission;
use kr_worker::privacy::subsystems::Recording;
use kr_worker::privacy::{
    BackupOutbox, Completion, DescriptionInference, Disabled, PrivacyGeneration, PrivacyMode,
    PrivacySubsystem, SyncOutbox, TransferPreviews, exported,
};
use kr_worker::pty::ShellCommand;
use kr_worker::session::{Session, SessionConfig};

#[path = "privacy/prepare_start.rs"]
mod prepare_start;
#[path = "privacy/terminal_read.rs"]
mod terminal_read;

/// A live session on the internal disk, with a journal and a spool of its own.
fn session_on_disk() -> (kr_ipc::testing::TempHost, Session) {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let journal = environment.journal_database(session_id);
    std::fs::create_dir_all(journal.parent().expect("a parent")).expect("the journal directory");
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: environment.environment_id(),
        display_number: DisplayNumber::new(1),
        shell: ShellCommand {
            program: "/bin/sh".to_owned(),
            arguments: vec!["-c".to_owned(), "sleep 30".to_owned()],
            cwd: "/".to_owned(),
            environment: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
        },
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        worker_endpoint: None,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(journal),
        spool_directory: Some(environment.session_spool(session_id)),
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
    };
    let session = Session::open(config).expect("opens the session");
    (temp, session)
}

/// A session's configuration on the internal disk, with its journal at `journal`.
fn config_at(
    temp: &kr_ipc::testing::TempHost,
    session_id: SessionId,
    journal: std::path::PathBuf,
) -> SessionConfig {
    let environment = temp.environment();
    SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: environment.environment_id(),
        display_number: DisplayNumber::new(1),
        shell: ShellCommand {
            program: "/bin/sh".to_owned(),
            arguments: vec!["-c".to_owned(), "sleep 30".to_owned()],
            cwd: "/".to_owned(),
            environment: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
        },
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        worker_endpoint: None,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(journal),
        spool_directory: Some(environment.session_spool(session_id)),
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
    }
}

fn actor() -> ActorId {
    ActorId::new("test:privacy").expect("an actor")
}

fn submission(byte: u8) -> Submission {
    Submission {
        actor_id: actor(),
        action_id: kr_worker::journal::action_id_from([byte; 16]),
        method: Method::AgentApprovalRespond.into(),
        method_version: MethodVersion::V1,
        payload_digest: Digest256::from_bytes([byte; 32]),
        subject_digest: Digest256::from_bytes([byte; 32]),
        // What a caller sent, which is the caller's own content rather than metadata.
        intent: b"the answer a person typed".to_vec(),
        accepted_deadline_ms: Some(TimestampMs::new(kr_ipc::now_ms().get() + 120_000)),
        now_ms: kr_ipc::now_ms(),
    }
}

/// The four seams a host holds beside the session's own two, each with work in it.
fn seams() -> (
    TransferPreviews,
    DescriptionInference,
    SyncOutbox,
    BackupOutbox,
) {
    (
        // Two decoded previews retained, three insertions admitted and not sent, one in flight.
        TransferPreviews::new(2, 3, 1),
        DescriptionInference::new(4, 2, 5),
        SyncOutbox::new(
            6,
            1,
            vec![exported(
                "history_snapshot",
                "archive:9f2c",
                TimestampMs::new(500),
            )],
        ),
        BackupOutbox::new(
            2,
            1,
            vec![exported(
                "backup_generation",
                "backup:17",
                TimestampMs::new(600),
            )],
        ),
    )
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-24.27: the generation, the prospective disables, the fence, the cancellation, the removal
// ---------------------------------------------------------------------------------------------

#[test]
fn enabling_privacy_records_a_generation_durably_before_anything_is_touched() {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    assert_eq!(session.privacy().generation(), PrivacyGeneration::INITIAL);
    assert!(!session.privacy().is_enabled());

    let enabling = session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    assert_eq!(enabling.generation, PrivacyGeneration::new(1));
    assert!(session.privacy().is_enabled());

    // The generation is on disk, which is what makes it a boundary a restart can see.
    let journal = kr_worker::journal::Journal::open_read_only(
        temp.environment().journal_database(session_id),
    )
    .expect("reads the journal");
    let recorded = journal
        .read_privacy()
        .expect("reads")
        .expect("the record is there");
    assert_eq!((recorded.generation, recorded.enabled), (1, true));
}

#[test]
fn the_four_capabilities_are_disabled_together_and_prospectively() {
    let (_temp, mut session) = session_on_disk();
    for capability in Disabled::ALL {
        assert!(!session.privacy().disables(*capability));
    }
    let enabling = session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    assert_eq!(
        enabling
            .disabled
            .iter()
            .map(|disabled| disabled.as_str())
            .collect::<Vec<_>>(),
        vec![
            "content_history_retention",
            "description_inference",
            "sync",
            "backup"
        ]
    );
    for capability in Disabled::ALL {
        assert!(session.privacy().disables(*capability));
    }
}

#[test]
fn retained_output_is_removed_and_nothing_is_retained_after_it() {
    let (_temp, mut session) = session_on_disk();
    for _ in 0..8 {
        session.ingest_output(&[b'x'; 8192]).expect("output");
    }
    let before = session.retained_output_bytes();
    assert!(before > 0, "this session has retained output");

    let enabling = session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    let removed = enabling
        .removed
        .iter()
        .find(|(name, _)| *name == "history")
        .expect("the history is reached")
        .1;
    assert!(removed.bytes > 0, "the retained output went: {removed:?}");
    assert_eq!(session.retained_output_bytes(), 0);
    let page = session.history_page(0, 4096).expect("a page");
    assert!(page.bytes.is_empty(), "nothing is served from before it");

    // And retention is disabled prospectively: what arrives now is not kept.
    session.ingest_output(&[b'y'; 4096]).expect("output");
    assert_eq!(
        session.retained_output_bytes(),
        0,
        "output produced under privacy mode is not retained"
    );
}

#[test]
fn a_settled_receipts_content_is_removed_and_its_metadata_is_kept() {
    // Section 24 keeps minimal local authority and receipt metadata. A receipt's identity, state
    // and digests are metadata; the intent envelope and the result are the caller's content.
    let (_temp, mut session) = session_on_disk();
    {
        let journal = session.journal_mut().expect("a journal");
        journal.accept(&submission(1)).expect("a settled action");
        journal
            .mark_dispatching(
                actor(),
                kr_worker::journal::action_id_from([1; 16]),
                kr_ipc::now_ms(),
            )
            .expect("marks");
        journal
            .settle(
                actor(),
                kr_worker::journal::action_id_from([1; 16]),
                kr_protocol::receipt::ReceiptState::Applied,
                Some(b"what the action answered"),
                None,
                kr_ipc::now_ms(),
            )
            .expect("settles");
        // And one that has not settled, whose envelope recovery still needs.
        journal.accept(&submission(2)).expect("a pending action");
    }
    let enabling = session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    let removed = enabling
        .removed
        .iter()
        .find(|(name, _)| *name == "receipts")
        .expect("the receipts are reached")
        .1;
    assert!(removed.records > 0, "the settled content went: {removed:?}");

    let journal = session.journal_mut().expect("a journal");
    let settled = journal
        .read(actor(), kr_worker::journal::action_id_from([1; 16]))
        .expect("reads")
        .expect("the receipt is still there");
    assert_eq!(
        settled.state,
        kr_protocol::receipt::ReceiptState::Applied,
        "the metadata is kept"
    );
    assert!(
        journal
            .read_result(&actor(), kr_worker::journal::action_id_from([1; 16]))
            .expect("reads")
            .is_none(),
        "the result the action produced is gone"
    );
    assert!(
        journal
            .read_intent(&actor(), kr_worker::journal::action_id_from([1; 16]))
            .expect("reads")
            .is_none(),
        "the envelope the caller sent is gone"
    );
    assert!(
        journal
            .read_intent(&actor(), kr_worker::journal::action_id_from([2; 16]))
            .expect("reads")
            .is_some(),
        "an action that has not settled keeps the envelope recovery reads"
    );
}

#[test]
fn a_refused_application_removal_rolls_back_the_privacy_generation() {
    let (temp, mut session) = session_on_disk();
    session.set_application(Some("assistant".to_owned()));
    let path = temp.environment().journal_database(session.id());
    let store = rusqlite::Connection::open(&path).expect("the same database");
    store
        .execute_batch(
            "CREATE TRIGGER refuse_removal BEFORE DELETE ON session_application
         BEGIN SELECT RAISE(ABORT, 'refused removal'); END;",
        )
        .expect("the store refuses the deletion");
    let result = session.enable_privacy(PrivacyGeneration::new(1), &mut []);
    assert!(
        result.is_err(),
        "privacy committed without removing the name"
    );
    assert!(!session.privacy().is_enabled());
    assert_eq!(session.summary().application.as_deref(), Some("assistant"));
    assert_eq!(
        session.published().latest().application,
        session.summary().application
    );
    let journal = kr_worker::journal::Journal::open_read_only(&path).expect("reopens");
    let recorded = journal.read_privacy().expect("reads").expect("generation");
    assert_eq!((recorded.generation, recorded.enabled), (0, false));
    assert_eq!(
        journal
            .read_session(session.id())
            .expect("reads")
            .expect("summary")
            .application,
        session.summary().application
    );
}

#[test]
fn a_recovered_private_session_cannot_vouch_for_a_stored_application_name() {
    let (temp, mut session) = session_on_disk();
    let id = session.id();
    let path = temp.environment().journal_database(id);
    let recovered = || {
        kr_worker::journal::Journal::open_read_only(&path)
            .expect("reopens")
            .read_session(id)
            .expect("reads")
            .expect("summary")
    };
    session.set_application(Some("assistant".to_owned()));
    let mut summary = recovered();
    assert_eq!(summary.application.take().as_deref(), Some("assistant"));
    let store = rusqlite::Connection::open(&path).expect("the same database");
    let old: Vec<u8> = store
        .query_row("SELECT application FROM session_application", [], |row| {
            row.get(0)
        })
        .expect("stored name");
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    let count: i64 = store
        .query_row("SELECT COUNT(*) FROM session_application", [], |row| {
            row.get(0)
        })
        .expect("counts");
    assert_eq!(count, 0, "privacy retained the application row");
    assert_eq!(recovered(), summary);
    // An older writer could leave a name beside its private generation.
    store
        .execute(
            "INSERT INTO session_application VALUES (?1, ?2)",
            rusqlite::params![id.get().as_bytes().as_slice(), old],
        )
        .expect("old name");
    assert_eq!(recovered(), summary);
    session.set_application(Some("sh".to_owned()));
    assert_eq!(session.summary().application.as_deref(), Some("sh"));
    assert_eq!(recovered(), summary);
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");
    session.set_application(Some("editor".to_owned()));
    assert_eq!(recovered().application.as_deref(), Some("editor"));
}

#[test]
fn a_privacy_generation_this_host_cannot_record_is_not_one_it_claims_to_be_in() {
    // The durable write comes first, so a store that refuses it leaves privacy mode off rather
    // than on with a boundary a restart cannot see.
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    rusqlite::Connection::open(temp.environment().journal_database(session_id))
        .expect("the same database")
        .execute_batch(
            "CREATE TRIGGER refuse_privacy BEFORE INSERT ON privacy
             BEGIN SELECT RAISE(ABORT, 'this store refused the generation'); END;",
        )
        .expect("the store will refuse it");
    for _ in 0..4 {
        session.ingest_output(&[b'x'; 4096]).expect("output");
    }
    let retained = session.retained_output_bytes();
    assert!(
        session
            .enable_privacy(PrivacyGeneration::new(1), &mut [])
            .is_err()
    );
    assert!(!session.privacy().is_enabled());
    assert_eq!(
        session.retained_output_bytes(),
        retained,
        "nothing was removed for a privacy mode this host could not record"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-24.28: reconciliation, the late result, what stays and what is shown
// ---------------------------------------------------------------------------------------------

#[test]
fn privacy_is_enabled_with_upload_notification_and_inference_work_in_flight() {
    // Section 24 asks for exactly this case: *tests enable privacy while upload/notification and
    // inference work is in flight.* Cleanup of that work is reconciled before completion is
    // reported, and the report names which subsystem is still working.
    let (_temp, mut session) = session_on_disk();
    let (mut previews, mut descriptions, mut sync, mut backup) = seams();
    let enabling = {
        let mut seams: Vec<&mut dyn PrivacySubsystem> =
            vec![&mut previews, &mut descriptions, &mut sync, &mut backup];
        session
            .enable_privacy(PrivacyGeneration::new(1), &mut seams)
            .expect("enables")
    };
    assert_eq!(
        enabling.in_flight(),
        5,
        "one preview, two descriptions and one of each outbox"
    );
    let cancelled: std::collections::BTreeMap<&str, u64> = enabling
        .cancelled
        .iter()
        .map(|(name, cancelled)| (*name, cancelled.undispatched))
        .collect();
    assert_eq!(cancelled["description_inference"], 4);
    assert_eq!(cancelled["sync"], 6);
    assert_eq!(cancelled["backup"], 2);
    assert_eq!(cancelled["transfer_previews"], 3);

    let seams: [&dyn PrivacySubsystem; 4] = [&previews, &descriptions, &sync, &backup];
    let Completion::Reconciling { outstanding } = session.reconcile_privacy(&seams) else {
        panic!("cleanup cannot be complete while work is in flight");
    };
    let names: Vec<&str> = outstanding.iter().map(|(name, _)| *name).collect();
    assert!(names.contains(&"transfer_previews"));
    assert!(names.contains(&"description_inference"));
    assert!(names.contains(&"sync"));
    assert!(names.contains(&"backup"));

    // Each subsystem reports its own cleanup as it finishes, and only when every one has is
    // completion reported. Nothing else can say so on its behalf, which is why the caller keeps
    // the subsystems it handed in.
    previews.note_reconciled();
    descriptions.note_reconciled();
    descriptions.note_reconciled();
    sync.note_reconciled();
    let seams: [&dyn PrivacySubsystem; 4] = [&previews, &descriptions, &sync, &backup];
    assert!(!session.reconcile_privacy(&seams).is_complete());
    backup.note_reconciled();
    let seams: [&dyn PrivacySubsystem; 4] = [&previews, &descriptions, &sync, &backup];
    assert!(session.reconcile_privacy(&seams).is_complete());
    assert!(session.privacy_cleanup_failure().is_none());
}

#[test]
fn every_content_bearing_queue_and_capture_is_fenced_immediately() {
    let (_temp, mut session) = session_on_disk();
    let (mut previews, mut descriptions, mut sync, mut backup) = seams();
    let enabling = {
        let mut seams: Vec<&mut dyn PrivacySubsystem> =
            vec![&mut previews, &mut descriptions, &mut sync, &mut backup];
        session
            .enable_privacy(PrivacyGeneration::new(1), &mut seams)
            .expect("enables")
    };
    let fenced: std::collections::BTreeMap<&str, u64> = enabling
        .fenced
        .iter()
        .map(|(name, fenced)| (*name, fenced.queues))
        .collect();
    assert_eq!(fenced["history"], 1);
    assert_eq!(fenced["transfer_previews"], 1);
    assert_eq!(fenced["description_inference"], 1);
    assert_eq!(fenced["sync"], 1);
    assert_eq!(fenced["backup"], 1);
    // Receipts carry no queue of their own, and this says so rather than reporting a fence it did
    // not need.
    assert_eq!(fenced["receipts"], 0);
}

#[test]
fn no_late_result_is_published_and_only_the_generation_in_force_is() {
    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    let privacy = session.privacy();
    assert!(!privacy.accepts_result(PrivacyGeneration::INITIAL));
    assert!(privacy.accepts_result(PrivacyGeneration::new(1)));
    // A generation this host has never opened is not a licence either.
    assert!(!privacy.accepts_result(PrivacyGeneration::new(2)));
    session
        .enable_privacy(PrivacyGeneration::new(2), &mut [])
        .expect("enables again");
    assert!(!session.privacy().accepts_result(PrivacyGeneration::new(1)));
}

#[test]
fn what_privacy_mode_keeps_is_named_rather_than_quietly_retained() {
    // Section 24: do not falsely promise that a functioning durable control system writes no
    // state at all. What it keeps is listed, with the reason each one is needed.
    let (_temp, mut session) = session_on_disk();
    let (mut previews, mut descriptions, mut sync, mut backup) = seams();
    let enabling = {
        let mut seams: Vec<&mut dyn PrivacySubsystem> =
            vec![&mut previews, &mut descriptions, &mut sync, &mut backup];
        session
            .enable_privacy(PrivacyGeneration::new(1), &mut seams)
            .expect("enables")
    };
    let kept: Vec<&str> = enabling.kept.iter().map(|kept| kept.what).collect();
    assert!(kept.contains(&"the receipt journal's operation metadata"));
    assert!(kept.contains(&"the minimal local authority this host holds"));
    assert!(kept.contains(&"the intent envelope of an action that has not settled"));
    assert!(kept.contains(&"user-pinned labels"));
    for kept in &enabling.kept {
        assert!(
            !kept.why.is_empty(),
            "{} is kept for no stated reason",
            kept.what
        );
    }
}

#[test]
fn what_already_left_this_host_is_shown_rather_than_claimed_to_be_erased() {
    let (_temp, mut session) = session_on_disk();
    let (mut previews, mut descriptions, mut sync, mut backup) = seams();
    let enabling = {
        let mut seams: Vec<&mut dyn PrivacySubsystem> =
            vec![&mut previews, &mut descriptions, &mut sync, &mut backup];
        session
            .enable_privacy(PrivacyGeneration::new(1), &mut seams)
            .expect("enables")
    };
    assert_eq!(enabling.exported.len(), 2);
    let kinds: Vec<&str> = enabling
        .exported
        .iter()
        .map(|copy| copy.kind.as_str())
        .collect();
    assert!(kinds.contains(&"history_snapshot"));
    assert!(kinds.contains(&"backup_generation"));
    for copy in &enabling.exported {
        assert!(
            copy.deletable,
            "a copy this host holds a reference to is one it can offer to delete"
        );
        assert!(copy.left_at_ms.get() > 0);
    }
    // And they are still there afterwards: privacy mode does not erase them.
    assert_eq!(
        sync.exported().expect("a list").len() + backup.exported().expect("a list").len(),
        2
    );
}

#[test]
fn disabling_privacy_starts_retention_again_and_still_refuses_the_private_intervals_results() {
    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    session.ingest_output(&[b'x'; 4096]).expect("output");
    assert_eq!(session.retained_output_bytes(), 0);

    let resumed = session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables")
        .expect("privacy mode was on");
    assert!(!session.privacy().is_enabled());
    for capability in Disabled::ALL {
        assert!(!session.privacy().disables(*capability));
    }
    session.ingest_output(&[b'y'; 4096]).expect("output");
    assert!(
        session.retained_output_bytes() > 0,
        "retention starts again from the moment privacy mode is turned off"
    );
    let page = session.history_page(0, 8192).expect("a page");
    assert!(
        page.gap.is_present(),
        "what was omitted while privacy mode was on is a gap rather than reconstructed"
    );
    // Turning privacy mode off opens a boundary of its own, so the private interval's own
    // generation is refused afterwards as well as during it.
    assert_eq!(resumed.generation, PrivacyGeneration::new(2));
    assert!(
        !session.privacy().accepts_result(PrivacyGeneration::new(1)),
        "a result admitted during the private interval is still refused"
    );
    assert!(
        !session.privacy().accepts_result(PrivacyGeneration::INITIAL),
        "and so is one from before it"
    );
    assert!(session.privacy().accepts_result(resumed.generation));
}

#[test]
fn a_restarted_session_reads_its_generation_back_and_keeps_refusing_what_it_refused() {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    let generation = session.privacy().generation();
    drop(session);

    // The same session, opened again over the same stores.
    let environment = temp.environment();
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: environment.environment_id(),
        display_number: DisplayNumber::new(1),
        shell: ShellCommand {
            program: "/bin/sh".to_owned(),
            arguments: vec!["-c".to_owned(), "sleep 30".to_owned()],
            cwd: "/".to_owned(),
            environment: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
        },
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        worker_endpoint: None,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
    };
    let restarted = Session::open(config).expect("opens the session again");
    assert!(restarted.privacy().is_enabled());
    assert_eq!(restarted.privacy().generation(), generation);
    assert!(
        !restarted
            .privacy()
            .accepts_result(PrivacyGeneration::INITIAL),
        "work admitted before the boundary is still refused after a restart"
    );
    assert!(restarted.privacy().accepts_result(generation));
}

/// Every way a receipt settles, one action each, in a journal that already holds the receipts the
/// settlements move.
///
/// Returns each action with the state it ends in and whether it carries a result when nothing
/// withholds content.
fn settle_every_way(
    journal: &mut kr_worker::journal::Journal,
) -> Vec<(&'static str, ActionId, ReceiptState, bool)> {
    let now = kr_ipc::now_ms();
    let id = |byte: u8| kr_worker::journal::action_id_from([byte; 16]);
    for byte in 1..=5 {
        journal.accept(&submission(byte)).expect("an action");
    }
    for byte in 1..=4 {
        journal
            .mark_dispatching(actor(), id(byte), now)
            .expect("marks");
    }
    // An outcome the action produced, and a refusal the upstream proved.
    journal
        .settle(
            actor(),
            id(1),
            ReceiptState::Applied,
            Some(b"what the action answered"),
            None,
            now,
        )
        .expect("settles");
    journal
        .settle(
            actor(),
            id(2),
            ReceiptState::Refused,
            None,
            Some(ProtocolError::new(ErrorCode::PermissionDenied, "refused")),
            now,
        )
        .expect("refuses");
    // An outcome nobody can establish, which a later authoritative answer then settles with a
    // result of its own.
    journal
        .settle(actor(), id(4), ReceiptState::Unknown, None, None, now)
        .expect("settles unknown");
    journal
        .record_observation_settling(
            &actor(),
            &ActionObservation {
                action_id: id(4),
                provenance: ObservationProvenance::AuthoritativeInterface,
                subject: "agent.approval:upstream-request".to_owned(),
                subject_revision: Nullable::null(),
                source_cursor: Nullable::null(),
                claimed_result: ObservedResult::Applied,
                observed_at_ms: now,
            },
            Some(b"what the upstream answered late"),
            None,
        )
        .expect("a late answer settles it");
    // A marker with no outcome, which recovery takes to unknown, and an intent never dispatched,
    // which is cancelled.
    journal
        .resolve_unfinished_dispatches(now)
        .expect("recovers the marker");
    journal.cancel(actor(), id(5), now).expect("cancels");
    vec![
        ("an outcome", id(1), ReceiptState::Applied, true),
        ("a refusal", id(2), ReceiptState::Refused, false),
        ("a recovered marker", id(3), ReceiptState::Unknown, false),
        ("a late answer", id(4), ReceiptState::Applied, true),
        ("a cancellation", id(5), ReceiptState::Rejected, false),
    ]
}

/// KR-REQ-24.27: every transition that settles a receipt commits it without the result its action
/// produced and the envelope its caller sent while privacy mode is on, and keeps its metadata. A
/// crash after the commit therefore leaves nothing for anyone to remove. The control is the same
/// transitions with privacy mode off, which keep what privacy mode withholds.
#[test]
fn a_receipt_that_settles_while_privacy_is_on_is_committed_without_its_content() {
    for private in [true, false] {
        let (_temp, mut session) = session_on_disk();
        if private {
            session
                .enable_privacy(PrivacyGeneration::new(1), &mut [])
                .expect("enables");
        }
        let journal = session.journal_mut().expect("a journal");
        for (how, action, state, has_result) in settle_every_way(journal) {
            let receipt = journal
                .read(actor(), action)
                .expect("reads")
                .expect("the receipt is kept");
            assert_eq!(receipt.state, state, "{how}: the metadata is kept");
            let result = journal.read_result(&actor(), action).expect("reads");
            let intent = journal.read_intent(&actor(), action).expect("reads");
            if private {
                assert!(result.is_none(), "{how}: no result is committed");
                assert!(intent.is_none(), "{how}: no envelope is committed");
            } else {
                assert_eq!(
                    result.is_some(),
                    has_result,
                    "{how}: with privacy mode off the result is kept"
                );
                assert!(
                    intent.is_some(),
                    "{how}: with privacy mode off the envelope is kept"
                );
            }
        }
    }
}

#[test]
fn a_cleanup_that_could_not_remove_the_output_is_not_settled_by_a_redaction_that_worked() {
    // Two obligations, cleared by different work. A spool this host could not empty is content
    // privacy mode was asked to remove and has not, and a redaction that succeeded says nothing
    // about it.
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    for _ in 0..4 {
        session.ingest_output(&[b'x'; 4096]).expect("output");
    }
    // A directory of that name blocks the boundary file, so the spool cannot be emptied.
    let spool = temp.environment().session_spool(session_id);
    std::fs::create_dir(spool.join("boundary")).expect("blocks the boundary file");

    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    assert!(
        session.privacy_cleanup_failure().is_some(),
        "the removal that could not finish is owed"
    );
    assert!(!session.reconcile_privacy(&[]).is_complete());
    // A maintenance pass whose redaction succeeds does not settle the other obligation.
    session.collect_expired();
    assert!(
        !session.reconcile_privacy(&[]).is_complete(),
        "the output is still there, so the cleanup is not complete"
    );

    // Once the obstruction is gone the retry finishes it, and only then is it complete.
    std::fs::remove_dir(spool.join("boundary")).expect("unblocks it");
    session.collect_expired();
    assert!(session.reconcile_privacy(&[]).is_complete());
    assert_eq!(session.retained_output_bytes(), 0);
}

#[test]
fn a_session_whose_privacy_state_cannot_be_read_retains_nothing_and_owes_its_cleanup() {
    // Not knowing whether privacy mode is on is not a reason to keep output, and it is not a
    // reason to call the cleanup done either.
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    // A journal path that cannot be opened: a directory stands where the file belongs.
    let journal = environment.journal_database(session_id);
    std::fs::create_dir_all(&journal).expect("blocks the journal");
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: environment.environment_id(),
        display_number: DisplayNumber::new(1),
        shell: ShellCommand {
            program: "/bin/sh".to_owned(),
            arguments: vec!["-c".to_owned(), "sleep 30".to_owned()],
            cwd: "/".to_owned(),
            environment: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
        },
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        worker_endpoint: None,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(journal),
        spool_directory: Some(environment.session_spool(session_id)),
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
    };
    let mut session = Session::open(config).expect("opens the session");
    session.ingest_output(&[b'x'; 4096]).expect("output");
    assert_eq!(
        session.retained_output_bytes(),
        0,
        "a host that cannot say whether privacy mode is on does not retain"
    );
    assert!(!session.reconcile_privacy(&[]).is_complete());
    assert!(session.privacy_cleanup_failure().is_some());

    // And a maintenance pass does not clear it: the journal is still unopenable, so nothing this
    // host owes has been done. Clearing one obligation on the strength of work it could not do is
    // what would make the cleanup report complete over content that is still there.
    session.collect_expired();
    assert!(!session.reconcile_privacy(&[]).is_complete());
    assert!(session.privacy_cleanup_failure().is_some());
    assert!(
        session.disable_privacy(PrivacyGeneration::new(1)).is_err(),
        "privacy mode this host cannot see is not privacy mode it may turn off"
    );
    assert!(
        session.disable_privacy(PrivacyGeneration::INITIAL).is_err(),
        "nor does the same state asked for again say nothing is owed"
    );
}

/// A session whose store cannot be read says so: its cleanup is unavailable, with the reason,
/// rather than merely reconciling, and it is never reported complete while that holds.
#[test]
fn a_session_whose_store_cannot_be_read_reports_unavailable_and_never_complete() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    // A journal path that cannot be opened: a directory stands where the file belongs.
    let journal = environment.journal_database(session_id);
    std::fs::create_dir_all(&journal).expect("blocks the journal");
    let mut session = Session::open(config_at(&temp, session_id, journal)).expect("opens");

    for _ in 0..2 {
        let Completion::Unavailable {
            unavailable,
            outstanding,
        } = session.reconcile_privacy(&[])
        else {
            panic!("a session that cannot read its privacy state is not merely reconciling");
        };
        let names: Vec<&str> = unavailable.iter().map(|(name, _)| *name).collect();
        assert!(names.contains(&"session"), "{names:?}");
        assert!(
            unavailable
                .iter()
                .all(|(_, reason)| !reason.reason().is_empty()),
            "each carries the reason its store gave"
        );
        assert!(outstanding.is_empty());
        // A maintenance pass cannot read it either, and settles nothing on the strength of work
        // it could not do.
        session.collect_expired();
    }
}

/// A removal the store refused is owed by the session, and the same generation applied again
/// retries it without writing the journal's record a second time: the attention heads that record
/// holds are the boundary, and a second write would move it.
#[test]
fn a_refused_removal_is_retried_at_the_same_generation_without_rewriting_the_record() {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    for _ in 0..4 {
        session.ingest_output(&[b'x'; 4096]).expect("output");
    }
    let spool = temp.environment().session_spool(session_id);
    std::fs::create_dir(spool.join("boundary")).expect("blocks the boundary file");
    let recorded_at = || -> i64 {
        rusqlite::Connection::open(temp.environment().journal_database(session_id))
            .expect("the same database")
            .query_row(
                "SELECT recorded_at_ms FROM privacy WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .expect("the record")
    };

    let enabling = session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    let unfinished = enabling
        .unfinished("history")
        .expect("the removal was refused");
    assert_eq!(unfinished.step, kr_worker::privacy::Step::Remove);
    let Completion::Unavailable { unavailable, .. } = session.reconcile_privacy(&[]) else {
        panic!("a refused removal is in the way, not merely reconciling");
    };
    assert_eq!(unavailable[0].0, "history");
    let first = recorded_at();

    // The same generation again, while the obstruction stands: still owed, record untouched.
    std::thread::sleep(std::time::Duration::from_millis(5));
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("the same enabling again");
    assert!(!session.reconcile_privacy(&[]).is_complete());
    assert_eq!(
        recorded_at(),
        first,
        "the record is not written a second time"
    );

    // Once it is gone the same generation finishes the removal, and only then is it complete.
    std::fs::remove_dir(spool.join("boundary")).expect("unblocks it");
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("the same enabling again");
    assert!(session.reconcile_privacy(&[]).is_complete());
    assert_eq!(session.retained_output_bytes(), 0);
    assert_eq!(recorded_at(), first);
}

/// The environment's generation is taken only when it is newer. The one in force in the state in
/// force changes nothing, and an older one, or the one in force in the other state, is refused:
/// either would move the boundary backwards or give one generation two meanings.
#[test]
fn a_generation_the_environment_recorded_is_taken_only_when_it_is_newer() {
    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(3), &mut [])
        .expect("a newer generation is taken");
    assert_eq!(session.privacy().generation(), PrivacyGeneration::new(3));
    assert!(
        session
            .enable_privacy(PrivacyGeneration::new(2), &mut [])
            .is_err(),
        "an older generation is refused"
    );
    assert!(
        session.disable_privacy(PrivacyGeneration::new(3)).is_err(),
        "one generation does not mean both on and off"
    );
    let resumed = session
        .disable_privacy(PrivacyGeneration::new(4))
        .expect("a newer generation is taken")
        .expect("privacy mode was on");
    assert_eq!(resumed.generation, PrivacyGeneration::new(4));
    assert_eq!(
        session
            .disable_privacy(PrivacyGeneration::new(4))
            .expect("the same change again"),
        None,
        "the same change again changes nothing"
    );
    assert!(
        session
            .enable_privacy(PrivacyGeneration::new(4), &mut [])
            .is_err()
    );
    assert!(!session.privacy().is_enabled());
    assert!(!session.privacy().accepts_result(PrivacyGeneration::new(3)));
}

#[test]
fn privacy_is_not_turned_off_while_its_own_cleanup_is_unfinished() {
    // Turning it off over an unfinished purge would resume retention beside it: output kept
    // afterwards would join the history the purge still owes, and a restart would lose the
    // obligation altogether.
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    for _ in 0..4 {
        session.ingest_output(&[b'x'; 4096]).expect("output");
    }
    let spool = temp.environment().session_spool(session_id);
    std::fs::create_dir(spool.join("boundary")).expect("blocks the boundary file");
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    assert!(session.privacy_cleanup_failure().is_some());

    let refused = session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect_err("privacy mode is not turned off over an unfinished cleanup");
    assert!(refused.to_string().contains("unfinished"), "{refused}");
    assert!(session.privacy().is_enabled());

    // Once the obstruction is gone, the retry finishes it and the change is allowed.
    std::fs::remove_dir(spool.join("boundary")).expect("unblocks it");
    session.collect_expired();
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");
    assert!(!session.privacy().is_enabled());
}

// ---------------------------------------------------------------------------------------------
// The contract itself
// ---------------------------------------------------------------------------------------------

#[test]
fn a_subsystem_is_fenced_before_it_is_cancelled() {
    let mut mode = PrivacyMode::new();
    mode.open_generation(TimestampMs::new(1_000));
    let mut first = Recording::new("first");
    let mut second = Recording::new("second");
    let enabling = {
        let mut subsystems: Vec<&mut dyn PrivacySubsystem> = vec![&mut first, &mut second];
        mode.apply(&mut subsystems, TimestampMs::new(1_000))
    };
    // The recording subsystem takes nothing back that it has not fenced first, so a cancellation
    // that had run early would be counted as taking nothing.
    assert!(
        enabling
            .cancelled
            .iter()
            .all(|(_, cancelled)| cancelled.undispatched > 0)
    );
    assert!(first.was_cancelled() && second.was_cancelled());
}

#[test]
fn a_shared_runtime_can_be_wrapped_once_and_driven_by_the_same_contract() {
    // The seams are adapters a host holds, not values privacy mode owns, so a subsystem whose
    // work lives in another service is reachable both before and after the enabling that started
    // its cleanup. That is what makes reconciliation something a host can actually reach.
    let mut mode = PrivacyMode::new();
    mode.open_generation(TimestampMs::new(1_000));
    let mut sync = SyncOutbox::new(3, 2, Vec::new());
    {
        let mut subsystems: Vec<&mut dyn PrivacySubsystem> = vec![&mut sync];
        let enabling = mode.apply(&mut subsystems, TimestampMs::new(1_000));
        assert_eq!(enabling.in_flight(), 2);
    }
    assert_eq!(sync.outstanding(), Ok(2));
    sync.note_reconciled();
    sync.note_reconciled();
    assert!(PrivacyMode::reconcile(&[&sync]).is_complete());
}

/// How long a test waits for a shell's first output.
const FIRST_OUTPUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The privacy state a launch specification says, for a worker started under it.
fn launched(generation: u64, enabled: bool) -> kr_protocol::worker::PrivacyLaunch {
    kr_protocol::worker::PrivacyLaunch {
        generation: kr_protocol::scalars::U64::new(generation),
        enabled,
    }
}

/// Starts a session the way the worker process does, from the privacy state its specification
/// carries, with a shell that prints at once and then waits.
fn start_printing(
    temp: &kr_ipc::testing::TempHost,
    session_id: SessionId,
    journal: std::path::PathBuf,
    privacy: kr_protocol::worker::PrivacyLaunch,
) -> Result<
    std::sync::Arc<kr_worker::runtime::SessionRuntime>,
    Box<kr_worker::runtime::LaunchFailure>,
> {
    let mut config = config_at(temp, session_id, journal);
    config.shell =
        kr_worker::testing::posix_script("printf 'printed before any notice\\n'; sleep 30");
    launch(config, privacy)
}

fn launch(
    config: SessionConfig,
    privacy: kr_protocol::worker::PrivacyLaunch,
) -> Result<
    std::sync::Arc<kr_worker::runtime::SessionRuntime>,
    Box<kr_worker::runtime::LaunchFailure>,
> {
    kr_worker::runtime::start_or_record(
        config,
        kr_protocol::session::SessionEnvironmentSources {
            path: kr_protocol::session::EnvironmentSource::Unset,
            locale: kr_protocol::session::EnvironmentSource::Unset,
            cwd: kr_protocol::session::WorkingDirectorySource::WorkerDefault,
        },
        kr_worker::snapshot::PaletteChoice::from_request(None),
        privacy,
        kr_worker::session::StartTerms::default(),
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    )
}

/// A pre-existing cursor cannot stand in for new output. The screen works even when retention is off.
async fn screen_shows(runtime: &kr_worker::runtime::SessionRuntime, marker: &str) {
    let started = tokio::time::Instant::now();
    while !runtime
        .session()
        .engine()
        .visible_text()
        .lines
        .iter()
        .any(|line| line == marker)
    {
        assert!(
            started.elapsed() < FIRST_OUTPUT,
            "the shell did not display {marker} in {:?}",
            started.elapsed()
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Ends a session this test started.
async fn end(runtime: &std::sync::Arc<kr_worker::runtime::SessionRuntime>) {
    let (_, gate) = runtime.close(kr_protocol::session::ClosureReason::CloseRequested);
    gate.release();
    tokio::time::timeout(FIRST_OUTPUT, runtime.wait_closed())
        .await
        .expect("the session closed");
}

/// A session launched while privacy mode is on holds the generation before its shell runs, so none
/// of what the shell first prints is retained.
///
/// The control is the same session launched with privacy mode off, which retains the same output:
/// the output arrives in both, and only the state the launch carried differs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_launched_under_privacy_mode_retains_none_of_what_its_shell_first_prints() {
    for (privacy, retained) in [(launched(3, true), false), (launched(0, false), true)] {
        let temp = kr_ipc::testing::TempHost::create();
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let journal = temp.environment().journal_database(session_id);
        std::fs::create_dir_all(journal.parent().expect("a parent")).expect("the directory");
        let runtime = start_printing(&temp, session_id, journal.clone(), privacy)
            .unwrap_or_else(|failure| panic!("the session launches: {:?}", failure.error));
        screen_shows(&runtime, "printed before any notice").await;
        {
            let session = runtime.session();
            assert!(session.output_cursor() > 0, "the shell's output arrived");
            assert_eq!(
                session.retained_output_bytes() > 0,
                retained,
                "{privacy:?}: what the shell first printed is retained only without privacy mode"
            );
            assert_eq!(session.privacy().is_enabled(), privacy.enabled);
            assert_eq!(
                session.privacy().generation().get(),
                privacy.generation.get()
            );
        }

        // The generation is on disk, which is what makes it a boundary a restart can see.
        let recorded = kr_worker::journal::Journal::open_read_only(journal)
            .expect("reads the journal")
            .read_privacy()
            .expect("reads")
            .expect("the record is there");
        assert_eq!(
            (recorded.generation, recorded.enabled),
            (privacy.generation.get(), privacy.enabled)
        );
        end(&runtime).await;
    }
}

/// Every launch needs a journal before it can establish an attachment or a lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_under_privacy_mode_that_cannot_be_recorded_does_not_start_a_shell() {
    let blocked = |temp: &kr_ipc::testing::TempHost, session_id: SessionId| {
        // A directory stands where the journal's file belongs.
        let journal = temp.environment().journal_database(session_id);
        std::fs::create_dir_all(&journal).expect("blocks the journal");
        journal
    };

    let temp = kr_ipc::testing::TempHost::create();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let journal = blocked(&temp, session_id);
    let Err(failure) = start_printing(&temp, session_id, journal, launched(1, true)) else {
        panic!("a session that cannot record privacy mode does not start");
    };
    assert!(
        matches!(
            failure.error,
            kr_worker::error::WorkerError::JournalUnavailable { .. }
        ),
        "{:?}",
        failure.error
    );

    let temp = kr_ipc::testing::TempHost::create();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let journal = blocked(&temp, session_id);
    let failure = match start_printing(&temp, session_id, journal.clone(), launched(2, false)) {
        Err(failure) => failure,
        Ok(runtime) => {
            end(&runtime).await;
            panic!("an off launch started without its journal");
        }
    };
    assert!(matches!(
        failure.error,
        kr_worker::error::WorkerError::JournalUnavailable { .. }
    ));
    assert!(!failure.shell_may_run && failure.closure.is_none());
    assert!(journal.is_dir());
}

/// A specification that says privacy mode is on at the generation of an environment that has never
/// turned it on contradicts itself, and the worker does not start under it. The control is the same
/// generation, off, which is what such an environment says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_that_says_privacy_mode_is_on_at_generation_nought_is_refused() {
    let temp = kr_ipc::testing::TempHost::create();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let journal = temp.environment().journal_database(session_id);
    std::fs::create_dir_all(journal.parent().expect("a parent")).expect("the directory");
    let Err(failure) = start_printing(&temp, session_id, journal, launched(0, true)) else {
        panic!("a launch that contradicts itself does not start");
    };
    assert!(
        matches!(
            failure.error,
            kr_worker::error::WorkerError::PreconditionFailed { .. }
        ),
        "{:?}",
        failure.error
    );
}

// DISCARD-DEFERRAL CASES
//
// A write of the session's output to its spool that is in flight is never waited for by the
// discard that privacy mode owes. The discard is left owed, no reader is told of a byte of the
// output meanwhile, and whoever sees the write end makes it. These cases hold the write by not
// making it: the session returns the write it owes and the case decides when it is made.

/// What every reader of a session's history is told, as text, so that two readings compare field by
/// field and a difference names the reader.
fn told(session: &Session) -> Vec<String> {
    use kr_worker::history::{Files, Reach};
    let mut told = Vec::new();
    for from in [0, 1000, 4096, 5000, 9000] {
        told.push(format!(
            "page {from}: {:?}",
            session.history_page(from, 1 << 20)
        ));
        told.push(format!(
            "cause {from}: {:?}",
            session.history_gap_cause(from)
        ));
        for reach in [Reach::Whole, Reach::From(100), Reach::Nothing { end: 8192 }] {
            for files in [Files::Served, Files::Withheld] {
                told.push(format!(
                    "within {from} {reach:?} {files:?}: {:?}",
                    session.history_page_within(from, 1 << 20, reach, files)
                ));
            }
        }
    }
    told.push(format!("oldest {}", session.oldest_retained_cursor()));
    told.push(format!("retained {}", session.retained_output_bytes()));
    told.push(format!(
        "reach {:?}",
        session
            .output_time_index()
            .and_then(|times| times.first_cursor_from(0))
    ));
    told
}

/// The segment files a session's spool holds.
fn segments(temp: &kr_ipc::testing::TempHost, session_id: SessionId) -> usize {
    std::fs::read_dir(temp.environment().session_spool(session_id))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "out"))
                .count()
        })
        .unwrap_or(0)
}

/// Makes the write a session owes on another thread, once told to, and says whether it was told
/// before. After ten seconds it makes the write anyway, so that a discard that waited for it ends
/// the case with a failed assertion and not with a hang.
fn make_the_write_when_told(
    write: kr_worker::history::SpoolWrite,
    bytes: &'static [u8],
) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<bool>) {
    let (tell, told) = std::sync::mpsc::channel();
    let making = std::thread::spawn(move || {
        let was_told = told
            .recv_timeout(std::time::Duration::from_secs(10))
            .is_ok();
        assert!(write.perform(bytes));
        was_told
    });
    (tell, making)
}

/// A session that has retained one batch, and owes the write of a second, with privacy mode turned
/// on while that write is in flight. Returns what tells the write to be made.
fn privacy_on_with_a_write_in_flight(
    session: &mut Session,
) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<bool>) {
    session.ingest_output(&[b'x'; 4096]).expect("output");
    let (_, owed) = session
        .ingest_output_deferring_the_spool(&[b'y'; 4096], session.output_read_mark())
        .expect("output");
    let write = owed.expect("the second batch's write to the spool is owed");
    let (tell, making) = make_the_write_when_told(write, &[b'y'; 4096]);
    let enabling = session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    let unfinished = enabling
        .unfinished("history")
        .expect("the removal waits for the write");
    assert_eq!(unfinished.step, kr_worker::privacy::Step::Remove);
    (tell, making)
}

#[test]
fn a_privacy_call_with_a_write_in_flight_returns_and_no_reader_reaches_the_output_it_owes() {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    session.ingest_output(&[b'x'; 4096]).expect("output");
    let before = session.history_page(0, 1 << 20).expect("a page");
    assert_eq!(
        before.bytes.as_slice().len(),
        4096,
        "read until privacy mode"
    );

    let (tell, making) = privacy_on_with_a_write_in_flight(&mut session);
    tell.send(()).expect("the write is waiting to be told");
    assert!(
        making.join().expect("the write is made"),
        "the discard returned before the write was made"
    );
    // The discard is owed, the output is still on the disk, and nothing reads it.
    assert!(!session.reconcile_privacy(&[]).is_complete());
    assert!(segments(&temp, session_id) > 0);
    let owing = told(&session);
    assert!(
        session
            .history_page(0, 1 << 20)
            .expect("a page")
            .bytes
            .as_slice()
            .is_empty(),
        "no retained byte is read while the discard is owed"
    );

    // The next pass of maintenance makes it, and what a reader is told does not change.
    session.collect_expired();
    assert!(session.reconcile_privacy(&[]).is_complete());
    assert_eq!(segments(&temp, session_id), 0);
    assert_eq!(told(&session), owing, "a reader is told the same after it");
}

#[test]
fn a_discard_owed_after_a_write_in_flight_is_made_at_the_next_append() {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    let (tell, making) = privacy_on_with_a_write_in_flight(&mut session);
    tell.send(()).expect("the write is waiting to be told");
    making.join().expect("the write is made");
    assert!(!session.reconcile_privacy(&[]).is_complete());

    session.ingest_output(b"z").expect("output");
    assert!(
        session.reconcile_privacy(&[]).is_complete(),
        "the append made the discard before it appended"
    );
    assert_eq!(segments(&temp, session_id), 0);
    assert_eq!(session.retained_output_bytes(), 0);
}

#[test]
fn a_disable_while_the_write_is_in_flight_is_refused_and_a_later_discard_removes_nothing_new() {
    let (_temp, mut session) = session_on_disk();
    let (tell, making) = privacy_on_with_a_write_in_flight(&mut session);
    let refused = session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect_err("the cleanup is unfinished");
    // The whole refusal, with the reason that the write in flight gives and no other.
    assert_eq!(
        refused.to_string(),
        "the session journal is unavailable: privacy mode is not turned off while its own cleanup \
         is unfinished: this session's retained output is still being written to its spool, so it \
         was left where it was"
    );
    tell.send(()).expect("the write is waiting to be told");
    making.join().expect("the write is made");
    session.collect_expired();
    assert!(session.reconcile_privacy(&[]).is_complete());

    // Released first, the disable goes through, and output kept after it is the new history.
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("the cleanup is finished");
    session.ingest_output(&[b'n'; 1024]).expect("output");
    assert_eq!(session.retained_output_bytes(), 1024);
    // A caller that was waiting for the old write asks again and finds nothing owed.
    session.discard_history_if_owed();
    session.collect_expired();
    assert_eq!(
        session.retained_output_bytes(),
        1024,
        "the new history was not removed"
    );
    assert_eq!(
        session
            .history_page(0, 1 << 20)
            .expect("a page")
            .bytes
            .as_slice(),
        &[b'n'; 1024][..]
    );
}

#[test]
fn a_session_reopened_under_privacy_mode_serves_no_retained_byte_before_its_first_pass() {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    for _ in 0..2 {
        session.ingest_output(&[b'x'; 4096]).expect("output");
    }
    // The removal is refused, so the output stays on the disk when the session ends.
    let spool = temp.environment().session_spool(session_id);
    std::fs::create_dir(spool.join("boundary")).expect("blocks the boundary file");
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    drop(session);
    std::fs::remove_dir(spool.join("boundary")).expect("unblocks it");
    assert!(segments(&temp, session_id) > 0, "the output is still there");

    let journal = temp.environment().journal_database(session_id);
    let mut reopened = Session::open(config_at(&temp, session_id, journal)).expect("opens again");
    assert!(reopened.privacy().is_enabled());
    assert!(
        reopened
            .history_page(0, 1 << 20)
            .expect("a page")
            .bytes
            .as_slice()
            .is_empty(),
        "no retained byte is read before the first pass"
    );
    assert_eq!(reopened.retained_output_bytes(), 0);
    let owing = told(&reopened);
    reopened.collect_expired();
    assert_eq!(segments(&temp, session_id), 0, "the first pass removed it");
    assert_eq!(told(&reopened), owing, "and a reader is told the same");
}

fn damage_privacy(journal: &std::path::Path) {
    assert_eq!(
        rusqlite::Connection::open(journal)
            .expect("journal")
            .execute(
                "UPDATE privacy SET generation = 'unreadable' WHERE id = 1",
                []
            )
            .expect("the record is made unreadable"),
        1
    );
}

// The first read fails during creation. No earlier session ran here.
fn fresh_with_unreadable_privacy() -> (kr_ipc::testing::TempHost, Session, SessionId) {
    let temp = kr_ipc::testing::TempHost::create();
    let id = SessionId::new(kr_ipc::new_uuid());
    let path = temp.environment().journal_database(id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut config = config_at(&temp, id, path);
    // The first two foreground reads must see the same image.
    config.shell.program = "/bin/sleep".to_owned();
    config.shell.arguments = vec!["60".to_owned()];
    let session = Session::open_with_initial_journal(config, |path| {
        drop(kr_worker::journal::Journal::open(path).expect("new journal"));
        damage_privacy(path);
    })
    .expect("session");
    (temp, session, id)
}

fn reopened_with_an_unreadable_privacy_record(
    earlier_output: bool,
) -> (kr_ipc::testing::TempHost, Session, SessionId) {
    let (temp, mut session) = session_on_disk();
    let id = session.id();
    if earlier_output {
        session.ingest_output(&[b'x'; 4096]).expect("output");
    }
    drop(session);
    let journal = temp.environment().journal_database(id);
    damage_privacy(&journal);
    let reopened = Session::open(config_at(&temp, id, journal)).expect("opens again");
    (temp, reopened, id)
}

fn put_the_privacy_record_right(
    temp: &kr_ipc::testing::TempHost,
    session_id: SessionId,
    generation: i64,
    enabled: i64,
) {
    rusqlite::Connection::open(temp.environment().journal_database(session_id))
        .expect("the journal")
        .execute(
            "UPDATE privacy SET generation = ?1, enabled = ?2 WHERE id = 1",
            [generation, enabled],
        )
        .expect("the record is put right");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delayed_name_cannot_outlive_recovery_at_the_same_generation() {
    use std::sync::Arc;
    use std::time::Duration;

    use kr_worker::application::{Following, Producer};

    const BOUND: Duration = Duration::from_secs(30);
    let temp = kr_ipc::testing::TempHost::create();
    let id = SessionId::new(kr_ipc::new_uuid());
    let path = temp.environment().journal_database(id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut config = config_at(&temp, id, path.clone());
    config.shell.program = "/bin/sleep".to_owned();
    config.shell.arguments = vec!["60".to_owned()];
    let mut session = Session::open(config).expect("fresh session");
    session.launch().expect("a healthy start");
    damage_privacy(&path);
    session.repeat_initial_privacy_read_for_test();
    let runtime = Arc::new(
        kr_worker::runtime::SessionRuntime::start(
            session,
            Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("runtime"),
    );
    let producer = Producer::new(Arc::downgrade(&runtime));
    let agents = Arc::new(kr_worker::signals::Agents::new(
        Arc::new(kr_worker::notices::SessionNotices::default()),
        Arc::new(kr_ipc::clock::SystemSharedClock),
    ));
    let mut following = Following::new(Arc::clone(&producer), agents);
    let look = || runtime.session().foreground().expect("foreground");
    assert!(runtime.session().privacy_cleanup_failure().is_some());
    let first = look();
    assert!(first.private);
    assert_eq!(first.generation, PrivacyGeneration::INITIAL);

    let named = producer.wait_for(|app| app.name.is_some());
    tokio::pin!(named);
    tokio::select! {
        biased;
        _ = &mut named => panic!("the watch started with a name"),
        () = std::future::ready(()) => {}
    }
    let (arrived, resume) = producer.pause_before_the_send();
    following.look(Some(&first));
    following.look(Some(&look()));
    tokio::time::timeout(BOUND, arrived)
        .await
        .expect("bounded")
        .expect("before send");
    assert_eq!(
        runtime.session().summary().application.as_deref(),
        Some("sleep")
    );
    assert_eq!(
        runtime.published().latest().application.as_deref(),
        Some("sleep")
    );

    put_the_privacy_record_right(&temp, id, 0, 0);
    runtime.session().collect_expired();
    assert!(runtime.session().privacy_cleanup_failure().is_none());
    assert_eq!(look().generation, first.generation);
    resume.send(()).expect("resume");
    producer.settle();
    let check_names = |expected: Option<&str>| {
        assert_eq!(runtime.session().summary().application.as_deref(), expected);
        let held = runtime.published().answer(runtime.input());
        assert_eq!(held.summary.application.as_deref(), expected);
        assert_eq!(
            producer.application().name.as_deref(),
            expected,
            "late send restored the old name"
        );
    };
    check_names(None);
    following.look(Some(&look()));
    producer.settle();
    check_names(None);
    tokio::select! {
        biased;
        _ = &mut named => panic!("the watch saw a stale name"),
        () = std::future::ready(()) => {}
    }
    following.look(Some(&look()));
    producer.settle();
    check_names(Some("sleep"));
    let observed = tokio::time::timeout(BOUND, named)
        .await
        .expect("fresh name");
    assert_eq!(observed.name.as_deref(), Some("sleep"));
    let (_, gate) = runtime.close(kr_protocol::session::ClosureReason::CloseRequested);
    gate.release();
    tokio::time::timeout(BOUND, runtime.wait_closed())
        .await
        .expect("closed");
}

#[test]
fn a_session_that_cannot_read_its_state_serves_no_byte_and_keeps_its_history_whole_when_it_reads_off()
 {
    let (temp, mut session, session_id) = reopened_with_an_unreadable_privacy_record(true);
    assert!(session.privacy_cleanup_failure().is_some());
    assert!(
        session
            .history_page(0, 1 << 20)
            .expect("a page")
            .bytes
            .as_slice()
            .is_empty(),
        "no retained byte is read while the state cannot be read"
    );
    assert_eq!(session.retained_output_bytes(), 0);
    // A pass that still cannot read it changes nothing.
    session.collect_expired();
    assert!(session.privacy_cleanup_failure().is_some());
    assert!(segments(&temp, session_id) > 0);

    // It reads as off: the history was never private, and it is served whole again.
    put_the_privacy_record_right(&temp, session_id, 0, 0);
    session.collect_expired();
    assert!(session.privacy_cleanup_failure().is_none());
    assert_eq!(
        session
            .history_page(0, 1 << 20)
            .expect("a page")
            .bytes
            .as_slice(),
        &[b'x'; 4096][..],
        "the page gives the bytes it gave before the open"
    );
    assert_eq!(session.retained_output_bytes(), 4096);
}

#[test]
fn a_session_that_reads_its_state_as_off_retains_what_arrives_after_it() {
    let (temp, mut session, session_id) = fresh_with_unreadable_privacy();
    session.ingest_output(b"during").expect("output");
    assert_eq!(
        session.retained_output_bytes(),
        0,
        "nothing is kept while it cannot say"
    );
    put_the_privacy_record_right(&temp, session_id, 0, 0);
    session.collect_expired();
    session.ingest_output(b"after").expect("output");
    assert_eq!(session.retained_output_bytes(), 5);
    assert_eq!(
        session
            .history_page(6, 1 << 20)
            .expect("a page")
            .bytes
            .as_slice(),
        b"after"
    );
}

#[test]
fn a_session_that_cannot_read_its_state_removes_its_history_when_it_reads_on() {
    let (temp, mut session, session_id) = reopened_with_an_unreadable_privacy_record(true);
    assert!(segments(&temp, session_id) > 0);
    put_the_privacy_record_right(&temp, session_id, 1, 1);
    session.collect_expired();
    assert!(session.privacy().is_enabled());
    assert!(session.privacy_cleanup_failure().is_none());
    assert_eq!(segments(&temp, session_id), 0, "the discard ran");
    assert!(
        session
            .history_page(0, 1 << 20)
            .expect("a page")
            .bytes
            .as_slice()
            .is_empty()
    );
}

// ---------------------------------------------------------------------------------------------
// The receipts' fence: no reader is told a settled receipt's content while its removal is owed or
// the privacy state cannot be read, and each outcome is the one a person would get without the wait
// ---------------------------------------------------------------------------------------------

/// What each reader of a receipt's content says of three receipts: the first settled `applied`
/// with a result, the second settled `unknown` and still holds the supersession check back, and
/// the third has only been accepted.
#[derive(Debug, PartialEq, Eq)]
struct ReceiptReads {
    result_of_the_applied: Option<Vec<u8>>,
    intent_of_the_applied: Option<Vec<u8>>,
    intent_of_the_unknown: Option<Vec<u8>>,
    intent_of_the_accepted: Option<Vec<u8>>,
}

/// Puts two settled receipts in the session's journal: applied with a result, and unknown.
fn settle_two_receipts(session: &mut Session) {
    let id = |byte: u8| kr_worker::journal::action_id_from([byte; 16]);
    let now = kr_ipc::now_ms();
    let journal = session.journal_mut().expect("a journal");
    for byte in 1..=2 {
        journal.accept(&submission(byte)).expect("an action");
    }
    for byte in 1..=2 {
        journal
            .mark_dispatching(actor(), id(byte), now)
            .expect("marks");
    }
    journal
        .settle(
            actor(),
            id(1),
            ReceiptState::Applied,
            Some(b"what the action answered"),
            None,
            now,
        )
        .expect("settles");
    journal
        .settle(actor(), id(2), ReceiptState::Unknown, None, None, now)
        .expect("settles unknown");
}

fn what_the_readers_say(journal: &kr_worker::journal::Journal) -> ReceiptReads {
    let id = |byte: u8| kr_worker::journal::action_id_from([byte; 16]);
    let intent = |byte: u8| journal.read_intent(&actor(), id(byte)).expect("reads");
    let offered = std::cell::RefCell::new(Vec::new());
    journal
        .uncertain_for_subject_matching(
            &actor(),
            Method::AgentApprovalRespond,
            Digest256::from_bytes([2; 32]),
            |envelope| {
                offered.borrow_mut().push(envelope.map(<[u8]>::to_vec));
                false
            },
        )
        .expect("the check reads");
    assert_eq!(
        offered.into_inner(),
        vec![intent(2)],
        "the supersession check must see only the visible intent"
    );
    ReceiptReads {
        result_of_the_applied: journal.read_result(&actor(), id(1)).expect("reads"),
        intent_of_the_applied: intent(1),
        intent_of_the_unknown: intent(2),
        intent_of_the_accepted: intent(3),
    }
}

/// Inspect physical rows without passing through the journal's privacy filter.
fn what_the_store_holds(temp: &kr_ipc::testing::TempHost, session_id: SessionId) -> ReceiptReads {
    use rusqlite::OptionalExtension as _;
    let db = rusqlite::Connection::open_with_flags(
        temp.environment().journal_database(session_id),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("journal");
    let bytes = |number: u8, query| {
        let action = kr_worker::journal::action_id_from([number; 16]);
        db.query_row(
            query,
            rusqlite::params![actor().as_str(), action.get().as_bytes().as_slice()],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()
        .expect("raw receipt")
        .flatten()
    };
    let intent = |number| {
        bytes(
            number,
            "SELECT intent FROM receipts WHERE actor_id = ?1 AND action_id = ?2",
        )
    };
    ReceiptReads {
        result_of_the_applied: bytes(
            1,
            "SELECT result FROM results WHERE actor_id = ?1 AND action_id = ?2",
        ),
        intent_of_the_applied: intent(1),
        intent_of_the_unknown: intent(2),
        intent_of_the_accepted: intent(3),
    }
}

/// The reads of a receipt whose content the removal has taken: the result and the envelope of the
/// two settled receipts are gone, the accepted receipt keeps the envelope recovery reads, and the
/// supersession check is offered no envelope.
fn after_the_removal() -> ReceiptReads {
    ReceiptReads {
        result_of_the_applied: None,
        intent_of_the_applied: None,
        intent_of_the_unknown: None,
        intent_of_the_accepted: Some(b"the answer a person typed".to_vec()),
    }
}

/// The reads of a receipt whose content was never private.
fn whole() -> ReceiptReads {
    ReceiptReads {
        result_of_the_applied: Some(b"what the action answered".to_vec()),
        intent_of_the_applied: Some(b"the answer a person typed".to_vec()),
        intent_of_the_unknown: Some(b"the answer a person typed".to_vec()),
        intent_of_the_accepted: Some(b"the answer a person typed".to_vec()),
    }
}

/// A session reopened with its privacy record unreadable and three receipts in its journal.
fn reopened_unreadable_with_receipts() -> (kr_ipc::testing::TempHost, Session, SessionId) {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    settle_two_receipts(&mut session);
    drop(session);
    let journal = temp.environment().journal_database(session_id);
    rusqlite::Connection::open(&journal)
        .expect("the journal")
        .execute(
            "UPDATE privacy SET generation = 'unreadable' WHERE id = 1",
            [],
        )
        .expect("the record is made unreadable");
    let mut reopened = Session::open(config_at(&temp, session_id, journal)).expect("opens again");
    // The open rejects an intent that was accepted and never dispatched, as it does after any
    // restart, so the receipt that is still accepted is made now.
    reopened
        .journal_mut()
        .expect("a journal")
        .accept(&submission(3))
        .expect("an action is accepted");
    (temp, reopened, session_id)
}

fn reads(session: &Session) -> ReceiptReads {
    what_the_readers_say(session.journal().expect("a journal"))
}

#[test]
fn while_the_state_cannot_be_read_no_reader_of_a_receipt_is_told_its_content() {
    let (temp, session, session_id) = reopened_unreadable_with_receipts();
    assert!(session.privacy_cleanup_failure().is_some());
    assert_eq!(what_the_store_holds(&temp, session_id), whole());
    assert_eq!(reads(&session), after_the_removal());
}

#[test]
fn a_state_that_reads_as_off_shows_every_receipt_whole_again() {
    let (temp, mut session, session_id) = reopened_unreadable_with_receipts();
    assert_eq!(reads(&session), after_the_removal());
    put_the_privacy_record_right(&temp, session_id, 0, 0);
    session.collect_expired();
    assert!(session.privacy_cleanup_failure().is_none());
    assert_eq!(reads(&session), whole());
    assert_eq!(what_the_store_holds(&temp, session_id), whole());
}

#[test]
fn a_state_that_reads_as_on_removes_the_content_and_every_reader_agrees() {
    let (temp, mut session, session_id) = reopened_unreadable_with_receipts();
    put_the_privacy_record_right(&temp, session_id, 1, 1);
    session.collect_expired();
    assert!(session.privacy_cleanup_failure().is_none());
    assert_eq!(reads(&session), after_the_removal());
    assert_eq!(
        what_the_store_holds(&temp, session_id),
        after_the_removal(),
        "the store holds what the readers say"
    );
}

#[test]
fn while_the_removal_is_owed_no_reader_of_a_receipt_is_told_its_content_and_the_store_agrees_when_it_is_done()
 {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    settle_two_receipts(&mut session);
    session
        .journal_mut()
        .expect("a journal")
        .accept(&submission(3))
        .expect("an action is accepted");
    // The store refuses to delete a result, so the removal is owed.
    let refusing = rusqlite::Connection::open(temp.environment().journal_database(session_id))
        .expect("the journal");
    refusing
        .execute_batch(
            "CREATE TRIGGER refuse_removal BEFORE DELETE ON results
             BEGIN SELECT RAISE(ABORT, 'the store refuses'); END;",
        )
        .expect("the store is made to refuse");
    let enabling = session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    assert!(enabling.unfinished("receipts").is_some());
    assert_eq!(what_the_store_holds(&temp, session_id), whole());
    assert_eq!(reads(&session), after_the_removal());

    refusing
        .execute_batch("DROP TRIGGER refuse_removal")
        .expect("the store accepts again");
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("the same enabling again");
    assert!(session.reconcile_privacy(&[]).is_complete());
    assert_eq!(reads(&session), after_the_removal());
    assert_eq!(what_the_store_holds(&temp, session_id), after_the_removal());
}

/// A session that could not read its privacy state captures no description facts, and captures
/// them again, into a record of its own, once the state reads as off.
#[test]
fn a_session_that_reads_its_state_as_off_captures_description_facts_again() {
    let (temp, mut session, session_id) = reopened_with_an_unreadable_privacy_record(false);
    let facts = session.description_facts();
    facts.note_intent("a prompt typed while the state cannot be read");
    let unread = facts.read(0, Some(0));
    assert!(unread.private, "the facts say they are private");
    assert!(unread.facts.is_none(), "and hold nothing");

    // The record the state is read from names a generation that is not nought, so that the release
    // shows that it takes the generation that it read.
    put_the_privacy_record_right(&temp, session_id, 7, 0);
    session.collect_expired();
    facts.note_intent("a prompt typed after the state reads as off");
    let read = facts.read(0, Some(7));
    assert!(!read.private, "capture is on again");
    assert_eq!(
        read.privacy_generation, 7,
        "under the generation that was read"
    );
    let record = read
        .facts
        .expect("the new prompt is a fact the description gets");
    assert!(
        format!("{record:?}").contains("after the state reads as off"),
        "{record:?}"
    );
    assert!(
        !format!("{record:?}").contains("cannot be read"),
        "nothing from before the release is brought back: {record:?}"
    );
}

/// A session reopened under privacy mode owes the removal of settled receipts' content until its
/// first pass, and no reader is told of that content meanwhile. No service runs here, so no pass of
/// maintenance does: the fence raised at the open is all that stands between a reader and the
/// content, which the store still holds whole until the pass has run.
#[test]
fn a_session_reopened_under_privacy_mode_serves_no_receipt_content_before_its_first_pass() {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    settle_two_receipts(&mut session);
    drop(session);
    put_the_privacy_record_right(&temp, session_id, 1, 1);
    let journal = temp.environment().journal_database(session_id);
    let mut reopened = Session::open(config_at(&temp, session_id, journal)).expect("opens again");
    reopened
        .journal_mut()
        .expect("a journal")
        .accept(&submission(3))
        .expect("an action is accepted");
    assert!(reopened.privacy().is_enabled());
    assert_eq!(what_the_store_holds(&temp, session_id), whole());
    assert_eq!(reads(&reopened), after_the_removal());

    // The first pass removes what was owed, and the readers say the same afterwards.
    reopened.collect_expired();
    assert_eq!(reads(&reopened), after_the_removal());
    assert_eq!(what_the_store_holds(&temp, session_id), after_the_removal());
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-24.27: the command records of a session
// ---------------------------------------------------------------------------------------------

/// The start time of a command in a case that does not care about the clock: long before any
/// moment a case turns privacy mode off at.
const LONG_AGO: u64 = 1_700_000_000_000;

/// A command block of the line accepted at prompt generation `generation` and stamped
/// `started_at_ms` by the shell: still running when `status` is none, ended with it otherwise.
fn command_block_at(
    session: &Session,
    generation: u64,
    command: &str,
    status: Option<u64>,
    started_at_ms: u64,
) -> kr_protocol::root::RootCommandBlockParams {
    kr_protocol::root::RootCommandBlockParams {
        session_id: session.summary().session_id,
        prompt_generation: kr_protocol::root::PromptGeneration::new(generation),
        command: command.to_owned(),
        started_at_ms: TimestampMs::new(started_at_ms),
        duration_ms: Nullable(status.map(|_| kr_protocol::scalars::DurationMs::new(1))),
        exit_status: Nullable(status.map(kr_protocol::scalars::U64::new)),
        cwd: "/home/a/work".to_owned(),
        cwd_revision: kr_protocol::root::CwdRevision::new(1),
    }
}

/// Has the session take the shell's report of one command, as its hook says it, for a command the
/// shell stamped `started_at_ms`.
fn report_at(
    session: &mut Session,
    generation: u64,
    command: &str,
    status: Option<u64>,
    started_at_ms: u64,
) {
    let block = command_block_at(session, generation, command, status, started_at_ms);
    session.feed_command_block(block);
}

/// Has the session take the shell's report of one command, stamped long ago.
fn report(session: &mut Session, generation: u64, command: &str, status: Option<u64>) {
    report_at(session, generation, command, status, LONG_AGO);
}

/// The moment the session resumed keeping command records, which its last turn-off noted.
fn resumed_at(session: &Session) -> TimestampMs {
    session
        .command_records_resumed_at()
        .expect("the session noted the moment it resumed keeping records")
}

/// A start time that is after `instant` and that the worker's clock has reached: waits, for at
/// most five seconds, until the clock is past it.
fn a_moment_after(instant: TimestampMs) -> u64 {
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let now = kr_ipc::now_ms();
        if now > instant {
            return now.get();
        }
        assert!(
            std::time::Instant::now() < limit,
            "the clock passes {instant:?} within five seconds"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The line and the status of the command the session serves as its last, if it serves one.
fn last_command(session: &Session) -> Option<(String, Option<u64>)> {
    session.last_command_block().map(|block| {
        (
            block.command,
            block.exit_status.0.map(|status| status.get()),
        )
    })
}

/// KR-REQ-24.27: a command typed under privacy mode is not kept, so nothing of it is served while
/// privacy mode is on, and nothing of it once privacy mode is off.
#[test]
fn a_command_typed_under_privacy_mode_is_not_kept_and_is_not_served_after_it() {
    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    report(&mut session, 1, "deploy --token s3cret", None);
    report(&mut session, 1, "deploy --token s3cret", Some(0));
    assert_eq!(
        last_command(&session),
        None,
        "no command is kept while privacy mode is on"
    );

    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");
    assert_eq!(
        last_command(&session),
        None,
        "and nothing of the private period is served once it is off"
    );
}

/// KR-REQ-24.27: retention starts new from the moment privacy mode is off, so a command that
/// started under it and ends after it is not kept.
#[test]
fn a_command_that_started_under_privacy_mode_and_ends_after_it_is_not_kept() {
    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    report(&mut session, 1, "deploy --token s3cret", None);
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");
    report(&mut session, 1, "deploy --token s3cret", Some(0));
    assert_eq!(
        last_command(&session),
        None,
        "the ending of a command that began under privacy mode is not kept"
    );
}

/// KR-REQ-24.27: a report from before the change that arrives after it is dropped: a command that
/// began before privacy mode was turned on, and ends after it is off again, is not kept, because
/// its line was removed when privacy mode turned on.
#[test]
fn a_report_from_before_the_change_is_dropped_when_it_arrives_after_it() {
    let (_temp, mut session) = session_on_disk();
    report(&mut session, 1, "deploy --token s3cret", None);
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");
    report(&mut session, 1, "deploy --token s3cret", Some(0));
    assert_eq!(
        last_command(&session),
        None,
        "the ending of a command whose line was removed does not bring it back"
    );
}

/// The control of the cases above: a command after privacy mode is off is kept as it was before
/// privacy mode was ever on, one entry for the command whose two reports are the same one.
#[test]
fn a_command_after_privacy_mode_is_off_is_kept_as_before() {
    let (_temp, mut session) = session_on_disk();
    report(&mut session, 1, "make install", Some(0));
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");

    let accepted = a_moment_after(resumed_at(&session));
    report_at(&mut session, 2, "cargo test", None, accepted);
    assert_eq!(
        last_command(&session),
        Some(("cargo test".to_owned(), None)),
        "a command that starts after privacy mode is off is kept while it runs"
    );
    report_at(&mut session, 2, "cargo test", Some(0), accepted);
    assert_eq!(
        last_command(&session),
        Some(("cargo test".to_owned(), Some(0))),
        "and its ending replaces it"
    );
}

/// KR-REQ-24.27: a command that fails under privacy mode is still the attention store's to read,
/// once, with its status and nothing of its line or its directory.
#[test]
fn a_failed_command_under_privacy_mode_reaches_the_attention_path_with_its_status_only() {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    report(&mut session, 1, "deploy --token s3cret", None);
    report(&mut session, 1, "deploy --token s3cret", Some(3));
    // The hook says the ending again.
    report(&mut session, 1, "deploy --token s3cret", Some(3));

    let journal = kr_worker::journal::Journal::open_read_only(
        temp.environment().journal_database(session_id),
    )
    .expect("reads the journal");
    let queued: Vec<_> = journal
        .host_events_after(0, 16)
        .expect("the feed reads")
        .into_iter()
        .map(|(_, event)| event)
        .filter(|event| event.kind == kr_worker::journal::COMMAND_COMPLETED)
        .collect();
    assert_eq!(queued.len(), 1, "the failure is queued once: {queued:?}");
    let detail = &queued.first().expect("one event").detail;
    assert!(detail.starts_with("3\n"), "it names the status: {detail:?}");
    assert!(
        !detail.contains("s3cret") && !detail.contains("/home/a/work"),
        "it holds nothing of the line or the directory: {detail:?}"
    );
}

/// KR-REQ-24.27: a command that the records leave out gives the description facts nothing, however
/// late its reports come. After privacy mode is off again, the question and the ending of a
/// command that began under it leave the facts with no program, no directory and no completion.
#[test]
fn a_late_report_of_a_private_command_gives_the_description_facts_nothing() {
    let (_temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    report(&mut session, 1, "deploy --token s3cret", None);
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");

    // The file the shell's search found for the command: this test's own executable.
    let executable = std::env::current_exe()
        .expect("this test's own executable")
        .to_string_lossy()
        .into_owned();
    session.feed_command_resolve(kr_protocol::root::RootCommandResolveParams {
        session_id,
        prompt_generation: kr_protocol::root::PromptGeneration::new(1),
        argv: vec![
            "deploy".to_owned(),
            "--token".to_owned(),
            "s3cret".to_owned(),
        ],
        executable,
        interactive: true,
        cwd: "/home/a/work".to_owned(),
        cwd_revision: kr_protocol::root::CwdRevision::new(1),
    });
    report(&mut session, 1, "deploy --token s3cret", Some(0));

    let facts = session
        .description_facts()
        .read(0, Some(2))
        .facts
        .expect("the facts are read");
    assert_eq!(facts.application.0, None, "no program is named");
    assert_eq!(facts.directory.0, None, "no directory is named");
    assert_eq!(
        facts.completion.0, None,
        "and the late ending is not described"
    );
}

/// KR-REQ-24.27: a command the shell accepted under privacy mode is not kept when its first report
/// comes after privacy mode is off, though the session never saw the line before: its start and its
/// ending are left out by the start time the shell stamped, and the description facts take nothing
/// of it.
#[test]
fn a_private_command_whose_first_report_comes_after_the_turn_off_is_left_out() {
    let (_temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    // The shell stamps the line when its editor accepts it, while privacy mode is on.
    let accepted = kr_ipc::now_ms().get();
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");

    report_at(&mut session, 7, "deploy --token s3cret", None, accepted);
    let executable = std::env::current_exe()
        .expect("this test's own executable")
        .to_string_lossy()
        .into_owned();
    session.feed_command_resolve(kr_protocol::root::RootCommandResolveParams {
        session_id,
        prompt_generation: kr_protocol::root::PromptGeneration::new(7),
        argv: vec!["deploy".to_owned()],
        executable,
        interactive: true,
        cwd: "/home/a/work".to_owned(),
        cwd_revision: kr_protocol::root::CwdRevision::new(1),
    });
    report_at(&mut session, 7, "deploy --token s3cret", Some(0), accepted);

    let facts = session
        .description_facts()
        .read(0, Some(2))
        .facts
        .expect("the facts are read");
    assert_eq!(facts.application.0, None, "no program is named");
    assert_eq!(facts.directory.0, None, "no directory is named");
    assert_eq!(facts.completion.0, None, "and no ending is described");
    assert_eq!(
        last_command(&session),
        None,
        "neither the start nor the ending of the private command is kept"
    );
}

/// KR-REQ-24.27: a command the shell stamped in the very millisecond privacy mode turned off at is
/// not kept: only a start after that moment is.
#[test]
fn a_command_stamped_in_the_millisecond_of_the_turn_off_is_left_out() {
    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");

    let instant = resumed_at(&session);
    report_at(&mut session, 1, "make", None, instant.get());
    assert_eq!(
        last_command(&session),
        None,
        "a command stamped at the moment privacy mode was turned off is left out"
    );
}

/// KR-REQ-24.27: the moment is read where the session resumes keeping records, after the cleanup
/// and the journal's write, so a command the shell accepted while the turn-off was being applied is
/// left out. The journal's write is slowed here, so that the time the turn-off began and the time
/// it took effect are apart.
#[test]
fn a_command_accepted_while_the_turn_off_is_applied_is_left_out() {
    let (temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    // The write of the privacy record runs a bounded search over a table of the case's own: about
    // sixteen million steps, and no more whatever the product does.
    rusqlite::Connection::open(temp.environment().journal_database(session_id))
        .expect("the same database")
        .execute_batch(
            "CREATE TABLE slow_down (n INTEGER);
             WITH RECURSIVE counting(x) AS (
                 SELECT 1 UNION ALL SELECT x + 1 FROM counting WHERE x < 4000
             ) INSERT INTO slow_down SELECT x FROM counting;
             CREATE TRIGGER slow_privacy BEFORE INSERT ON privacy
             BEGIN
                 SELECT count(*) FROM slow_down a, slow_down b WHERE a.n + b.n < 0;
             END;",
        )
        .expect("the store will take its time");

    let began = kr_ipc::now_ms();
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");
    // The case's own reading of how long the call took, not the moment the code under test noted.
    let returned = kr_ipc::now_ms();
    assert!(
        returned.get() >= began.get() + 5,
        "the turn-off took at least five milliseconds, which this case rests on: began {began:?}, \
         returned {returned:?}"
    );

    // A command the shell stamped inside the window, while the turn-off was being applied: two
    // milliseconds after the case read `began`, a value the case owns. The code samples its
    // moment at the top of the turn-off, within microseconds of `began`, which is `began` or
    // `began + 1`, so a moment read there is before this stamp; the moment read where retention
    // resumes is after the slowed write, past this stamp.
    let accepted = began.get() + 2;
    let session_id = session.summary().session_id;
    report_at(&mut session, 1, "deploy --token s3cret", None, accepted);
    session.feed_command_resolve(kr_protocol::root::RootCommandResolveParams {
        session_id,
        prompt_generation: kr_protocol::root::PromptGeneration::new(1),
        argv: vec!["deploy".to_owned()],
        executable: std::env::current_exe()
            .expect("this test's own executable")
            .to_string_lossy()
            .into_owned(),
        interactive: true,
        cwd: "/home/a/work".to_owned(),
        cwd_revision: kr_protocol::root::CwdRevision::new(1),
    });
    report_at(&mut session, 1, "deploy --token s3cret", Some(0), accepted);
    assert_eq!(
        last_command(&session),
        None,
        "a command stamped inside the window of the turn-off is left out, start and end"
    );
    let facts = session
        .description_facts()
        .read(0, Some(2))
        .facts
        .expect("the facts are read");
    assert_eq!(facts.application.0, None, "no program is named");
    assert_eq!(facts.directory.0, None, "no directory is named");
    assert_eq!(facts.completion.0, None, "and no ending is described");

    // Last: the moment the worker noted lies at or after the stamp, which is why the command is
    // left out.
    let instant = resumed_at(&session);
    assert!(
        instant.get() >= accepted,
        "the moment follows the stamp: stamped {accepted}, resumed {instant:?}"
    );
}

/// KR-REQ-24.27: a start the worker's clock has not reached is not a usable start, and the command
/// is left out.
#[test]
fn a_command_stamped_later_than_the_workers_clock_is_left_out() {
    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");

    let an_hour_ahead = a_moment_after(resumed_at(&session)) + 3_600_000;
    report_at(&mut session, 1, "make", None, an_hour_ahead);
    assert_eq!(
        last_command(&session),
        None,
        "a start that lies in the future is left out"
    );
}

/// KR-REQ-24.27: the ending of a command whose start was left out is left out, whatever start time
/// it carries: the line is the session's own mark of what it left out.
#[test]
fn the_end_of_a_command_whose_start_was_left_out_stays_out_whatever_its_stamp_says() {
    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    report(&mut session, 1, "deploy --token s3cret", None);
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");

    let later = a_moment_after(resumed_at(&session));
    report_at(&mut session, 1, "deploy --token s3cret", Some(0), later);
    assert_eq!(
        last_command(&session),
        None,
        "the ending of a command whose start was left out is not kept, whatever its stamp says"
    );
    let facts = session
        .description_facts()
        .read(0, Some(2))
        .facts
        .expect("the facts are read");
    assert_eq!(facts.completion.0, None, "no ending is described");
}

/// KR-REQ-24.27: the ending of a command whose record was removed when privacy mode turned on is
/// left out, whatever start time it carries.
#[test]
fn the_end_of_a_command_removed_at_the_turn_on_stays_out_whatever_its_stamp_says() {
    let (_temp, mut session) = session_on_disk();
    report(&mut session, 1, "deploy --token s3cret", None);
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");

    let later = a_moment_after(resumed_at(&session));
    report_at(&mut session, 1, "deploy --token s3cret", Some(0), later);
    assert_eq!(
        last_command(&session),
        None,
        "the ending of a command removed at the turn-on is not kept, whatever its stamp says"
    );
    let facts = session
        .description_facts()
        .read(0, Some(2))
        .facts
        .expect("the facts are read");
    assert_eq!(facts.completion.0, None, "no ending is described");
}

/// KR-REQ-24.27: a line that was left out leaves out its own reports and no other line's: the next
/// command after the turn-off is kept.
#[test]
fn the_next_line_after_a_line_that_was_left_out_is_kept() {
    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    report(&mut session, 1, "deploy --token s3cret", None);
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");

    let accepted = a_moment_after(resumed_at(&session));
    report_at(&mut session, 2, "make install", None, accepted);
    assert_eq!(
        last_command(&session),
        Some(("make install".to_owned(), None)),
        "the line after a line that was left out is kept"
    );
}

/// KR-REQ-24.27: after privacy mode was turned off, the shell's question for a line that no report
/// announced names no program in the description facts, because the line may be one accepted under
/// privacy mode. The line's own start report, which comes later and is kept, does not give it one.
#[test]
fn a_question_for_an_unannounced_line_names_no_program_after_a_turn_off() {
    let (_temp, mut session) = session_on_disk();
    let session_id = session.summary().session_id;
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");

    let executable = std::env::current_exe()
        .expect("this test's own executable")
        .to_string_lossy()
        .into_owned();
    session.feed_command_resolve(kr_protocol::root::RootCommandResolveParams {
        session_id,
        prompt_generation: kr_protocol::root::PromptGeneration::new(5),
        argv: vec!["make".to_owned()],
        executable,
        interactive: true,
        cwd: "/home/a/work".to_owned(),
        cwd_revision: kr_protocol::root::CwdRevision::new(1),
    });
    let accepted = a_moment_after(resumed_at(&session));
    report_at(&mut session, 5, "make", None, accepted);

    assert_eq!(
        last_command(&session),
        Some(("make".to_owned(), None)),
        "the control: the line's own report is after the turn-off, so it is kept"
    );
    let facts = session
        .description_facts()
        .read(0, Some(2))
        .facts
        .expect("the facts are read");
    assert_eq!(
        facts.directory.0.as_deref(),
        Some("work"),
        "the control: the facts describe the kept command"
    );
    assert_eq!(
        facts.application.0, None,
        "the early question names no program for the line"
    );
}

/// KR-REQ-24.27: a session that cannot read whether privacy mode is on keeps no command record,
/// and a command it left out while it could not say stays out when its state is read as off.
#[test]
fn a_session_that_cannot_read_its_state_keeps_no_command_and_one_it_left_out_stays_out() {
    let (temp, mut session, session_id) = reopened_with_an_unreadable_privacy_record(false);
    report(&mut session, 1, "deploy --token s3cret", None);
    assert_eq!(
        last_command(&session),
        None,
        "nothing is kept while the state cannot be read"
    );

    // The state reads as off: the next pass of the host's own upkeep finds it.
    put_the_privacy_record_right(&temp, session_id, 0, 0);
    session.collect_expired();
    assert!(session.privacy_cleanup_failure().is_none());
    report(&mut session, 1, "deploy --token s3cret", Some(0));
    assert_eq!(
        last_command(&session),
        None,
        "the ending of the command left out is not kept once the state reads as off"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_off_launch_owns_its_first_command_before_the_first_notice() {
    let temp = kr_ipc::testing::TempHost::create();
    let id = SessionId::new(kr_ipc::new_uuid());
    let path = temp.environment().journal_database(id);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("journal directory");
    let runtime = start_printing(&temp, id, path, launched(2, false)).expect("fresh launch");
    screen_shows(&runtime, "printed before any notice").await;
    {
        let mut session = runtime.session();
        let recorded = session.journal().unwrap().read_privacy().unwrap().unwrap();
        assert_eq!(recorded.generation, 2, "off launch missed its generation");
        assert!(!recorded.enabled);
        assert_eq!((recorded.questions_head, recorded.host_events_head), (0, 0));
        let facts = session.description_facts();
        assert_eq!(facts.read(0, None).privacy_generation, 2);
        report(&mut session, 1, "assistant", None);
        session.feed_command_resolve(kr_protocol::root::RootCommandResolveParams {
            session_id: id,
            prompt_generation: kr_protocol::root::PromptGeneration::new(1),
            argv: vec!["assistant".to_owned()],
            executable: "/bin/sh".to_owned(),
            interactive: true,
            cwd: "/".to_owned(),
            cwd_revision: kr_protocol::root::CwdRevision::new(1),
        });
        #[cfg(unix)]
        let foreground = session.foreground().expect("foreground before the notice");
        session.set_application(Some("assistant".to_owned()));
        let before = facts.read(0, None);
        assert_eq!(
            session
                .disable_privacy(PrivacyGeneration::new(2))
                .expect("same notice"),
            None
        );
        assert_eq!(
            session.command_records_resumed_at(),
            None,
            "first command cut off"
        );
        assert_eq!(last_command(&session), Some(("assistant".to_owned(), None)));
        assert_eq!(session.summary().application.as_deref(), Some("assistant"));
        #[cfg(unix)]
        {
            let again = session.foreground().expect("foreground after the notice");
            assert!(!foreground.answered.is_empty());
            assert_eq!(again.answered, foreground.answered);
            assert_eq!(again.generation.get(), 2);
            assert!(!again.private);
        }
        assert_eq!(facts.read(0, None), before);
        assert_eq!(
            session.journal().unwrap().read_privacy().unwrap(),
            Some(recorded)
        );
        assert!(session.retained_output_bytes() > 0);
    }
    end(&runtime).await;
}

#[test]
fn a_later_off_notice_withholds_content_without_inventing_a_transition() {
    let (temp, mut session) = session_on_disk();
    let id = session.id();
    session
        .enable_privacy(PrivacyGeneration::new(3), &mut [])
        .unwrap();
    session.disable_privacy(PrivacyGeneration::new(4)).unwrap();
    let started = a_moment_after(resumed_at(&session));
    report_at(&mut session, 1, "assistant", None, started);
    session.set_application(Some("assistant".to_owned()));
    session.ingest_output(b"earlier output").expect("output");
    settle_two_receipts(&mut session);
    session
        .journal_mut()
        .unwrap()
        .accept(&submission(3))
        .unwrap();
    assert!(last_command(&session).is_some());
    assert_eq!(reads(&session), whole());
    let recorded = session.journal().unwrap().read_privacy().unwrap().unwrap();
    assert_eq!(recorded.generation, 4);
    for generation in [6, 6, 4] {
        assert!(
            session
                .disable_privacy(PrivacyGeneration::new(generation))
                .is_err(),
            "worker acknowledged an unexplained release"
        );
        session.collect_expired();
        assert_eq!(session.privacy().generation().get(), 4);
        assert_eq!(
            session.journal().unwrap().read_privacy().unwrap(),
            Some(recorded)
        );
        assert_eq!(session.retained_output_bytes(), 0, "old output visible");
        assert!(last_command(&session).is_none(), "old command visible");
        assert!(session.summary().application.is_none());
        assert!(session.description_facts().read(0, None).private);
        assert_eq!(reads(&session), after_the_removal());
        assert_eq!(what_the_store_holds(&temp, id), whole());
        assert!(segments(&temp, id) > 0);
        assert!(!session.reconcile_privacy(&[]).is_complete());
        session.ingest_output(b"unresolved").expect("output");
    }
    assert!(
        session
            .enable_privacy(PrivacyGeneration::new(5), &mut [])
            .is_err()
    );
    session
        .enable_privacy(PrivacyGeneration::new(7), &mut [])
        .expect("actual enable");
    assert_eq!(what_the_store_holds(&temp, id), after_the_removal());
    assert_eq!(segments(&temp, id), 0);
    session
        .disable_privacy(PrivacyGeneration::new(8))
        .expect("release");
    session.ingest_output(b"fresh").expect("output");
    assert_eq!(session.retained_output_bytes(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recovered_off_launch_requires_the_recorded_generation() {
    let (temp, mut session) = session_on_disk();
    let id = session.id();
    let path = temp.environment().journal_database(id);
    session
        .enable_privacy(PrivacyGeneration::new(3), &mut [])
        .unwrap();
    session.disable_privacy(PrivacyGeneration::new(4)).unwrap();
    session.ingest_output(b"keep").expect("output");
    let original = session.journal().unwrap().read_privacy().unwrap();
    drop(session);
    for privacy in [
        launched(4, false),
        launched(6, false),
        launched(2, false),
        launched(5, true),
    ] {
        refuse_root(&temp, id, privacy).await;
        assert_spool(&temp, id, b"keep");
        let journal = kr_worker::journal::Journal::open_read_only(&path).unwrap();
        assert_eq!(journal.read_privacy().unwrap(), original);
        assert!(journal.read_closure(id).unwrap().is_none());
    }
    for generation in [6, 2, 4] {
        let mut recovered = Session::open(config_at(&temp, id, path.clone())).expect("recovery");
        let applied = recovered.take_launch_privacy(&launched(generation, false));
        if generation == 4 {
            applied.expect("matching recovery");
            assert_eq!(
                recovered.history_page(0, 4).unwrap().bytes.as_slice(),
                b"keep"
            );
        } else {
            assert!(
                applied.is_err(),
                "recovery ignored conflicting off generation"
            );
        }
        assert_eq!(
            recovered.journal().unwrap().read_privacy().unwrap(),
            original
        );
        assert!(
            recovered.ingest_output(b"new").is_err(),
            "recovery accepted new bytes"
        );
        assert_spool(&temp, id, b"keep");
    }
    damage_privacy(&path);
    refuse_root(&temp, id, launched(4, false)).await;
    assert_spool(&temp, id, b"keep");
    let mut recovered = Session::open(config_at(&temp, id, path)).expect("recovery");
    assert!(recovered.privacy_cleanup_failure().is_some());
    assert_eq!(recovered.retained_output_bytes(), 0);
    put_the_privacy_record_right(&temp, id, 4, 0);
    recovered.collect_expired();
    assert_eq!(
        recovered.history_page(0, 4).unwrap().bytes.as_slice(),
        b"keep"
    );
}

#[test]
fn a_repaired_off_record_must_match_the_unreadable_launch() {
    let (temp, mut session, id) = reopened_with_an_unreadable_privacy_record(true);
    session
        .take_launch_privacy(&launched(2, false))
        .expect("degraded launch");
    put_the_privacy_record_right(&temp, id, 0, 0);
    session.collect_expired();
    assert_eq!(
        session.retained_output_bytes(),
        0,
        "stale recovery released history"
    );
    assert!(session.disable_privacy(PrivacyGeneration::new(2)).is_err());
    assert!(segments(&temp, id) > 0);
    settle_two_receipts(&mut session);
    let stored = what_the_store_holds(&temp, id);
    assert!(
        stored.result_of_the_applied.is_none(),
        "unresolved settlement retained content"
    );
    assert!(stored.intent_of_the_unknown.is_none());
    put_the_privacy_record_right(&temp, id, 2, 0);
    session.collect_expired();
    assert_eq!(session.privacy().generation().get(), 2);
    assert_eq!(session.retained_output_bytes(), 4096);
    assert!(session.privacy_cleanup_failure().is_none());
}

#[test]
fn a_missing_privacy_row_is_not_a_fresh_session() {
    let (temp, mut session) = session_on_disk();
    let id = session.id();
    let path = temp.environment().journal_database(id);
    session.ingest_output(b"kept").expect("output");
    drop(session);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DELETE FROM privacy")
        .unwrap();
    let mut session = Session::open(config_at(&temp, id, path)).unwrap();
    session.collect_expired();
    assert_eq!(
        session.retained_output_bytes(),
        0,
        "missing record released history"
    );
    assert!(session.disable_privacy(PrivacyGeneration::INITIAL).is_err());
    assert!(segments(&temp, id) > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_journal_cannot_vouch_for_an_existing_spool() {
    let temp = kr_ipc::testing::TempHost::create();
    let id = SessionId::new(kr_ipc::new_uuid());
    let path = temp.environment().journal_database(id);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("journal directory");
    let mut config = config_at(&temp, id, path.clone());
    config.journal_path = None;
    let mut session = Session::open(config).expect("old spool");
    session.ingest_output(b"earlier output").expect("output");
    drop(session);
    refuse_root(&temp, id, launched(2, false)).await;
    assert!(!path.exists(), "orphan acquired a journal");
    assert_spool(&temp, id, b"earlier output");
    let mut session = Session::open(config_at(&temp, id, path.clone())).expect("store recovery");
    session.collect_expired();
    assert_eq!(session.retained_output_bytes(), 0, "orphaned spool visible");
    assert!(session.disable_privacy(PrivacyGeneration::new(2)).is_err());
    assert!(segments(&temp, id) > 0);
    assert!(!path.exists());
    assert_spool(&temp, id, b"earlier output");
}

#[test]
fn a_private_recovery_finishes_cleanup_before_recording_the_launch_release() {
    let (temp, mut session) = session_on_disk();
    let id = session.id();
    let path = temp.environment().journal_database(id);
    session.ingest_output(b"private").expect("output");
    let boundary = temp.environment().session_spool(id).join("boundary");
    std::fs::create_dir(&boundary).expect("blocks discard");
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .unwrap();
    drop(session);
    let mut session = Session::open(config_at(&temp, id, path.clone())).expect("recover");
    assert!(
        session.take_launch_privacy(&launched(2, false)).is_err(),
        "release ignored unfinished discard"
    );
    std::fs::remove_dir(boundary).expect("allow discard");
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TRIGGER stop_release BEFORE INSERT ON privacy BEGIN SELECT RAISE(ABORT, 'refused'); END;").unwrap();
    assert!(session.take_launch_privacy(&launched(2, false)).is_err());
    assert!(session.privacy().is_enabled());
    assert!(
        session
            .journal()
            .unwrap()
            .read_privacy()
            .unwrap()
            .unwrap()
            .enabled
    );
    db.execute_batch("DROP TRIGGER stop_release").unwrap();
    session
        .take_launch_privacy(&launched(2, false))
        .expect("release after cleanup");
    assert!(!session.privacy().is_enabled());
    assert_eq!(segments(&temp, id), 0);
}

#[test]
fn a_late_enable_does_not_overwrite_a_repaired_newer_record() {
    let (temp, mut session, id) = reopened_with_an_unreadable_privacy_record(true);
    session
        .take_launch_privacy(&launched(2, false))
        .expect("degraded launch");
    put_the_privacy_record_right(&temp, id, 4, 0);
    assert!(
        session
            .enable_privacy(PrivacyGeneration::new(3), &mut [])
            .is_err(),
        "late enable replaced the recovered record"
    );
    assert_eq!(
        session
            .journal()
            .unwrap()
            .read_privacy()
            .unwrap()
            .unwrap()
            .generation,
        4
    );
    session.collect_expired();
    assert_eq!(session.retained_output_bytes(), 0);
    session
        .disable_privacy(PrivacyGeneration::new(4))
        .expect("matching notice");
    assert_eq!(session.retained_output_bytes(), 4096);
}

fn marker_config(temp: &kr_ipc::testing::TempHost, id: SessionId) -> SessionConfig {
    let mut config = config_at(temp, id, temp.environment().journal_database(id));
    let marker = kr_worker::testing::shell_quoted(&temp.root().join("second-shell"));
    config.shell =
        kr_worker::testing::posix_script(&format!("printf started > {marker}; sleep 30"));
    config
}

async fn refuse_root(
    temp: &kr_ipc::testing::TempHost,
    id: SessionId,
    privacy: kr_protocol::worker::PrivacyLaunch,
) {
    let failure = match launch(marker_config(temp, id), privacy) {
        Err(failure) => failure,
        Ok(runtime) => {
            end(&runtime).await;
            panic!("occupied session started another shell");
        }
    };
    assert!(!failure.shell_may_run && failure.closure.is_none());
    assert!(!temp.root().join("second-shell").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_launch_cannot_recover_or_replace_the_original_journal() {
    let (temp, mut session) = session_on_disk();
    let id = session.id();
    let pending = submission(31);
    session.journal_mut().unwrap().accept(&pending).unwrap();
    let journal = session.journal().unwrap();
    let original = journal.read_privacy().unwrap();
    let before = journal.read(actor(), pending.action_id).unwrap().unwrap();
    drop(session);
    std::fs::remove_dir_all(temp.environment().session_spool(id)).expect("lost spool");
    refuse_root(&temp, id, launched(0, false)).await;
    assert!(
        !temp.environment().session_spool(id).exists(),
        "a journal alone precludes a new execution"
    );
    let journal =
        kr_worker::journal::Journal::open_read_only(temp.environment().journal_database(id))
            .unwrap();
    assert_eq!(journal.read_privacy().unwrap(), original);
    assert_eq!(
        journal.read(actor(), pending.action_id).unwrap(),
        Some(before)
    );
    assert!(journal.read_session(id).unwrap().is_none());
    assert!(journal.read_closure(id).unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_existing_spool_is_not_a_new_execution_even_at_zero() {
    let temp = kr_ipc::testing::TempHost::create();
    let id = SessionId::new(kr_ipc::new_uuid());
    let path = temp.environment().journal_database(id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let spool = temp.environment().session_spool(id);
    std::fs::create_dir_all(&spool).unwrap();
    refuse_root(&temp, id, launched(0, false)).await;
    assert!(!path.exists());
    std::fs::write(spool.join("boundary"), b"broken").unwrap();
    refuse_root(&temp, id, launched(0, false)).await;
    assert_eq!(std::fs::read(spool.join("boundary")).unwrap(), b"broken");
    assert!(!path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runtime_cannot_restart_a_zero_output_session() {
    let (temp, session) = session_on_disk();
    let id = session.id();
    drop(session);
    let result = kr_worker::runtime::start(
        marker_config(&temp, id),
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    );
    if let Ok(runtime) = result {
        end(&runtime).await;
        panic!("runtime restarted an existing session");
    }
    assert!(!temp.root().join("second-shell").exists());
}

#[test]
fn a_session_opened_for_recovery_cannot_launch_a_shell() {
    let (temp, session) = session_on_disk();
    let id = session.id();
    drop(session);
    let mut recovered = Session::open(marker_config(&temp, id)).unwrap();
    if recovered.launch().is_ok() {
        recovered.end_launched_shell(std::time::Duration::from_secs(10));
        panic!("recovery allowed a second root");
    }
    assert!(recovered.closure().is_none());
    assert!(!temp.root().join("second-shell").exists());
}

fn assert_spool(temp: &kr_ipc::testing::TempHost, id: SessionId, expected: &[u8]) {
    use kr_worker::history::{OutputHistory, SpoolLayout};
    let history =
        OutputHistory::read_spool(temp.environment().session_spool(id), SpoolLayout::DEFAULT)
            .expect("archive");
    assert_eq!(history.next_cursor(), expected.len() as u64);
    assert_eq!(history.page(0, 4096).unwrap().bytes.as_slice(), expected);
    assert!(
        history
            .page(history.next_cursor(), 1)
            .unwrap()
            .bytes
            .as_slice()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_discard_boundary_does_not_start_a_new_stream() {
    let (temp, mut session) = session_on_disk();
    let id = session.id();
    session.ingest_output(b"keep").unwrap();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .unwrap();
    assert_eq!(segments(&temp, id), 0);
    drop(session);
    refuse_root(&temp, id, launched(1, true)).await;
    let path = temp.environment().journal_database(id);
    let mut recovered = Session::open(config_at(&temp, id, path)).expect("recovery");
    assert_eq!(recovered.output_cursor(), 4);
    assert_eq!(recovered.retained_output_bytes(), 0);
    assert!(recovered.ingest_output(b"NEXT").is_err());
    assert_eq!(recovered.output_cursor(), 4);
    assert!(recovered.privacy().is_enabled());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_new_session_receives_the_next_shell_output() {
    let (temp, mut previous) = session_on_disk();
    previous.ingest_output(b"old").unwrap();
    let earlier = previous.id();
    drop(previous);
    refuse_root(&temp, earlier, launched(0, false)).await;
    let id = SessionId::new(kr_ipc::new_uuid());
    let resume = temp.root().join("resume");
    let mut config = marker_config(&temp, id);
    let marker = kr_worker::testing::shell_quoted(&temp.root().join("second-shell"));
    let go = kr_worker::testing::shell_quoted(&resume);
    config.shell = kr_worker::testing::posix_script(&format!(
        "printf started > {marker}; printf keep; n=0; while [ ! -f {go} ] && [ $n -lt 300 ]; do sleep 0.1; n=$((n+1)); done; [ -f {go} ] && printf NEXT-7f31; sleep 30"
    ));
    let runtime = launch(config, launched(2, false)).expect("fresh");
    screen_shows(&runtime, "keep").await;
    assert_eq!(
        std::fs::read(temp.root().join("second-shell")).unwrap(),
        b"started"
    );
    #[cfg(unix)]
    assert_eq!(runtime.session().output_cursor(), 4);
    let identity = runtime.session().root_identity().expect("root");
    std::fs::write(resume, b"go").unwrap();
    screen_shows(&runtime, "keepNEXT-7f31").await;
    {
        let session = runtime.session();
        assert_eq!(session.root_identity().unwrap(), identity);
        #[cfg(unix)]
        {
            assert_eq!(
                session.history_page(4, 4096).unwrap().bytes.as_slice(),
                b"NEXT-7f31"
            );
            assert_eq!(session.output_cursor(), 13);
            assert_eq!(session.engine().settled_cursor(), 13);
            assert_eq!(session.engine().output_cursor(), 13);
        }
    }
    end(&runtime).await;
    assert_spool(&temp, earlier, b"old");
    let path = temp.environment().journal_database(id);
    let read_closure = || {
        kr_worker::journal::Journal::open_read_only(&path)
            .unwrap()
            .read_closure(id)
            .unwrap()
            .expect("closure")
    };
    let original = read_closure();
    drop(runtime);
    std::fs::remove_file(temp.root().join("second-shell")).unwrap();
    refuse_root(&temp, id, launched(2, false)).await;
    assert_eq!(read_closure(), original);
}

#[test]
fn an_initial_journal_fixture_cannot_run_over_an_old_identity() {
    let (temp, session) = session_on_disk();
    let id = session.id();
    drop(session);
    assert!(
        Session::open_with_initial_journal(marker_config(&temp, id), |_| panic!(
            "old journal reached the callback"
        ))
        .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_journal_sidecar_alone_blocks_a_new_execution() {
    for suffix in ["-wal", "-shm", "-journal"] {
        let temp = kr_ipc::testing::TempHost::create();
        let id = SessionId::new(kr_ipc::new_uuid());
        let path = temp.environment().journal_database(id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        std::fs::write(&sidecar, b"earlier").unwrap();
        refuse_root(&temp, id, launched(0, false)).await;
        assert!(
            !path.exists() && !temp.environment().session_spool(id).exists(),
            "sidecar was treated as new"
        );
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"earlier");
    }
}

#[test]
fn a_recovered_session_cannot_feed_output_or_start_the_runtime() {
    let (temp, session) = session_on_disk();
    let id = session.id();
    drop(session);
    let mut session = Session::open(marker_config(&temp, id)).unwrap();
    assert!(
        session.ingest_output(b"new").is_err(),
        "recovery accepted new bytes"
    );
    assert_eq!(session.output_cursor(), 0);
    assert!(session.engine().visible_text().lines.is_empty());
    assert!(
        kr_worker::runtime::SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock)
        )
        .is_err()
    );
    assert_spool(&temp, id, b"");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_orphaned_output_index_still_identifies_an_execution() {
    let temp = kr_ipc::testing::TempHost::create();
    let id = SessionId::new(kr_ipc::new_uuid());
    let env = temp.environment();
    let index = env.session_output_times(id);
    let times = kr_worker::output_times::TimeIndex::new(&index);
    times.note(0, 4, 1000, true, kr_ipc::clock::boot_elapsed_ms());
    times.flush().expect("publish the old index");
    drop(times);
    let before = std::fs::read(&index).unwrap();
    assert!(!env.session_spool(id).exists() && !env.journal_database(id).exists());
    refuse_root(&temp, id, launched(0, false)).await;
    assert!(
        !env.session_spool(id).exists() && !env.journal_database(id).exists(),
        "output index was checked too late"
    );
    assert_eq!(std::fs::read(&index).unwrap(), before);
    let marks = kr_worker::output_times::read(&index, 0, 4, 1).expect("original times");
    assert_eq!(marks.marks.len(), 1);
    let mark = &marks.marks[0];
    assert_eq!((mark.from, mark.to, mark.at_ms), (0, 4, 1000));
    let mut recovered = Session::open(marker_config(&temp, id)).expect("store recovery");
    assert!(
        recovered.ingest_output(b"new").is_err(),
        "orphaned time index accepted new output"
    );
    assert!(recovered.launch().is_err());
    assert!(recovered.journal().is_none());
    assert!(!env.journal_database(id).exists());
    assert_eq!(std::fs::read(&index).unwrap(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_output_index_sidecar_is_enough_to_refuse_execution() {
    for suffix in ["-wal", "-shm", "-journal", ".new", ".new-journal"] {
        let temp = kr_ipc::testing::TempHost::create();
        let id = SessionId::new(kr_ipc::new_uuid());
        let env = temp.environment();
        let index = env.session_output_times(id);
        std::fs::create_dir_all(index.parent().unwrap()).unwrap();
        let mut sidecar = index.as_os_str().to_owned();
        sidecar.push(suffix);
        std::fs::write(&sidecar, b"saved").unwrap();
        refuse_root(&temp, id, launched(0, false)).await;
        assert!(
            !index.exists()
                && !env.journal_database(id).exists()
                && !env.session_spool(id).exists()
        );
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"saved");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_session_ignores_other_output_indexes_and_records_its_own() {
    let temp = kr_ipc::testing::TempHost::create();
    let env = temp.environment();
    let id = SessionId::new(kr_ipc::new_uuid());
    let path = env.journal_database(id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let other = env.session_output_times(SessionId::new(kr_ipc::new_uuid()));
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, b"another session").unwrap();
    let runtime =
        start_printing(&temp, id, path.clone(), launched(2, false)).expect("fresh launch");
    screen_shows(&runtime, "printed before any notice").await;
    end(&runtime).await;
    drop(runtime);
    let index = env.session_output_times(id);
    let recorded = kr_worker::output_times::read(&index, 0, 1, 1).expect("times recorded");
    assert_eq!(recorded.marks.len(), 1);
    let session = Session::open(config_at(&temp, id, path)).expect("archive");
    assert!(
        session
            .history_page(0, 4096)
            .unwrap()
            .bytes
            .as_slice()
            .windows(7)
            .any(|bytes| bytes == b"printed")
    );
    assert_eq!(
        kr_worker::output_times::read(&index, 0, 1, 1).unwrap(),
        recorded
    );
    assert_eq!(std::fs::read(&other).unwrap(), b"another session");
}

fn check_settlement_storage(temp: &kr_ipc::testing::TempHost, session: &mut Session, retain: bool) {
    let path = temp.environment().journal_database(session.id());
    let stored = rusqlite::Connection::open(&path).expect("journal");
    let journal = session.journal_mut().expect("journal");
    for (how, action, state, has_result) in settle_every_way(journal) {
        let receipt = journal
            .read(actor(), action)
            .expect("read")
            .expect("receipt");
        assert_eq!(receipt.state, state, "{how}");
        assert_eq!(receipt.action_id, action);
        let visible: (bool, bool) = stored
            .query_row(
                "SELECT intent IS NOT NULL, EXISTS (
                SELECT 1 FROM results WHERE results.actor_id = receipts.actor_id
                    AND results.action_id = receipts.action_id)
             FROM receipts WHERE actor_id = ?1 AND action_id = ?2",
                rusqlite::params![actor().as_str(), action.get().as_bytes().as_slice()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("committed columns");
        assert_eq!(
            visible,
            (retain, retain && has_result),
            "wrong retained content for {how}"
        );
    }
}

#[test]
fn missing_privacy_during_settlement_keeps_only_metadata() {
    for enable in [true, false] {
        let (temp, mut session) = session_on_disk();
        if enable {
            session
                .enable_privacy(PrivacyGeneration::new(1), &mut [])
                .expect("enable");
            assert!(session.privacy_cleanup_failure().is_none());
        }
        let path = temp.environment().journal_database(session.id());
        rusqlite::Connection::open(path)
            .expect("journal")
            .execute_batch("DELETE FROM privacy")
            .expect("remove row");
        check_settlement_storage(&temp, &mut session, false);
    }
}

#[test]
fn a_completed_cleanup_keeps_the_private_settlement_fence_until_release() {
    let (temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enable");
    assert!(session.privacy_cleanup_failure().is_none());
    let path = temp.environment().journal_database(session.id());
    let db = rusqlite::Connection::open(path).expect("journal");
    db.execute_batch("UPDATE privacy SET enabled=0")
        .expect("contradictory off");
    check_settlement_storage(&temp, &mut session, false);
    db.execute_batch("UPDATE privacy SET enabled=1")
        .expect("restore");
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("release");
    let journal = session.journal_mut().expect("journal");
    let new = submission(6);
    journal.accept(&new).expect("accepted");
    journal
        .mark_dispatching(actor(), new.action_id, kr_ipc::now_ms())
        .expect("dispatch");
    journal
        .settle(
            actor(),
            new.action_id,
            ReceiptState::Applied,
            Some(b"new result"),
            None,
            kr_ipc::now_ms(),
        )
        .expect("settled");
    assert_eq!(
        journal
            .read_result(&actor(), new.action_id)
            .expect("result"),
        Some(b"new result".to_vec()),
        "fresh result withheld"
    );
}

#[test]
fn invalid_privacy_during_settlement_is_not_an_off_record() {
    for sql in [
        "UPDATE privacy SET generation='unreadable'",
        "UPDATE privacy SET generation=-1",
        "UPDATE privacy SET enabled='unknown'",
        "UPDATE privacy SET recorded_at_ms=-1",
        "UPDATE privacy SET questions_head=-1",
        "UPDATE privacy SET host_events_head='invalid'",
    ] {
        let (temp, mut session) = session_on_disk();
        let path = temp.environment().journal_database(session.id());
        rusqlite::Connection::open(path)
            .expect("journal")
            .execute_batch(sql)
            .expect("corrupt row");
        check_settlement_storage(&temp, &mut session, false);
    }
}

#[test]
fn receipt_readers_hide_old_content_during_a_dispute_and_keep_pending_intents() {
    let (temp, mut session) = session_on_disk();
    settle_two_receipts(&mut session);
    let path = temp.environment().journal_database(session.id());
    let journal = session.journal_mut().expect("journal");
    journal.accept(&submission(3)).expect("accepted");
    let pending = submission(4);
    journal.accept(&pending).expect("accepted");
    journal
        .mark_dispatching(actor(), pending.action_id, kr_ipc::now_ms())
        .expect("dispatching");
    assert_eq!(reads(&session), whole());
    let db = rusqlite::Connection::open(&path).expect("journal");
    for change in [
        "UPDATE privacy SET generation='bad'",
        "UPDATE privacy SET generation=1, enabled=1",
        "DELETE FROM privacy",
    ] {
        db.execute_batch(change).expect("dispute");
        assert_eq!(
            reads(&session),
            after_the_removal(),
            "reader disclosed previous content"
        );
        let reopened = kr_worker::journal::Journal::open_read_only(&path).expect("open again");
        assert_eq!(
            what_the_readers_say(&reopened),
            after_the_removal(),
            "reopening disclosed content"
        );
        assert_eq!(
            reopened
                .read_intent(&actor(), pending.action_id)
                .expect("intent")
                .as_ref(),
            Some(&pending.intent)
        );
    }
    db.execute_batch("INSERT INTO privacy (id,generation,enabled,recorded_at_ms) VALUES (1,0,0,0)")
        .expect("restore");
    assert_eq!(
        reads(&session),
        whole(),
        "dispute destroyed earlier content"
    );
}

#[test]
fn a_damaged_enable_does_not_authorise_deletion_when_the_session_reopens() {
    for invalid in [
        "recorded_at_ms=-1",
        "questions_head=-1",
        "host_events_head=-1",
    ] {
        let (temp, mut session) = session_on_disk();
        let id = session.id();
        let path = temp.environment().journal_database(id);
        settle_two_receipts(&mut session);
        drop(session);
        let db = rusqlite::Connection::open(&path).expect("journal");
        db.execute_batch(&format!(
            "UPDATE privacy SET enabled=1, generation=1, {invalid}"
        ))
        .expect("damage");
        let mut reopened = Session::open(config_at(&temp, id, path)).expect("maintenance");
        reopened.collect_expired();
        assert!(
            reopened.privacy_cleanup_failure().is_some(),
            "invalid enable authorised cleanup"
        );
        let original = what_the_store_holds(&temp, id);
        assert_eq!(
            original.result_of_the_applied,
            whole().result_of_the_applied
        );
        assert_eq!(
            original.intent_of_the_unknown,
            whole().intent_of_the_unknown
        );
    }
}

#[test]
fn editing_an_off_record_cannot_authorise_a_disputed_release() {
    let (temp, mut session) = session_on_disk();
    let id = session.id();
    session
        .enable_privacy(PrivacyGeneration::new(3), &mut [])
        .expect("enable");
    session
        .disable_privacy(PrivacyGeneration::new(4))
        .expect("release");
    session.ingest_output(b"public").expect("output");
    settle_two_receipts(&mut session);
    session
        .disable_privacy(PrivacyGeneration::new(6))
        .expect_err("missed enabling");
    put_the_privacy_record_right(&temp, id, 6, 0);
    session.collect_expired();
    assert_eq!(
        session.retained_output_bytes(),
        0,
        "edited off record released output"
    );
    assert!(
        session.disable_privacy(PrivacyGeneration::new(6)).is_err(),
        "acknowledged a disputed release"
    );
    assert!(reads(&session).result_of_the_applied.is_none());
    assert_eq!(
        what_the_store_holds(&temp, id).result_of_the_applied,
        whole().result_of_the_applied
    );
    assert!(segments(&temp, id) > 0);
    assert!(
        session
            .enable_privacy(PrivacyGeneration::new(5), &mut [])
            .is_err()
    );
    put_the_privacy_record_right(&temp, id, 7, 1);
    session.collect_expired();
    assert!(
        segments(&temp, id) > 0,
        "an edited on row authorised cleanup"
    );
    assert!(!session.privacy().is_enabled());
    session
        .enable_privacy(PrivacyGeneration::new(7), &mut [])
        .expect("actual enable");
    assert!(
        what_the_store_holds(&temp, id)
            .result_of_the_applied
            .is_none()
    );
    assert_eq!(segments(&temp, id), 0);
    session
        .disable_privacy(PrivacyGeneration::new(8))
        .expect("fresh release");
    session.ingest_output(b"new").expect("fresh output");
    assert_eq!(session.retained_output_bytes(), 3);
}

#[test]
fn a_matching_enable_adopts_the_repaired_time_and_both_heads() {
    let (temp, mut session, id) = reopened_with_an_unreadable_privacy_record(true);
    session
        .take_launch_privacy(&launched(2, false))
        .expect("degraded launch");
    let path = temp.environment().journal_database(id);
    let _questions = kr_worker::questions::Questions::open(Some(&path), id, SessionEpoch::V1)
        .expect("questions");
    let db = rusqlite::Connection::open(path).expect("store");
    db.execute_batch("UPDATE privacy SET generation=3,enabled=1,recorded_at_ms=17,questions_head=2,host_events_head=4 WHERE id=1;
        INSERT INTO question_events(sequence,kind,question_id,record,recorded_at_ms) VALUES(3,'raised',zeroblob(16),X'00',18);
        INSERT INTO host_events(sequence,kind,detail,output_cursor,recorded_at_ms) VALUES(5,'bell','after',45,19);").expect("repair and later events");
    let record = || {
        db.query_row(
            "SELECT recorded_at_ms,questions_head,host_events_head FROM privacy WHERE id=1",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .expect("time and heads")
    };
    assert_eq!(record(), (17, 2, 4));
    assert!(
        session
            .enable_privacy(PrivacyGeneration::new(2), &mut [])
            .is_err()
    );
    for _ in 0..2 {
        let enabled = session
            .enable_privacy(PrivacyGeneration::new(3), &mut [])
            .expect("matching enable");
        assert_eq!(
            record(),
            (17, 2, 4),
            "matching enable rewrote the original boundary"
        );
        assert_eq!(enabled.at_ms.get(), 17, "wrong enable time");
        assert!(session.privacy().is_enabled());
        assert_eq!(segments(&temp, id), 0);
        assert!(session.disable_privacy(PrivacyGeneration::new(3)).is_err());
    }
}
