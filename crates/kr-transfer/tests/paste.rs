//! A worker's paste of a file's path into the terminal: the claim of one binding that a person
//! inserts by hand, the report of what became of the paste, and what each leaves of the draft.
//!
//! Everything here runs against the real journal and the real staging area. The worker and the
//! daemon's wire are not here: the calls are the ones the daemon makes for a worker.

mod support;

use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, ApplicationInstanceId, DeviceId, DraftId, SessionId, TransferId};
use kr_protocol::insertion::{
    InsertionClaim, PasteBegin, PasteReport, PasteReported, PasteSettlement,
};
use kr_protocol::scalars::{Digest256, Nullable, U64, Uuid};
use kr_protocol::signal::SignalAgent;
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AttachmentContribution, AttachmentHandle, DraftCreateParams,
    DraftRecord, InsertionMethod, InsertionState,
};
use kr_transfer::{Result, TransferError};
use support::{BOOT_NOW_MS, Harness, boot_clock_at, pattern};

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([9; 16]))
}

fn action(number: u8) -> ActionId {
    ActionId::new(Uuid::from_bytes([number; 16]))
}

fn payload(byte: u8) -> Digest256 {
    Digest256::from_bytes([byte; 32])
}

fn contribution(handle: &AttachmentHandle, method: InsertionMethod) -> AttachmentContribution {
    AttachmentContribution {
        operation_id: "attach".to_owned(),
        accepted_media_types: vec![handle.declared_media_type.clone()],
        max_byte_len: U64::new(1024 * 1024),
        max_count: U64::new(64),
        insertion_method: method,
        external_destination: Nullable::null(),
        model_media_capability: false,
    }
}

fn draft_for(harness: &Harness, session: Option<SessionId>) -> DraftRecord {
    harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::some(DeviceId::new(Uuid::from_bytes([8; 16]))),
                session_id: Nullable(session),
                application_instance_id: Nullable::some(ApplicationInstanceId::new(
                    Uuid::from_bytes([10; 16]),
                )),
                text: "a private draft".to_owned(),
            },
            Some(crate::support::a_binding()),
            None,
            None,
        )
        .expect("creates the draft")
        .draft
}

/// Binds a new attachment named `name` to `draft`, to be inserted by `method`, and returns the draft
/// and the handle.
fn bind(
    harness: &Harness,
    draft: &DraftRecord,
    name: &str,
    method: InsertionMethod,
) -> (DraftRecord, AttachmentHandle) {
    let handle = harness.publish(&pattern(64 + name.len()), "image/png", name);
    let bound = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(&handle, method),
            },
            None,
            None,
        )
        .expect("binds the attachment");
    (bound.draft, handle)
}

fn read(harness: &Harness, draft_id: DraftId) -> DraftRecord {
    harness
        .service
        .draft(&harness.actor, draft_id)
        .expect("reads the draft")
}

fn state_of(draft: &DraftRecord, transfer_id: TransferId) -> Option<InsertionState> {
    draft
        .attachments
        .iter()
        .find(|attachment| attachment.handle.transfer_id == transfer_id)
        .map(|attachment| attachment.state)
}

/// The claim of the paste of `transfer_id`, at the attempt the draft's facts give the binding, with
/// the payload the action carries named by `payload_byte`.
fn begin_of(
    harness: &Harness,
    draft_id: DraftId,
    transfer_id: TransferId,
    number: u8,
    payload_byte: u8,
) -> PasteBegin {
    let attempt = harness
        .begin_of(session(), draft_id, transfer_id, action(number))
        .attempt;
    let snapshot = review(harness, draft_id, None);
    let occurrence = snapshot
        .files
        .iter()
        .find(|f| f.transfer_id == transfer_id)
        .unwrap()
        .binding_occurrence
        .0
        .unwrap();
    PasteBegin {
        shown_revision: snapshot.revision,
        binding_occurrence: occurrence,
        action_id: action(number),
        draft_id,
        transfer_id,
        attempt,
        payload_digest: payload(payload_byte),
        product: SignalAgent::ClaudeCode,
        group: U64::new(4242),
        deadline_boot_ms: U64::new(BOOT_NOW_MS + 60_000),
    }
}

fn report_of(begin: &PasteBegin, outcome: PasteSettlement) -> PasteReport {
    PasteReport {
        shown_revision: begin.shown_revision,
        binding_occurrence: begin.binding_occurrence,
        action_id: begin.action_id,
        draft_id: begin.draft_id,
        transfer_id: begin.transfer_id,
        attempt: begin.attempt,
        payload_digest: begin.payload_digest,
        product: begin.product,
        group: begin.group,
        outcome,
    }
}

fn claim(harness: &Harness, begin: &PasteBegin) -> Result<InsertionClaim> {
    harness.service.paste_begin(
        &harness.actor,
        session(),
        begin,
        &boot_clock_at(BOOT_NOW_MS),
    )
}

fn settle(harness: &Harness, report: &PasteReport, withheld: bool) -> Result<PasteReported> {
    harness
        .service
        .paste_report(&harness.actor, session(), report, withheld)
}

/// A draft for the session with one file bound to be inserted by hand, as the phone binds it.
fn a_draft_with_a_file(harness: &Harness) -> (DraftRecord, AttachmentHandle) {
    let created = draft_for(harness, Some(session()));
    bind(
        harness,
        &created,
        "photo.png",
        InsertionMethod::ManualTerminalWorkflow,
    )
}

/// The claim of a paste marks the binding as being inserted for its owner, takes one revision of the
/// draft and gives the worker the grant over the one file; a repeat by the owner is the same claim
/// and changes nothing.
#[test]
fn a_claim_marks_the_binding_inserting_for_its_owner_and_a_repeat_is_the_same_claim() {
    let harness = Harness::create();
    let (bound, handle) = a_draft_with_a_file(&harness);
    let begin = begin_of(&harness, bound.draft_id, handle.transfer_id, 21, 1);

    let first = claim(&harness, &begin).expect("claims the binding");
    let claimed = read(&harness, bound.draft_id);
    assert_eq!(
        state_of(&claimed, handle.transfer_id),
        Some(InsertionState::Inserting)
    );
    assert_eq!(claimed.revision.get(), bound.revision.get() + 1);
    assert_eq!(first.facts.revision, claimed.revision);
    assert_eq!(first.grant.transfer_id, handle.transfer_id);
    assert!(
        std::path::Path::new(&first.grant.host_path).is_file(),
        "the grant names the staged file"
    );

    let repeated = claim(&harness, &begin)
        .ok()
        .map(|again| (again.grant.grant_id, again.facts.revision));
    assert_eq!(
        repeated,
        Some((first.grant.grant_id, first.facts.revision)),
        "the owner gets the same grant and revision on a repeat"
    );
    assert_eq!(read(&harness, bound.draft_id), claimed, "nothing changed");
}

/// A claim is refused for a file that a typed submission offers, for another attempt, for a draft
/// that is not the worker's, for a deadline that has passed and for a binding that another action
/// claimed; each refusal changes nothing.
#[test]
fn a_claim_is_refused_unless_the_file_is_inserted_by_hand_and_the_attempt_the_draft_and_the_deadline_hold()
 {
    let harness = Harness::create();
    let created = draft_for(&harness, Some(session()));
    let (with_typed, typed) = bind(
        &harness,
        &created,
        "typed.png",
        InsertionMethod::TypedSubmission,
    );
    let (with_both, manual) = bind(
        &harness,
        &with_typed,
        "manual.png",
        InsertionMethod::ManualTerminalWorkflow,
    );
    let before = read(&harness, with_both.draft_id);

    let typed_begin = begin_of(&harness, with_both.draft_id, typed.transfer_id, 22, 1);
    let refusal =
        claim(&harness, &typed_begin).expect_err("only a file inserted by hand is pasted");
    assert_eq!(refusal.code(), ErrorCode::InvalidArgument);

    let mut other_attempt = begin_of(&harness, with_both.draft_id, manual.transfer_id, 23, 1);
    other_attempt.attempt = U64::new(other_attempt.attempt.get() + 1);
    let refusal = claim(&harness, &other_attempt).expect_err("another attempt");
    assert_eq!(refusal.code(), ErrorCode::DraftConflict);

    let mut late = begin_of(&harness, with_both.draft_id, manual.transfer_id, 24, 1);
    late.deadline_boot_ms = U64::new(BOOT_NOW_MS);
    let refusal = claim(&harness, &late).expect_err("the deadline has passed");
    assert_eq!(refusal.code(), ErrorCode::DraftConflict);

    let begin = begin_of(&harness, with_both.draft_id, manual.transfer_id, 25, 1);
    let refusal = harness
        .service
        .paste_begin(
            &harness.actor,
            SessionId::new(Uuid::from_bytes([77; 16])),
            &begin,
            &boot_clock_at(BOOT_NOW_MS),
        )
        .expect_err("the worker of another session");
    assert!(
        matches!(refusal, TransferError::UnknownDraft { .. }),
        "{refusal:?}"
    );
    assert_eq!(
        read(&harness, with_both.draft_id),
        before,
        "nothing changed"
    );

    claim(&harness, &begin).expect("the control: the file is claimed");
    let rival = begin_of(&harness, with_both.draft_id, manual.transfer_id, 26, 1);
    let refusal = claim(&harness, &rival).expect_err("another action holds the claim");
    assert_eq!(refusal.code(), ErrorCode::DraftConflict);
}

/// The identifier of an action used again with another payload, in a claim or in a report, is
/// refused, and the claim is not changed.
#[test]
fn the_same_action_with_another_payload_is_a_conflict() {
    let harness = Harness::create();
    let (bound, handle) = a_draft_with_a_file(&harness);
    let begin = begin_of(&harness, bound.draft_id, handle.transfer_id, 27, 1);
    claim(&harness, &begin).expect("claims the binding");

    let mut other = begin.clone();
    other.payload_digest = payload(2);
    let refusal = claim(&harness, &other).expect_err("the payload differs");
    assert_eq!(refusal.code(), ErrorCode::IdConflict);

    let mut report = report_of(&begin, PasteSettlement::Pasted);
    report.payload_digest = payload(2);
    let refusal = settle(&harness, &report, false).expect_err("the report's payload differs");
    assert_eq!(refusal.code(), ErrorCode::IdConflict);
    assert_eq!(
        state_of(&read(&harness, bound.draft_id), handle.transfer_id),
        Some(InsertionState::Inserting),
        "the claim stands"
    );
}

/// The identifier of an action used again for another draft, another file or another attempt is a
/// conflict of identifiers and not a second claim, and the claim is not changed.
#[test]
fn the_same_action_for_another_draft_file_or_attempt_is_a_conflict() {
    let harness = Harness::create();
    let created = draft_for(&harness, Some(session()));
    let (with_one, claimed_file) = bind(
        &harness,
        &created,
        "claimed.png",
        InsertionMethod::ManualTerminalWorkflow,
    );
    let (with_two, other_file) = bind(
        &harness,
        &with_one,
        "other.png",
        InsertionMethod::ManualTerminalWorkflow,
    );
    let another_draft = draft_for(&harness, Some(session()));
    let begin = begin_of(&harness, with_two.draft_id, claimed_file.transfer_id, 29, 1);
    claim(&harness, &begin).expect("claims the binding");
    let claimed = read(&harness, with_two.draft_id);

    let mut draft = begin.clone();
    draft.draft_id = another_draft.draft_id;
    let mut file = begin.clone();
    file.transfer_id = other_file.transfer_id;
    let mut attempt = begin.clone();
    attempt.attempt = U64::new(begin.attempt.get() + 1);
    for (differs, repeat) in [("draft", draft), ("file", file), ("attempt", attempt)] {
        let refusal = claim(&harness, &repeat).expect_err(differs);
        assert_eq!(
            refusal.code(),
            ErrorCode::IdConflict,
            "another {differs} is not a second claim"
        );
    }
    assert_eq!(
        read(&harness, with_two.draft_id),
        claimed,
        "the claim stands"
    );
}

/// A report of a paste that was made removes the one binding, advances the draft's revision once,
/// revokes both grants of the file and keeps the answer: a repeat of the report gives the same
/// answer and removes nothing, the file is the only binding that goes, and the staged file stays.
#[test]
fn a_pasted_report_removes_the_binding_once_advances_the_revision_and_revokes_both_grants() {
    let harness = Harness::create();
    let created = draft_for(&harness, Some(session()));
    let (with_one, kept) = bind(
        &harness,
        &created,
        "kept.png",
        InsertionMethod::ManualTerminalWorkflow,
    );
    let (with_two, pasted) = bind(
        &harness,
        &with_one,
        "pasted.png",
        InsertionMethod::ManualTerminalWorkflow,
    );
    let first_grant = with_two
        .attachments
        .iter()
        .find(|attachment| attachment.handle.transfer_id == pasted.transfer_id)
        .and_then(|attachment| attachment.read_grant.0.clone())
        .expect("the file was given a grant when it was added");
    let begin = begin_of(&harness, with_two.draft_id, pasted.transfer_id, 28, 1);
    let granted = claim(&harness, &begin).expect("claims the binding");
    let claimed = read(&harness, with_two.draft_id);

    let reported = settle(&harness, &report_of(&begin, PasteSettlement::Pasted), false)
        .expect("settles the paste");
    assert_eq!(reported.settlement, PasteSettlement::Pasted);
    let after = read(&harness, with_two.draft_id);
    assert_eq!(reported.draft_revision, after.revision);
    assert_eq!(after.revision.get(), claimed.revision.get() + 1);
    assert_eq!(
        state_of(&after, pasted.transfer_id),
        None,
        "the binding is gone"
    );
    assert_eq!(
        state_of(&after, kept.transfer_id),
        Some(InsertionState::Recorded),
        "the other file is bound as it was"
    );
    for grant in [first_grant.grant_id, granted.grant.grant_id] {
        assert!(
            harness.service.read_grant(grant).is_err(),
            "the grant {grant} is revoked"
        );
    }
    assert!(
        std::path::Path::new(&granted.grant.host_path).is_file(),
        "the file stays: the path is in the terminal"
    );

    let again = settle(&harness, &report_of(&begin, PasteSettlement::Pasted), false)
        .expect("a repeat of the report");
    assert_eq!(again, reported, "the same answer, the same revision");
    assert_eq!(
        read(&harness, with_two.draft_id),
        after,
        "nothing was removed twice"
    );

    let refusal = settle(
        &harness,
        &report_of(&begin, PasteSettlement::Unknown),
        false,
    )
    .expect_err("a report that says otherwise");
    assert_eq!(refusal.code(), ErrorCode::DraftConflict);
}

/// A paste that was not made, whether the worker gave up before the write or the write was refused
/// inside the boundary, puts the binding back as recorded and revokes the claim's grant; the same
/// file is pasted again by a new action.
#[test]
fn a_restored_or_refused_report_puts_the_binding_back_and_a_second_paste_works() {
    for (number, settlement) in [
        (31, PasteSettlement::Restored),
        (32, PasteSettlement::Refused),
    ] {
        let harness = Harness::create();
        let (bound, handle) = a_draft_with_a_file(&harness);
        let begin = begin_of(&harness, bound.draft_id, handle.transfer_id, number, 1);
        let granted = claim(&harness, &begin).expect("claims the binding");

        let reported = settle(&harness, &report_of(&begin, settlement), false).expect("settles");
        assert_eq!(reported.settlement, settlement);
        let after = read(&harness, bound.draft_id);
        assert_eq!(reported.draft_revision, after.revision);
        assert_eq!(
            state_of(&after, handle.transfer_id),
            Some(InsertionState::Recorded),
            "{settlement:?}"
        );
        assert!(
            harness.service.read_grant(granted.grant.grant_id).is_err(),
            "the claim's grant is revoked"
        );
        let again = settle(&harness, &report_of(&begin, settlement), false).expect("a repeat");
        assert_eq!(again, reported);

        // The first action is spent; a new one claims the same file and pastes it.
        let refusal = claim(&harness, &begin).expect_err("the action was settled");
        assert_eq!(refusal.code(), ErrorCode::DraftConflict);
        let second = begin_of(&harness, bound.draft_id, handle.transfer_id, number + 10, 1);
        claim(&harness, &second).expect("claims the file again");
        let pasted = settle(
            &harness,
            &report_of(&second, PasteSettlement::Pasted),
            false,
        )
        .expect("settles the second paste");
        assert_eq!(pasted.settlement, PasteSettlement::Pasted);
        assert_eq!(
            state_of(&read(&harness, bound.draft_id), handle.transfer_id),
            None
        );
    }
}

/// A paste that may have reached the terminal leaves the binding unknown, never played again: the
/// same file is not claimed again while it stays unknown, and the settlement is the only thing
/// that is tried again.
#[test]
fn an_unknown_report_keeps_the_binding_unknown_and_nothing_pastes_it_again() {
    let harness = Harness::create();
    let (bound, handle) = a_draft_with_a_file(&harness);
    let begin = begin_of(&harness, bound.draft_id, handle.transfer_id, 33, 1);
    let granted = claim(&harness, &begin).expect("claims the binding");

    let reported = settle(
        &harness,
        &report_of(&begin, PasteSettlement::Unknown),
        false,
    )
    .expect("settles");
    assert_eq!(reported.settlement, PasteSettlement::Unknown);
    let after = read(&harness, bound.draft_id);
    assert_eq!(
        state_of(&after, handle.transfer_id),
        Some(InsertionState::Unknown)
    );
    assert!(
        harness.service.read_grant(granted.grant.grant_id).is_err(),
        "the claim's grant is revoked"
    );
    assert_eq!(
        settle(
            &harness,
            &report_of(&begin, PasteSettlement::Unknown),
            false
        )
        .expect("a repeat of the report"),
        reported
    );

    let second = begin_of(&harness, bound.draft_id, handle.transfer_id, 34, 1);
    let refusal = claim(&harness, &second).expect_err("an unknown file is not claimed again");
    assert_eq!(refusal.code(), ErrorCode::DraftConflict);
    assert_eq!(read(&harness, bound.draft_id), after);
}

/// A report is judged by the record of the paste, which is read before the binding is looked for: a
/// report that names no claim, another session's worker, another draft or file, another attempt or
/// another product or group is refused, and it changes nothing.
#[test]
fn a_report_is_taken_only_for_the_claim_it_names_from_the_worker_that_made_it() {
    let harness = Harness::create();
    let (bound, handle) = a_draft_with_a_file(&harness);
    let begin = begin_of(&harness, bound.draft_id, handle.transfer_id, 35, 1);

    let refusal = settle(
        &harness,
        &report_of(&begin, PasteSettlement::Restored),
        false,
    )
    .expect_err("no claim was made");
    assert_eq!(refusal.code(), ErrorCode::DraftConflict);

    claim(&harness, &begin).expect("claims the binding");
    let claimed = read(&harness, bound.draft_id);

    let refusal = harness
        .service
        .paste_report(
            &harness.actor,
            SessionId::new(Uuid::from_bytes([77; 16])),
            &report_of(&begin, PasteSettlement::Pasted),
            false,
        )
        .expect_err("the worker of another session");
    assert!(
        matches!(refusal, TransferError::UnknownDraft { .. }),
        "{refusal:?}"
    );

    let mut attempt = report_of(&begin, PasteSettlement::Pasted);
    attempt.attempt = U64::new(attempt.attempt.get() + 1);
    let mut product = report_of(&begin, PasteSettlement::Pasted);
    product.product = SignalAgent::Codex;
    let mut group = report_of(&begin, PasteSettlement::Pasted);
    group.group = U64::new(1);
    let mut transfer = report_of(&begin, PasteSettlement::Pasted);
    transfer.transfer_id = TransferId::new(Uuid::from_bytes([66; 16]));
    for report in [attempt, product, group, transfer] {
        let refusal = settle(&harness, &report, false).expect_err("it does not match the claim");
        assert_eq!(refusal.code(), ErrorCode::DraftConflict, "{report:?}");
    }
    assert_eq!(read(&harness, bound.draft_id), claimed, "nothing changed");
}

/// A draft that holds as many files as a draft may hold has room for the claim of a paste and for
/// each report of it: the claim's reply is measured at the worst report, as a typed offer's is.
#[test]
fn a_draft_holding_nine_files_has_room_for_a_paste_and_its_report() {
    let harness = Harness::create();
    let mut draft = draft_for(&harness, Some(session()));
    let mut handles = Vec::new();
    for index in 0..9 {
        let (next, handle) = bind(
            &harness,
            &draft,
            &format!("file-{index}.png"),
            InsertionMethod::ManualTerminalWorkflow,
        );
        draft = next;
        handles.push(handle);
    }
    let ninth = handles.last().expect("nine files");
    let begin = begin_of(&harness, draft.draft_id, ninth.transfer_id, 36, 1);
    claim(&harness, &begin).expect("claims the ninth file");
    let reported = settle(&harness, &report_of(&begin, PasteSettlement::Pasted), false)
        .expect("settles the ninth file");
    assert_eq!(reported.settlement, PasteSettlement::Pasted);
    let after = read(&harness, draft.draft_id);
    assert_eq!(after.attachments.len(), 8);
    assert_eq!(state_of(&after, ninth.transfer_id), None);
}

/// A daemon that restarts between the claim, the report and the acknowledgement of the report loses
/// nothing: the claim stands and is answered again, the report is recorded once, and a repeat of it
/// after the restart is answered from the record with the binding already gone.
#[test]
fn a_restart_between_the_claim_the_report_and_its_acknowledgement_loses_nothing() {
    let harness = Harness::create();
    let (bound, handle) = a_draft_with_a_file(&harness);
    let begin = begin_of(&harness, bound.draft_id, handle.transfer_id, 37, 1);
    let granted = claim(&harness, &begin).expect("claims the binding");

    let restarted = || {
        kr_transfer::TransferService::with_clock(
            &harness.host.environment(),
            std::sync::Arc::clone(&harness.clock) as std::sync::Arc<_>,
        )
        .expect("a daemon that starts over the same journal")
    };

    // Between the claim and the report.
    let service = restarted();
    let again = service
        .paste_begin(
            &harness.actor,
            session(),
            &begin,
            &boot_clock_at(BOOT_NOW_MS),
        )
        .expect("the claim is answered again after the restart");
    assert_eq!(again.grant.grant_id, granted.grant.grant_id);
    let reported = service
        .paste_report(
            &harness.actor,
            session(),
            &report_of(&begin, PasteSettlement::Pasted),
            false,
        )
        .expect("the report is taken after the restart");
    drop(service);

    // Between the report and its acknowledgement.
    let service = restarted();
    let repeated = service
        .paste_report(
            &harness.actor,
            session(),
            &report_of(&begin, PasteSettlement::Pasted),
            false,
        )
        .expect("the repeat is answered from the record");
    assert_eq!(repeated, reported);
    let draft = service
        .draft(&harness.actor, bound.draft_id)
        .expect("reads the draft");
    assert_eq!(state_of(&draft, handle.transfer_id), None);
    assert_eq!(draft.revision, reported.draft_revision);
}

// Inspect a single settlement without opening the service, which would upgrade version 5.
fn settlement_at(journal: &std::path::Path, version: i64) -> Vec<rusqlite::types::Value> {
    let db =
        rusqlite::Connection::open_with_flags(journal, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("reads the test journal");
    let recorded: i64 = db
        .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
        .expect("reads the journal version");
    assert_eq!(recorded, version);
    let mut query = db
        .prepare("SELECT * FROM paste_settlements")
        .expect("the settlement table");
    let mut rows = query.query([]).expect("reads settlements");
    let row = rows
        .next()
        .expect("reads the first row")
        .expect("the settlement survives");
    let values = (0..row.as_ref().column_count())
        .map(|column| row.get(column).expect("reads the settlement column"))
        .collect();
    assert!(rows.next().expect("checks for a second row").is_none());
    values
}

// Make the journal one that a build of the version before the offered files wrote: the only
// version the step back for the paste settlements serves. A journal that this build made records
// the current version, and no step goes back from it.
fn made_a_journal_of_the_version_before_offers(journal: &std::path::Path) {
    rusqlite::Connection::open(journal)
        .expect("opens the test journal")
        .execute(
            "UPDATE schema_version SET version = ?1",
            rusqlite::params![kr_transfer::store::BEFORE_OFFERS_VERSION],
        )
        .expect("moves the journal to the version before the offered files");
}

fn replay_after_rollback(withheld: bool) {
    let mut harness = Harness::create();
    let (bound, handle) = a_draft_with_a_file(&harness);
    let begin = begin_of(&harness, bound.draft_id, handle.transfer_id, 40, 1);
    claim(&harness, &begin).expect("claims the binding");
    let mut report = report_of(&begin, PasteSettlement::Pasted);
    let reported = settle(&harness, &report, withheld).expect("settles once");
    let draft = read(&harness, bound.draft_id);
    assert_eq!(state_of(&draft, handle.transfer_id), None);
    assert_eq!(draft.revision, reported.draft_revision);
    let journal = kr_transfer::StagingArea::store_path(&harness.host.environment());
    drop(harness.service);

    // Keep the clock fixed so the settlement stays inside its retention period.
    let current = kr_transfer::store::SCHEMA_VERSION;
    let original = settlement_at(&journal, current);
    made_a_journal_of_the_version_before_offers(&journal);
    assert_eq!(settlement_at(&journal, 7), original);
    assert!(kr_transfer::Store::bring_back_from_the_paste_version(&journal).expect("rolls back"));
    assert_eq!(settlement_at(&journal, 5), original);
    harness.service = kr_transfer::TransferService::with_clock(
        &harness.host.environment(),
        std::sync::Arc::clone(&harness.clock) as std::sync::Arc<_>,
    )
    .expect("reopens the journal");
    assert_eq!(settlement_at(&journal, current), original);

    // Turning privacy off cannot recover a result that was withheld.
    let replay = settle(&harness, &report, false);
    if withheld {
        assert_eq!(
            replay.expect_err("still withheld").code(),
            ErrorCode::OutcomeUnknown
        );
    } else {
        assert_eq!(replay.expect("replays the settlement"), reported);
    }
    report.payload_digest = payload(2);
    let conflict = settle(&harness, &report, false).expect_err("the action already has a payload");
    assert_eq!(conflict.code(), ErrorCode::IdConflict);
    assert_eq!(read(&harness, bound.draft_id), draft);
    assert_eq!(settlement_at(&journal, current), original);
}

#[test]
fn a_paste_report_replays_once_across_rollback_and_reopen() {
    replay_after_rollback(false);
}

#[test]
fn a_withheld_paste_stays_withheld_across_rollback_and_reopen() {
    replay_after_rollback(true);
}

/// A paste settled under privacy mode is a settled record without content: the draft is as the
/// settlement left it, a repeat of the report is answered that the result is not known, and the
/// record still tells a repeat of the action with another payload from the action itself.
#[test]
fn a_paste_settled_under_privacy_mode_keeps_no_content_and_still_stops_a_repeat() {
    let harness = Harness::create();
    let (bound, handle) = a_draft_with_a_file(&harness);
    let begin = begin_of(&harness, bound.draft_id, handle.transfer_id, 38, 1);
    claim(&harness, &begin).expect("claims the binding");

    let reported = settle(&harness, &report_of(&begin, PasteSettlement::Pasted), true)
        .expect("settles the paste");
    assert_eq!(reported.settlement, PasteSettlement::Pasted);
    assert_eq!(
        state_of(&read(&harness, bound.draft_id), handle.transfer_id),
        None
    );

    let refusal = settle(&harness, &report_of(&begin, PasteSettlement::Pasted), true)
        .expect_err("the result is not kept");
    assert_eq!(refusal.code(), ErrorCode::OutcomeUnknown);

    let mut other = report_of(&begin, PasteSettlement::Pasted);
    other.payload_digest = payload(2);
    let refusal = settle(&harness, &other, true).expect_err("another payload");
    assert_eq!(refusal.code(), ErrorCode::IdConflict);

    // The journal holds the record with no product and no group.
    let journal = kr_transfer::StagingArea::store_path(&harness.host.environment());
    let (outcome, product, group): (String, String, i64) = rusqlite::Connection::open(&journal)
        .expect("opens the journal")
        .query_row(
            "SELECT outcome, product, foreground_group FROM paste_settlements",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("reads the record");
    assert_eq!(
        (outcome.as_str(), product.as_str(), group),
        ("withheld", "", 0)
    );
}

/// The path of the file stands in the grants of the journal, which the worker is given inside its
/// own exchange, and nowhere else: no other table of the journal, no answer to a paste and no
/// read of the draft holds it.
#[test]
fn the_path_stands_in_no_row_but_the_grants_and_in_no_answer() {
    let harness = Harness::create();
    let (bound, handle) = a_draft_with_a_file(&harness);
    let begin = begin_of(&harness, bound.draft_id, handle.transfer_id, 39, 1);
    let granted = claim(&harness, &begin).expect("claims the binding");
    let path = granted.grant.host_path.clone();
    let directory = std::path::Path::new(&path)
        .parent()
        .and_then(std::path::Path::to_str)
        .filter(|name| !name.is_empty())
        .expect("the staged file has a parent directory");
    let escaped = directory.escape_debug().to_string();
    let contains_path =
        |text: &str| text.contains(&path) || text.contains(directory) || text.contains(&escaped);
    let reported = settle(&harness, &report_of(&begin, PasteSettlement::Pasted), false)
        .expect("settles the paste");
    let after = read(&harness, bound.draft_id);

    // The claim's answer is the worker's alone and holds the path by design. Nothing a paste
    // answers after it, and no read of the draft once the binding is gone, does.
    assert!(
        !contains_path(&format!("{reported:?}")),
        "the answer to the report holds the path"
    );
    assert!(
        !contains_path(&format!("{after:?}")),
        "the draft after the paste holds the path"
    );
    let refusal = settle(
        &harness,
        &report_of(&begin, PasteSettlement::Unknown),
        false,
    )
    .expect_err("a report that says otherwise");
    assert!(
        !contains_path(&refusal.to_string()),
        "a refusal holds the path: {refusal}"
    );

    let journal = kr_transfer::StagingArea::store_path(&harness.host.environment());
    let connection = rusqlite::Connection::open(&journal).expect("opens the journal");
    let tables: Vec<String> = connection
        .prepare(
            "SELECT name FROM sqlite_master
              WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name <> 'grants'",
        )
        .expect("prepares")
        .query_map([], |row| row.get(0))
        .expect("reads")
        .collect::<std::result::Result<_, _>>()
        .expect("names");
    for table in tables {
        let columns: Vec<String> = connection
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
            .expect("prepares")
            .query_map([], |row| row.get(0))
            .expect("reads")
            .collect::<std::result::Result<_, _>>()
            .expect("columns");
        for column in columns {
            let holding: i64 = connection
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM \"{table}\" WHERE instr(CAST(\"{column}\" AS TEXT), ?1) > 0
                            OR instr(CAST(\"{column}\" AS TEXT), ?2) > 0
                            OR instr(CAST(\"{column}\" AS TEXT), ?3) > 0"
                    ),
                    [path.as_str(), directory, escaped.as_str()],
                    |row| row.get(0),
                )
                .expect("counts");
            assert_eq!(holding, 0, "{table}.{column} holds the path");
        }
    }
}

fn rebind(h: &Harness, draft: DraftId, handle: &AttachmentHandle) -> DraftRecord {
    let latest = read(h, draft);
    h.service
        .draft_add_attachment(
            &h.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: draft,
                expected_revision: latest.revision,
                transfer_id: handle.transfer_id,
                contribution: contribution(handle, InsertionMethod::ManualTerminalWorkflow),
            },
            None,
            None,
        )
        .expect("bind again")
        .draft
}

fn unchanged(h: &Harness, begin: &PasteBegin) {
    let before = read(h, begin.draft_id);
    let refused = claim(h, begin).expect_err("a stale tap must not claim a newer draft");
    assert_eq!(refused.code(), ErrorCode::DraftConflict);
    assert_eq!(read(h, begin.draft_id), before);
    let store = kr_transfer::store::Store::open(
        kr_transfer::StagingArea::store_path(&h.host.environment()),
        h.environment_id(),
    )
    .unwrap();
    assert!(
        store
            .paste(&h.actor, begin.action_id.get())
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_text_change_after_the_tap_prevents_claim_even_at_the_same_attempt() {
    let h = Harness::create();
    let (d, a) = a_draft_with_a_file(&h);
    let held = begin_of(&h, d.draft_id, a.transfer_id, 51, 1);
    let changed = h
        .service
        .draft_update(
            &h.actor,
            &kr_protocol::transfer::DraftUpdateParams {
                draft_id: d.draft_id,
                expected_revision: d.revision,
                text: "a later edit".to_owned(),
            },
            None,
        )
        .unwrap()
        .draft;
    let current = begin_of(&h, d.draft_id, a.transfer_id, 52, 2);
    assert_eq!(held.attempt, current.attempt);
    assert!(changed.revision > d.revision);
    unchanged(&h, &held);
    claim(&h, &current).expect("an independent confirmed action");
}

#[test]
fn refreshing_the_workers_attempt_cannot_change_the_binding_the_person_selected() {
    let h = Harness::create();
    let (d, a) = a_draft_with_a_file(&h);
    let mut held = begin_of(&h, d.draft_id, a.transfer_id, 53, 1);
    rebind(&h, d.draft_id, &a);
    let current = begin_of(&h, d.draft_id, a.transfer_id, 54, 2);
    assert_ne!(held.attempt, current.attempt);
    held.attempt = current.attempt;
    unchanged(&h, &held);
    claim(&h, &current).expect("fresh selection");
}

#[test]
fn a_reused_tail_ordinal_never_authorises_the_previous_tap() {
    let h = Harness::create();
    let (one, _) = a_draft_with_a_file(&h);
    let (two, b) = bind(
        &h,
        &one,
        "second.png",
        InsertionMethod::ManualTerminalWorkflow,
    );
    let held = begin_of(&h, two.draft_id, b.transfer_id, 55, 1);
    let other = begin_of(&h, two.draft_id, b.transfer_id, 56, 2);
    claim(&h, &other).unwrap();
    let report = report_of(&other, PasteSettlement::Pasted);
    let first = settle(&h, &report, false).unwrap();
    let moved = rebind(&h, two.draft_id, &b);
    let current = begin_of(&h, two.draft_id, b.transfer_id, 57, 3);
    assert_eq!(current.attempt, held.attempt);
    assert_eq!(moved.revision.get(), two.revision.get() + 3);
    assert_eq!(settle(&h, &report, false).unwrap(), first);
    assert_eq!(read(&h, two.draft_id), moved);
    unchanged(&h, &held);
    assert_ne!(held.binding_occurrence, current.binding_occurrence);
    let mut stale = held.clone();
    stale.shown_revision = current.shown_revision;
    unchanged(&h, &stale);
    stale.binding_occurrence = current.binding_occurrence;
    stale.shown_revision = held.shown_revision;
    unchanged(&h, &stale);
    claim(&h, &current).expect("a new tap can select the new occurrence");
}

#[test]
fn a_different_ordinal_already_blocks_the_old_attempt() {
    let h = Harness::create();
    let (d, a) = a_draft_with_a_file(&h);
    let held = begin_of(&h, d.draft_id, a.transfer_id, 58, 1);
    rebind(&h, d.draft_id, &a);
    unchanged(&h, &held);
}
fn review(
    h: &Harness,
    id: DraftId,
    action: Option<kr_protocol::paste::PasteAction>,
) -> kr_protocol::paste::InputPasteReadResult {
    h.service
        .paste_read(
            &h.actor,
            &kr_protocol::paste::InputPasteReadParams {
                session_id: session(),
                draft_id: id,
                action: Nullable(action),
            },
        )
        .unwrap()
}
fn correlation(begin: &PasteBegin) -> kr_protocol::paste::PasteAction {
    kr_protocol::paste::PasteAction {
        action_id: begin.action_id,
        payload_digest: begin.payload_digest,
        transfer_id: begin.transfer_id,
        shown_revision: begin.shown_revision,
        binding_occurrence: begin.binding_occurrence,
    }
}

#[test]
fn a_claim_and_restoration_preserve_the_occurrence_until_an_explicit_rebind() {
    let h = Harness::create();
    let (d, a) = a_draft_with_a_file(&h);
    let first = review(&h, d.draft_id, None);
    assert_eq!(first.revision, d.revision);
    assert!(first.files[0].eligible && !first.settlement.is_present());
    let generation = first.files[0].binding_occurrence;
    assert_eq!(generation.0, Some(d.revision));
    let old = begin_of(&h, d.draft_id, a.transfer_id, 61, 1);
    let lookup = || review(&h, d.draft_id, Some(correlation(&old)));
    assert!(!lookup().settlement.is_present());
    let grant = claim(&h, &old).unwrap().grant;
    let claimed = lookup();
    assert!(!claimed.files[0].eligible && !claimed.settlement.is_present());
    assert_eq!(claimed.files[0].state, InsertionState::Inserting);
    assert_eq!(claimed.files[0].binding_occurrence, generation);
    assert_eq!(claim(&h, &old).unwrap().grant, grant);
    let restored = settle(&h, &report_of(&old, PasteSettlement::Restored), false).unwrap();
    let after = lookup();
    assert_eq!(after.files[0].state, InsertionState::Recorded);
    assert_eq!(after.files[0].binding_occurrence, generation);
    assert!(after.files[0].eligible);
    assert_eq!(
        after.settlement.as_ref().unwrap().draft_revision,
        restored.draft_revision
    );
    assert_eq!(
        after.settlement.as_ref().unwrap().settlement,
        PasteSettlement::Restored
    );
    assert!(claim(&h, &old).is_err());
    let mut repeated = old.clone();
    repeated.action_id = action(62);
    unchanged(&h, &repeated);
    let updated = rebind(&h, d.draft_id, &a);
    let later = lookup();
    assert_eq!(later.files[0].binding_occurrence.0, Some(updated.revision));
    assert_ne!(later.files[0].binding_occurrence, generation);
    assert_eq!(later.settlement, after.settlement);
}

#[test]
fn read_distinguishes_unknown_from_recorded_and_never_discloses_grants_or_text() {
    let h = Harness::create();
    let (a, handle) = a_draft_with_a_file(&h);
    let (b, second) = bind(
        &h,
        &a,
        "second.png",
        InsertionMethod::ManualTerminalWorkflow,
    );
    let (d, typed) = bind(&h, &b, "third.png", InsertionMethod::TypedSubmission);
    let begin = begin_of(&h, d.draft_id, handle.transfer_id, 63, 1);
    claim(&h, &begin).unwrap();
    settle(&h, &report_of(&begin, PasteSettlement::Unknown), false).unwrap();
    let snapshot = review(&h, d.draft_id, Some(correlation(&begin)));
    assert_eq!(
        snapshot.settlement.as_ref().unwrap().settlement,
        PasteSettlement::Unknown
    );
    assert_eq!(
        snapshot
            .files
            .iter()
            .map(|f| f.transfer_id)
            .collect::<Vec<_>>(),
        [handle.transfer_id, second.transfer_id, typed.transfer_id]
    );
    assert_eq!(
        snapshot
            .files
            .iter()
            .map(|f| f.eligible)
            .collect::<Vec<_>>(),
        [false, true, false]
    );
    assert_eq!(snapshot.files[0].state, InsertionState::Unknown);
    let json = serde_json::to_value(&snapshot).unwrap();
    assert_eq!(json.as_object().unwrap().len(), 8);
    assert_eq!(
        json["files"][1],
        serde_json::json!({"transfer_id":second.transfer_id,"original_file_name":second.original_file_name,
        "byte_len":second.byte_len,"binding_occurrence":b.revision,"state":"recorded","eligible":true})
    );
    for key in [
        "private draft",
        "host_path",
        "foreground_group",
        "grant_id",
        "upstream_evidence",
        "content_digest",
        "product",
        "preview",
    ] {
        assert!(!json.to_string().contains(key), "unexpected {key}");
    }
    assert!(claim(&h, &begin_of(&h, d.draft_id, handle.transfer_id, 64, 2)).is_err());
    h.clock
        .advance(kr_protocol::transfer::UNUSED_ATTACHMENT_LIFETIME.get() + 1);
    assert!(
        review(&h, d.draft_id, None)
            .files
            .iter()
            .all(|file| !file.eligible)
    );
}

#[test]
fn the_warning_survives_the_report_and_is_bound_to_one_actor_and_action() {
    let h = Harness::create();
    let (d, a) = a_draft_with_a_file(&h);
    let begin = begin_of(&h, d.draft_id, a.transfer_id, 65, 1);
    claim(&h, &begin).unwrap();
    let report = report_of(&begin, PasteSettlement::PastedWithOpenRequest);
    let first = settle(&h, &report, false).unwrap();
    assert_eq!(settle(&h, &report, false).unwrap(), first);
    assert_eq!(
        settle(&h, &report_of(&begin, PasteSettlement::Pasted), false)
            .unwrap_err()
            .code(),
        ErrorCode::DraftConflict
    );
    let key = correlation(&begin);
    let kept = review(&h, d.draft_id, Some(key.clone()));
    assert!(kept.files.is_empty());
    let proof = kept.settlement.as_ref().unwrap();
    assert_eq!(proof.action, key);
    assert_eq!(proof.settlement, PasteSettlement::PastedWithOpenRequest);
    assert_eq!(proof.draft_revision, first.draft_revision);
    let newer = rebind(&h, d.draft_id, &a);
    let repeated = review(&h, d.draft_id, Some(key.clone()));
    assert_eq!(repeated.settlement, kept.settlement);
    assert_eq!(repeated.files[0].binding_occurrence.0, Some(newer.revision));
    let mut wrong = vec![key.clone(); 5];
    wrong[0].action_id = action(66);
    wrong[1].payload_digest = payload(9);
    wrong[2].transfer_id = TransferId::new(kr_ipc::new_uuid());
    wrong[3].shown_revision = kr_protocol::ids::DraftRevision::new(7);
    wrong[4].binding_occurrence = kr_protocol::ids::DraftRevision::new(0);
    for altered in wrong {
        assert!(
            !review(&h, d.draft_id, Some(altered))
                .settlement
                .is_present()
        );
    }
    let other = kr_protocol::ids::ActorId::new("local:other").unwrap();
    let mut ask = kr_protocol::paste::InputPasteReadParams {
        session_id: session(),
        draft_id: d.draft_id,
        action: Nullable::some(key),
    };
    let denied = h.service.paste_read(&other, &ask).unwrap_err();
    ask.session_id = SessionId::new(kr_ipc::new_uuid());
    assert_eq!(
        h.service
            .paste_read(&h.actor, &ask)
            .unwrap_err()
            .to_string(),
        denied.to_string()
    );
}

#[test]
fn privacy_suppresses_the_warning_and_the_disposition() {
    let h = Harness::create();
    let (d, a) = a_draft_with_a_file(&h);
    let begin = begin_of(&h, d.draft_id, a.transfer_id, 67, 1);
    claim(&h, &begin).unwrap();
    let reported = report_of(&begin, PasteSettlement::PastedWithOpenRequest);
    settle(&h, &reported, true).unwrap();
    assert!(
        !review(&h, d.draft_id, Some(correlation(&begin)))
            .settlement
            .is_present()
    );
    assert_eq!(
        settle(&h, &reported, false).unwrap_err().code(),
        ErrorCode::OutcomeUnknown
    );
    let connection =
        rusqlite::Connection::open(kr_transfer::StagingArea::store_path(&h.host.environment()))
            .unwrap();
    let omitted:bool=connection.query_row("SELECT open_request IS NULL AND product = '' AND foreground_group = 0 AND outcome = 'withheld' FROM paste_settlements",[],|r|r.get(0)).unwrap();
    assert!(omitted);
}

#[test]
fn a_changed_guard_cannot_reuse_a_claim_or_complete_the_original_report() {
    let h = Harness::create();
    let (d, a) = a_draft_with_a_file(&h);
    let begin = begin_of(&h, d.draft_id, a.transfer_id, 68, 1);
    claim(&h, &begin).unwrap();
    for which in 0..2 {
        let mut wrong = begin.clone();
        if which == 0 {
            wrong.shown_revision = kr_protocol::ids::DraftRevision::new(6);
        } else {
            wrong.binding_occurrence = kr_protocol::ids::DraftRevision::new(6);
        }
        assert_eq!(claim(&h, &wrong).unwrap_err().code(), ErrorCode::IdConflict);
        assert_eq!(
            settle(&h, &report_of(&wrong, PasteSettlement::Pasted), false)
                .unwrap_err()
                .code(),
            ErrorCode::DraftConflict
        );
    }
    assert_eq!(
        read(&h, d.draft_id).attachments[0].state,
        InsertionState::Inserting
    );
    settle(&h, &report_of(&begin, PasteSettlement::Refused), false).unwrap();
    assert_eq!(
        review(&h, d.draft_id, Some(correlation(&begin)))
            .settlement
            .as_ref()
            .unwrap()
            .settlement,
        PasteSettlement::Refused
    );
}

#[test]
fn rollback_preserves_untouched_occurrences_and_an_earlier_writer_cannot_copy_one() {
    let mut h = Harness::create();
    let (a, _) = a_draft_with_a_file(&h);
    let (two, tail) = bind(&h, &a, "tail.png", InsertionMethod::ManualTerminalWorkflow);
    let before = review(&h, two.draft_id, None);
    let held = begin_of(&h, two.draft_id, tail.transfer_id, 69, 1);
    let file = kr_transfer::StagingArea::store_path(&h.host.environment());
    drop(h.service);
    made_a_journal_of_the_version_before_offers(&file);
    assert!(kr_transfer::Store::bring_back_from_the_paste_version(&file).unwrap());
    {
        let db = rusqlite::Connection::open(&file).unwrap();
        let id = tail.transfer_id.get().as_bytes().to_vec();
        db.execute("UPDATE drafts SET revision=revision+1", [])
            .unwrap();
        // A version-five writer names exactly its columns. REPLACE cannot inherit a guard.
        db.execute(
            "INSERT OR REPLACE INTO draft_attachments
              (draft_id, transfer_id, insertion_method, state, upstream_evidence,
               failure_detail, grant_id, external_destination, bound_at_ms, ordinal,
               claimed_by, claim_grant)
              SELECT draft_id, transfer_id, insertion_method, state, upstream_evidence,
               failure_detail, grant_id, external_destination, bound_at_ms, ordinal+1,
               claimed_by, claim_grant FROM draft_attachments WHERE transfer_id=?1",
            rusqlite::params![id],
        )
        .unwrap();
    }
    h.service =
        kr_transfer::TransferService::with_clock(&h.host.environment(), h.clock.clone()).unwrap();
    let after = review(&h, two.draft_id, None);
    assert_eq!(after.files[0], before.files[0]);
    assert!(after.files[0].eligible);
    assert!(!after.files[1].binding_occurrence.is_present() && !after.files[1].eligible);
    let mut forged = held;
    forged.shown_revision = after.revision;
    forged.attempt = U64::new(forged.attempt.get() + 1);
    unchanged(&h, &forged);
    let replacement = rebind(&h, two.draft_id, &tail);
    let latest = review(&h, two.draft_id, None);
    assert_eq!(
        latest.files[1].binding_occurrence.0,
        Some(replacement.revision)
    );
    assert!(latest.files[1].eligible && replacement.revision > after.revision);
}

#[test]
fn reopening_an_existing_journal_never_invents_historical_claim_evidence() {
    let mut h = Harness::create();
    let (d, a) = a_draft_with_a_file(&h);
    let begin = begin_of(&h, d.draft_id, a.transfer_id, 70, 1);
    claim(&h, &begin).unwrap();
    settle(&h, &report_of(&begin, PasteSettlement::Restored), false).unwrap();
    let file = kr_transfer::StagingArea::store_path(&h.host.environment());
    drop(h.service);
    {
        let db = rusqlite::Connection::open(&file).unwrap();
        // The private predecessor kept these rows before it had any of the guards.
        db.execute_batch(
            "ALTER TABLE draft_attachments DROP COLUMN binding_occurrence;
            ALTER TABLE paste_settlements DROP COLUMN shown_revision;
            ALTER TABLE paste_settlements DROP COLUMN binding_occurrence;
            ALTER TABLE paste_settlements DROP COLUMN open_request;",
        )
        .unwrap();
    }
    h.service =
        kr_transfer::TransferService::with_clock(&h.host.environment(), h.clock.clone()).unwrap();
    let after = review(&h, d.draft_id, Some(correlation(&begin)));
    assert!(!after.settlement.is_present());
    assert!(!after.files[0].eligible && !after.files[0].binding_occurrence.is_present());
    let mut another = begin.clone();
    another.action_id = action(71);
    another.shown_revision = after.revision;
    unchanged(&h, &another);
}

#[test]
fn a_claim_needs_room_for_both_transitions_in_the_signed_journal() {
    use kr_protocol::ids::DraftRevision;
    let h = Harness::create();
    let (d, a) = a_draft_with_a_file(&h);
    let mut begin = begin_of(&h, d.draft_id, a.transfer_id, 72, 1);
    for value in [0, u64::MAX] {
        begin.shown_revision = DraftRevision::new(value);
        unchanged(&h, &begin);
        begin.shown_revision = d.revision;
        begin.binding_occurrence = DraftRevision::new(value);
        unchanged(&h, &begin);
        begin.binding_occurrence = d.revision;
    }
    let file = kr_transfer::StagingArea::store_path(&h.host.environment());
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute(
        "UPDATE drafts SET revision=?1",
        rusqlite::params![i64::MAX - 1],
    )
    .unwrap();
    begin.shown_revision = DraftRevision::new(u64::try_from(i64::MAX - 1).unwrap());
    assert!(!review(&h, d.draft_id, None).files[0].eligible);
    unchanged(&h, &begin);
    let latest = rebind(&h, d.draft_id, &a);
    assert_eq!(latest.revision.get(), u64::try_from(i64::MAX).unwrap());
    let error = h
        .service
        .draft_add_attachment(
            &h.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: d.draft_id,
                expected_revision: latest.revision,
                transfer_id: a.transfer_id,
                contribution: contribution(&a, InsertionMethod::ManualTerminalWorkflow),
            },
            None,
            None,
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::DraftConflict);
    assert_eq!(read(&h, d.draft_id), latest);
    assert_eq!(
        db.query_row("SELECT typeof(revision) FROM drafts", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "integer"
    );
}

fn checked_clear(h: &Harness, shown: &DraftRecord, known: bool) -> Result<()> {
    let params = kr_protocol::transfer::DraftDiscardParams {
        draft_id: shown.draft_id,
        expected_transfer_ids: Some(
            shown
                .attachments
                .iter()
                .map(|a| a.handle.transfer_id)
                .collect(),
        ),
        expected_revision: known.then_some(shown.revision),
    };
    h.service.draft_discard(&h.actor, &params, None).map(|_| ())
}

fn checked_prompt(h: &Harness, shown: &DraftRecord) -> Result<usize> {
    h.service.record_prompt(
        &h.actor,
        shown.draft_id,
        shown.revision,
        session(),
        support::an_application(),
        support::a_binding(),
        2,
        &kr_transfer::service::Admission::none(),
    )
}

#[test]
fn a_claim_blocks_clear_and_a_prompt_until_the_original_file_returns() {
    let h = Harness::create();
    let (first, handle) = a_draft_with_a_file(&h);
    let begin = begin_of(&h, first.draft_id, handle.transfer_id, 91, 91);
    let before = claim(&h, &begin).unwrap();
    let pending = read(&h, first.draft_id);
    assert_eq!(pending.revision, before.facts.revision);
    assert_eq!(
        checked_prompt(&h, &pending).unwrap_err().code(),
        ErrorCode::DraftConflict
    );
    assert_eq!(
        checked_clear(&h, &pending, false).unwrap_err().code(),
        ErrorCode::DraftConflict
    );
    assert_eq!(claim(&h, &begin).unwrap().grant, before.grant);
    let restored = settle(&h, &report_of(&begin, PasteSettlement::Restored), false).unwrap();
    let current = read(&h, first.draft_id);
    assert_eq!(current.revision, restored.draft_revision);
    assert_ne!(current.revision, first.revision);
    assert_eq!(
        state_of(&current, handle.transfer_id),
        Some(InsertionState::Recorded)
    );
    assert_eq!(
        checked_prompt(&h, &first).unwrap_err().code(),
        ErrorCode::DraftConflict
    );
    assert_eq!(
        checked_clear(&h, &first, true).unwrap_err().code(),
        ErrorCode::DraftConflict
    );
    assert_eq!(read(&h, first.draft_id), current);
    checked_clear(&h, &current, true).expect("a new review releases only the restored binding");
}

#[test]
fn a_paste_removing_one_file_preserves_the_other_against_a_stale_clear_and_prompt() {
    let h = Harness::create();
    let (first, a) = a_draft_with_a_file(&h);
    let (shown, b) = bind(
        &h,
        &first,
        "other.png",
        InsertionMethod::ManualTerminalWorkflow,
    );
    let begin = begin_of(&h, shown.draft_id, a.transfer_id, 92, 92);
    claim(&h, &begin).unwrap();
    let report = report_of(&begin, PasteSettlement::PastedWithOpenRequest);
    let applied = settle(&h, &report, false).unwrap();
    assert_eq!(
        checked_clear(&h, &shown, false).unwrap_err().code(),
        ErrorCode::DraftConflict
    );
    assert_eq!(
        checked_prompt(&h, &shown).unwrap_err().code(),
        ErrorCode::DraftConflict
    );
    let owner = h
        .service
        .draft_read(
            &h.actor,
            &kr_protocol::transfer::DraftReadParams::plain(shown.draft_id),
        )
        .unwrap();
    let proof = review(&h, shown.draft_id, Some(correlation(&begin)));
    assert_eq!(owner.revision, applied.draft_revision);
    assert_eq!(proof.revision, owner.revision);
    assert_eq!(
        proof.settlement.as_ref().unwrap().settlement,
        PasteSettlement::PastedWithOpenRequest
    );
    assert_eq!(owner.files.len(), 1);
    assert_eq!(proof.files.len(), 1);
    assert_eq!(owner.files[0].transfer_id, b.transfer_id);
    assert_eq!(proof.files[0].transfer_id, b.transfer_id);
    assert_eq!(proof.files[0].binding_occurrence.0, Some(shown.revision));
    assert!(proof.files[0].eligible);
    let current = read(&h, shown.draft_id);
    checked_clear(&h, &current, true).expect("both stale operations left the survivor unsubmitted");
}

#[test]
fn a_confirmed_prompt_prevents_an_earlier_paste_tap_and_clear_at_the_same_revision() {
    let h = Harness::create();
    let (shown, a) = a_draft_with_a_file(&h);
    let begin = begin_of(&h, shown.draft_id, a.transfer_id, 93, 93);
    assert_eq!(checked_prompt(&h, &shown).unwrap(), 1);
    let after = review(&h, shown.draft_id, Some(correlation(&begin)));
    assert_eq!(after.revision, shown.revision);
    assert!(!after.files[0].eligible);
    assert!(!after.settlement.is_present());
    assert_eq!(
        checked_clear(&h, &shown, true).unwrap_err().code(),
        ErrorCode::DraftConflict
    );
    unchanged(&h, &begin);
    assert_eq!(review(&h, shown.draft_id, Some(correlation(&begin))), after);
}
