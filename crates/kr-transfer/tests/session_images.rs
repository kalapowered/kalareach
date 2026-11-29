//! The list of the images a session's prompts carried: which files it holds, in which order, and
//! what withholds a file.
//!
//! Everything here runs against the real journal, the real store of prompt markers in the case's
//! own folder and a settable clock. A case that withholds a file lists a served file of the same
//! session in the same body, so a list that is empty for any reason does not pass it.

mod support;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use kr_protocol::ids::{
    ActionId, ApplicationInstanceId, DeviceId, DraftId, EnvironmentId, SessionId, TransferId,
};
use kr_protocol::insertion::ReportedOutcome;
use kr_protocol::scalars::{Nullable, U64, Uuid};
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AttachmentContribution, DraftCreateParams, DraftRecord,
    InsertionMethod, MAX_TRANSFER_RESULT_BYTES, SessionImage, SessionImagesCursor,
    SessionImagesResult,
};
use kr_transfer::prompt_markers::{Carried, FILE_NAME};
use kr_transfer::service::Admission;
use kr_transfer::{ManualClock, SessionRetention, StagingArea, TransferError, TransferService};
use rusqlite::Connection;
use support::{Harness, START_MS};

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([9; 16]))
}

fn another_session() -> SessionId {
    SessionId::new(Uuid::from_bytes([7; 16]))
}

fn side_path(harness: &Harness) -> PathBuf {
    StagingArea::store_path(&harness.host.environment()).with_file_name(FILE_NAME)
}

fn journal_path(harness: &Harness) -> PathBuf {
    StagingArea::store_path(&harness.host.environment())
}

/// The daemon is stopped and started again over the same files.
fn restart(harness: &mut Harness) {
    let fresh = TransferService::with_clock(
        &harness.host.environment(),
        Arc::clone(&harness.clock) as Arc<_>,
    )
    .expect("a transfer service");
    drop(std::mem::replace(&mut harness.service, fresh));
}

/// The stored fence, through a second connection.
fn fence(harness: &Harness) -> i64 {
    Connection::open(side_path(harness))
        .expect("opens the store")
        .query_row("SELECT through_seq FROM prompt_marker_restart", [], |row| {
            row.get(0)
        })
        .expect("reads the fence")
}

fn draft_for(harness: &Harness, session_id: SessionId) -> DraftRecord {
    harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::some(DeviceId::new(Uuid::from_bytes([8; 16]))),
                session_id: Nullable::some(session_id),
                application_instance_id: Nullable::some(ApplicationInstanceId::new(
                    Uuid::from_bytes([10; 16]),
                )),
                text: "have a look at this".to_owned(),
            },
            Some(support::a_binding()),
            None,
            None,
        )
        .expect("creates the draft")
        .draft
}

fn draft(harness: &Harness) -> DraftRecord {
    draft_for(harness, session())
}

/// The next picture: every call returns bytes no earlier call returned.
fn a_picture() -> Vec<u8> {
    static NEXT: AtomicU32 = AtomicU32::new(2);
    support::png(NEXT.fetch_add(1, Ordering::Relaxed), 2)
}

/// Publishes a new picture, named `name`, which no draft holds yet.
fn publish(harness: &Harness, name: &str) -> TransferId {
    harness.publish(&a_picture(), "image/png", name).transfer_id
}

/// Binds the published file `transfer` to `draft`, which is at `revision`, and returns the draft.
fn bind_file(harness: &Harness, draft: &DraftRecord, transfer: TransferId) -> DraftRecord {
    harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                transfer_id: transfer,
                contribution: AttachmentContribution {
                    operation_id: "attach".to_owned(),
                    accepted_media_types: vec![
                        "image/png".to_owned(),
                        "application/octet-stream".to_owned(),
                    ],
                    max_byte_len: U64::new(1024 * 1024),
                    max_count: U64::new(64),
                    insertion_method: InsertionMethod::TypedSubmission,
                    external_destination: Nullable::null(),
                    model_media_capability: false,
                },
            },
            None,
            None,
        )
        .expect("binds the file")
        .draft
}

/// Binds a new picture to `draft` and returns the draft and the file's transfer.
fn bind(harness: &Harness, draft: &DraftRecord, name: &str) -> (DraftRecord, TransferId) {
    let transfer = publish(harness, name);
    (bind_file(harness, draft, transfer), transfer)
}

/// Records a prompt of `draft` to `session_id` under `generation`, at the clock's moment.
fn prompt_to(
    harness: &Harness,
    draft: DraftId,
    session_id: SessionId,
    generation: u64,
) -> kr_transfer::Result<usize> {
    harness.service.record_prompt(
        &harness.actor,
        draft,
        session_id,
        support::an_application(),
        support::a_binding(),
        generation,
        &Admission::none(),
    )
}

fn prompt(harness: &Harness, draft: DraftId, generation: u64) -> kr_transfer::Result<usize> {
    prompt_to(harness, draft, session(), generation)
}

/// One whole page of `session_id`'s list.
fn page_of(
    harness: &Harness,
    session_id: SessionId,
    generation: u64,
    floor_ms: u64,
) -> kr_transfer::Result<SessionImagesResult> {
    harness.service.session_images(
        harness.environment_id(),
        session_id,
        Carried {
            generation,
            floor_ms,
        },
        None,
        MAX_TRANSFER_RESULT_BYTES,
    )
}

/// The first page of the session's list, which these cases keep to one page.
fn list(harness: &Harness, generation: u64, floor_ms: u64) -> Vec<SessionImage> {
    let page = page_of(harness, session(), generation, floor_ms).expect("the list is read");
    assert_eq!(page.next, Nullable::null(), "one page holds it");
    page.images
}

fn ids(images: &[SessionImage]) -> Vec<TransferId> {
    images
        .iter()
        .map(|image| image.handle.transfer_id)
        .collect()
}

fn moment(offset: u64) -> u64 {
    START_MS + offset
}

/// A file prompted to the session, listed under generation 2 with a floor of 0: the served control
/// of the cases that withhold.
fn a_served_file(harness: &Harness, name: &str) -> TransferId {
    let created = draft(harness);
    let (_, file) = bind(harness, &created, name);
    prompt(harness, created.draft_id, 2).expect("records");
    file
}

/// Every row of `table` of the database at `path`, as text.
fn rows(path: &std::path::Path, table: &str) -> Vec<Vec<String>> {
    let connection = Connection::open(path).expect("opens");
    let mut statement = connection
        .prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2"))
        .expect("prepares");
    let width = statement.column_count();
    statement
        .query_map([], |row| {
            (0..width)
                .map(|index| {
                    Ok(match row.get_ref(index)? {
                        rusqlite::types::ValueRef::Blob(bytes) => format!("{bytes:?}"),
                        other => format!("{other:?}"),
                    })
                })
                .collect()
        })
        .expect("reads")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// KR-REQ-13.22: a file a prompt carried to a session is listed with the moment of that prompt and
/// the preview the upload made, whole.
#[test]
fn a_prompted_file_is_listed_with_the_moment_of_its_prompt_and_its_preview() {
    let harness = Harness::create();
    let created = draft(&harness);
    let published = harness.publish(&a_picture(), "image/png", "photo.png");
    let bound = bind_file(&harness, &created, published.transfer_id);
    harness.clock.set(moment(100));
    prompt(&harness, bound.draft_id, 2).expect("records");

    let images = list(&harness, 2, 0);
    assert_eq!(ids(&images), [published.transfer_id]);
    assert_eq!(images[0].sent_at_ms.get(), moment(100));
    assert!(
        images[0].handle.preview.is_present(),
        "the preview is whole"
    );
    assert_eq!(
        images[0].handle.preview, published.preview,
        "the preview is the one the upload made"
    );
    assert_eq!(images[0].handle.content_digest, published.content_digest);
    assert_eq!(images[0].handle.session_id, Nullable::some(session()));
    assert!(
        images[0].handle.submitted,
        "the file is held by the session"
    );
}

/// KR-REQ-13.22: a file bound to a draft after the draft's prompt, with a stamp before that prompt,
/// is not listed by it: no time of the binding decides, only a prompt that carried the file. A
/// later prompt of the draft lists it, with that prompt's moment.
#[test]
fn a_file_bound_after_a_prompt_is_listed_only_once_a_later_prompt_carries_it() {
    let harness = Harness::create();
    // The control: bound at 100, prompted at 200.
    let created = draft(&harness);
    harness.clock.set(moment(100));
    let (current, first) = bind(&harness, &created, "first.png");
    harness.clock.set(moment(200));
    prompt(&harness, created.draft_id, 2).expect("records");
    assert_eq!(ids(&list(&harness, 2, 0)), [first]);

    // The race: the clock reads 100 as the file is bound to the draft that was sent at 200.
    harness.clock.set(moment(100));
    let (_, late) = bind(&harness, &current, "late.png");
    assert_eq!(
        ids(&list(&harness, 2, 0)),
        [first],
        "a binding stamped before the prompt is not carried by it"
    );
    harness.clock.set(moment(300));
    prompt(&harness, created.draft_id, 2).expect("records again");
    let images = list(&harness, 2, 0);
    assert_eq!(ids(&images), [late, first], "newest first");
    assert_eq!(images[0].sent_at_ms.get(), moment(300));
    assert_eq!(
        images[1].sent_at_ms.get(),
        moment(200),
        "the first file keeps its moment"
    );
}

/// KR-REQ-13.22: a file the host settled for a session after a restart, which no prompt it knew of
/// carried, is not listed.
#[test]
fn a_recovered_file_is_not_listed() {
    let harness = Harness::create();
    let served = a_served_file(&harness, "served.png");
    let created = draft(&harness);
    let (_, recovered) = bind(&harness, &created, "recovered.png");
    harness
        .service
        .note_unseen_prompt_sessions(&BTreeSet::from([session()]))
        .expect("notes the session");
    harness
        .service
        .settle_unseen_prompt_sessions()
        .expect("settles");
    assert!(
        harness
            .service
            .attachment_handle(&harness.actor, recovered)
            .expect("reads")
            .submitted,
        "the file was put under the session"
    );
    assert_eq!(ids(&list(&harness, 2, 0)), [served]);
}

/// KR-REQ-13.22: the files of a draft that was not sent, of no session, and of another session are
/// not listed in this session's list; each case has the served file beside it.
#[test]
fn only_the_files_prompts_carried_to_the_session_are_listed() {
    let harness = Harness::create();
    let served = a_served_file(&harness, "served.png");
    // An unsubmitted draft's file, and a published file bound to no draft and no session.
    let unsent = draft(&harness);
    bind(&harness, &unsent, "unsent.png");
    publish(&harness, "free.png");
    // A file carried to another session.
    let theirs = draft_for(&harness, another_session());
    let (_, other) = bind(&harness, &theirs, "theirs.png");
    prompt_to(&harness, theirs.draft_id, another_session(), 2).expect("records");

    assert_eq!(ids(&list(&harness, 2, 0)), [served]);
    let theirs = page_of(&harness, another_session(), 2, 0).expect("their list");
    assert_eq!(
        ids(&theirs.images),
        [other],
        "the other session lists its own"
    );
}

/// KR-REQ-13.22: a binding that had failed when the prompt ran carries no file; once it is bound
/// again and a later prompt carries it, it is listed.
#[test]
fn a_binding_that_failed_when_the_prompt_ran_is_listed_once_a_later_prompt_carries_it() {
    let harness = Harness::create();
    let created = draft(&harness);
    let (current, kept) = bind(&harness, &created, "kept.png");
    let (_, offered) = bind(&harness, &current, "offered.png");
    let owner = ActionId::new(Uuid::from_bytes([31; 16]));
    harness
        .claim(session(), created.draft_id, offered, owner)
        .expect("claims the binding");
    harness
        .report(
            session(),
            &harness.begin_of(session(), created.draft_id, offered, owner),
            ReportedOutcome::Failed {
                detail: "it did not go".to_owned(),
            },
        )
        .expect("reports the failure");
    prompt(&harness, created.draft_id, 2).expect("records");
    assert_eq!(
        ids(&list(&harness, 2, 0)),
        [kept],
        "the failed file is not listed, and its draft's other file is"
    );

    let current = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("reads the draft");
    bind_file(&harness, &current, offered);
    prompt(&harness, created.draft_id, 2).expect("records again");
    let listed: BTreeSet<_> = ids(&list(&harness, 2, 0)).into_iter().collect();
    assert_eq!(listed, BTreeSet::from([kept, offered]));
}

/// KR-REQ-13.22: once a file is listed, nothing done to its binding afterwards moves it: a bind
/// with a later or an earlier stamp and the end of the session leave the item and its moment as
/// they were, because the list reads the marker and no time of a binding.
#[test]
fn a_listed_file_stays_listed_whatever_happens_to_its_binding() {
    let harness = Harness::create();
    let created = draft(&harness);
    harness.clock.set(moment(100));
    let (_, file) = bind(&harness, &created, "photo.png");
    harness.clock.set(moment(200));
    prompt(&harness, created.draft_id, 2).expect("records");
    let before = list(&harness, 2, 0);
    assert_eq!(ids(&before), [file]);

    for at in [moment(900), moment(10)] {
        harness.clock.set(at);
        let current = harness
            .service
            .draft(&harness.actor, created.draft_id)
            .expect("reads the draft");
        bind_file(&harness, &current, file);
        assert_eq!(list(&harness, 2, 0), before, "a bind stamped {at}");
    }
    // An identical record of the draft, after the prompt, writes no row of the journal and none of
    // the store of markers.
    let journal = ["draft_prompts", "uploads"].map(|table| rows(&journal_path(&harness), table));
    let markers = rows(&side_path(&harness), "prompt_markers");
    prompt(&harness, created.draft_id, 2).expect("records again");
    assert_eq!(
        ["draft_prompts", "uploads"].map(|table| rows(&journal_path(&harness), table)),
        journal
    );
    assert_eq!(rows(&side_path(&harness), "prompt_markers"), markers);
    harness.clock.set(moment(1_000));
    harness
        .service
        .end_session_insertions(&BTreeSet::from([session()]))
        .expect("ends the session");
    assert_eq!(list(&harness, 2, 0), before, "the end of the session");
}

/// KR-REQ-13.22: the first marker of a file decides its moment and whether it is listed, whichever
/// draft carried it later, in the order of the commits and not of the stamps; the same draft
/// recorded again changes nothing the file's marker holds.
#[test]
fn the_first_marker_of_a_file_decides_its_moment_and_its_exclusion() {
    // (i) Two drafts carry one file, prompted at 100 and at 300: one item, moment 100, and a bound
    // at 200 withholds it, though the second prompt is later than the bound.
    let harness = Harness::create();
    let first = draft(&harness);
    let (_, file) = bind(&harness, &first, "shared.png");
    harness.clock.set(moment(100));
    prompt(&harness, first.draft_id, 2).expect("records");
    let second = draft(&harness);
    bind_file(&harness, &second, file);
    harness.clock.set(moment(300));
    prompt(&harness, second.draft_id, 2).expect("records");
    let images = list(&harness, 2, 0);
    assert_eq!(ids(&images), [file], "one item");
    assert_eq!(images[0].sent_at_ms.get(), moment(100));
    assert!(
        list(&harness, 2, moment(200)).is_empty(),
        "never shown at the later prompt's moment"
    );

    // (ii) Reversed stamps: the first record carries the later stamp. The moment is the first
    // marker's, and a floor between the two stamps admits it.
    let harness = Harness::create();
    let first = draft(&harness);
    let (_, file) = bind(&harness, &first, "shared.png");
    harness.clock.set(moment(300));
    prompt(&harness, first.draft_id, 2).expect("records");
    let second = draft(&harness);
    bind_file(&harness, &second, file);
    harness.clock.set(moment(100));
    prompt(&harness, second.draft_id, 2).expect("records");
    let images = list(&harness, 2, moment(200));
    assert_eq!(ids(&images), [file]);
    assert_eq!(images[0].sent_at_ms.get(), moment(300));

    // (iii) An earlier generation's first marker, then a current generation's: not listed under
    // the current one, listed under the earlier.
    let harness = Harness::create();
    let first = draft(&harness);
    let (_, file) = bind(&harness, &first, "shared.png");
    prompt(&harness, first.draft_id, 1).expect("records");
    let second = draft(&harness);
    bind_file(&harness, &second, file);
    prompt(&harness, second.draft_id, 2).expect("records");
    assert!(list(&harness, 2, 0).is_empty());
    assert_eq!(ids(&list(&harness, 1, 0)), [file]);

    // (iv) The same draft recorded again, with another generation and another stamp, leaves the
    // marker as it was.
    let harness = Harness::create();
    let created = draft(&harness);
    let (_, file) = bind(&harness, &created, "photo.png");
    harness.clock.set(moment(100));
    prompt(&harness, created.draft_id, 1).expect("records");
    let markers = rows(&side_path(&harness), "prompt_markers");
    harness.clock.set(moment(400));
    prompt(&harness, created.draft_id, 2).expect("records again");
    assert_eq!(rows(&side_path(&harness), "prompt_markers"), markers);
    let images = list(&harness, 1, 0);
    assert_eq!(ids(&images), [file]);
    assert_eq!(images[0].sent_at_ms.get(), moment(100));
    assert!(list(&harness, 2, 0).is_empty());
}

/// KR-REQ-13.22: the floor admits a file stamped at it and withholds one stamped before it.
#[test]
fn the_floor_admits_a_file_stamped_at_it_and_withholds_one_stamped_before_it() {
    let harness = Harness::create();
    let created = draft(&harness);
    let (_, file) = bind(&harness, &created, "photo.png");
    harness.clock.set(moment(500));
    prompt(&harness, created.draft_id, 2).expect("records");
    assert_eq!(ids(&list(&harness, 2, moment(500))), [file]);
    assert!(list(&harness, 2, moment(501)).is_empty());
}

/// KR-REQ-13.22: a file is listed only by a read made under the generation its first marker was
/// stamped with, whatever the floor says; a marker of an earlier generation whose stamp is above
/// a floor that went back is still withheld.
#[test]
fn a_file_is_listed_only_under_the_generation_it_was_stamped_with() {
    let harness = Harness::create();
    let mut files = Vec::new();
    for generation in [3, 4, 5] {
        let created = draft(&harness);
        let (_, file) = bind(&harness, &created, "photo.png");
        harness.clock.set(moment(1_000));
        prompt(&harness, created.draft_id, generation).expect("records");
        files.push(file);
    }
    assert_eq!(ids(&list(&harness, 5, 0)), [files[2]]);
    assert_eq!(ids(&list(&harness, 4, 0)), [files[1]]);
    assert!(
        list(&harness, 6, 0).is_empty(),
        "no marker of a later generation"
    );
    // The floor went back to 700: the stamp of 1000 is above it, and the generation withholds.
    assert_eq!(ids(&list(&harness, 5, moment(700))), [files[2]]);
}

/// A start that is restart-bound puts what the store held behind the fence for good: a later
/// start, whatever it says and whatever the floor it reads, withholds the file, while a marker
/// recorded after the start is listed until the next restart-bound start.
#[test]
fn a_file_a_restart_bound_start_fenced_stays_withheld_at_every_later_start() {
    // Order A: no valid pair, generation 2. The marker of the first boot is listed in it; the
    // second start (floor 1301) and the third, after the clock went back (floor 701), withhold it.
    let mut harness = Harness::create();
    harness.service.note_restart(2, true).expect("start 1");
    let created = draft(&harness);
    harness.clock.set(moment(1_000));
    let (current, file) = bind(&harness, &created, "photo.png");
    prompt(&harness, created.draft_id, 2).expect("records");
    assert_eq!(ids(&list(&harness, 2, moment(901))), [file]);
    restart(&mut harness);
    harness.service.note_restart(2, true).expect("start 2");
    assert!(list(&harness, 2, moment(1_301)).is_empty());
    restart(&mut harness);
    harness.service.note_restart(2, true).expect("start 3");
    assert!(
        list(&harness, 2, moment(701)).is_empty(),
        "the floor alone would admit it"
    );
    assert_eq!(fence(&harness), 1);
    // Order D: a marker recorded in this boot is above the fence and is listed.
    let (_, late) = bind(&harness, &current, "late.png");
    prompt(&harness, created.draft_id, 2).expect("records");
    assert_eq!(ids(&list(&harness, 2, moment(701))), [late]);

    // Order B: a start that vouches, a start that cannot (the clock went back), a start that
    // vouches again: the file recorded in the first is listed there and withheld in both later ones.
    let mut harness = Harness::create();
    harness.service.note_restart(2, false).expect("start 1");
    let created = draft(&harness);
    harness.clock.set(moment(1_200));
    let (_, file) = bind(&harness, &created, "photo.png");
    prompt(&harness, created.draft_id, 2).expect("records");
    assert_eq!(ids(&list(&harness, 2, moment(1_001))), [file]);
    restart(&mut harness);
    harness.service.note_restart(2, true).expect("start 2");
    assert!(list(&harness, 2, moment(1_001)).is_empty());
    restart(&mut harness);
    harness.service.note_restart(2, false).expect("start 3");
    assert!(
        list(&harness, 2, moment(1_001)).is_empty(),
        "the start that vouches again does not bring it back"
    );

    // Order C: the start that cannot vouch serves no read at all, and the next start that can
    // still withholds the file.
    let mut harness = Harness::create();
    harness.service.note_restart(2, false).expect("start 1");
    let created = draft(&harness);
    harness.clock.set(moment(1_200));
    bind(&harness, &created, "photo.png");
    prompt(&harness, created.draft_id, 2).expect("records");
    restart(&mut harness);
    harness.service.note_restart(2, true).expect("start 2");
    restart(&mut harness);
    harness.service.note_restart(2, false).expect("start 3");
    assert!(list(&harness, 2, moment(1_001)).is_empty());
}

/// Starts that vouch for their moment, and the generation 0 reading, withhold nothing: a normal
/// restart does not empty the list.
#[test]
fn a_start_that_vouches_for_its_moment_does_not_withhold_the_list() {
    let mut harness = Harness::create();
    let created = draft(&harness);
    harness.clock.set(moment(1_000));
    let (_, file) = bind(&harness, &created, "photo.png");
    prompt(&harness, created.draft_id, 2).expect("records");
    for _ in 0..3 {
        restart(&mut harness);
        harness.service.note_restart(2, false).expect("a start");
        assert_eq!(ids(&list(&harness, 2, moment(501))), [file]);
        assert_eq!(fence(&harness), 0);
    }

    let mut harness = Harness::create();
    let created = draft(&harness);
    let (_, file) = bind(&harness, &created, "photo.png");
    prompt(&harness, created.draft_id, 0).expect("records");
    restart(&mut harness);
    harness.service.note_restart(0, false).expect("a start");
    assert_eq!(ids(&list(&harness, 0, 0)), [file]);
    assert_eq!(fence(&harness), 0);
}

/// A store that is closed refuses the list by name, with the code of a store that cannot be read,
/// where an empty page would pass for a session with nothing to show; a raise that could not be
/// committed closes it for the boot.
#[test]
fn a_closed_store_refuses_the_list_and_does_not_answer_with_an_empty_page() {
    let refused = |harness: &Harness| {
        matches!(
            page_of(harness, session(), 2, 0),
            Err(TransferError::StoreUnavailable { .. })
        )
    };

    // A store at a version this build does not read.
    let host = kr_ipc::testing::TempHost::create();
    let side = StagingArea::store_path(&host.environment()).with_file_name(FILE_NAME);
    let folder = side.parent().expect("a directory");
    std::fs::create_dir_all(folder).expect("makes it");
    #[cfg(unix)]
    std::fs::set_permissions(folder, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .expect("makes it the host's alone");
    Connection::open(&side)
        .expect("makes the file")
        .execute_batch(
            "CREATE TABLE prompt_markers_schema (version INTEGER NOT NULL);
             INSERT INTO prompt_markers_schema VALUES (9);",
        )
        .expect("writes another version");
    let clock = Arc::new(ManualClock::new(START_MS));
    let service = TransferService::with_clock(&host.environment(), Arc::clone(&clock) as Arc<_>)
        .expect("a transfer service");
    let harness = Harness {
        service,
        clock,
        actor: kr_protocol::ids::ActorId::new("local:transfer-test").expect("a principal"),
        host,
    };
    assert!(refused(&harness), "a store at another version is closed");

    // A raise that cannot commit: a second connection holds the write lock while the start
    // raises, over a store that holds a marker.
    let mut harness = Harness::create();
    a_served_file(&harness, "photo.png");
    restart(&mut harness);
    let lock = Connection::open(side_path(&harness)).expect("opens");
    lock.execute_batch("BEGIN IMMEDIATE")
        .expect("holds the lock");
    harness
        .service
        .note_restart(2, true)
        .expect("the start goes on");
    lock.execute_batch("ROLLBACK").expect("releases");
    assert!(
        refused(&harness),
        "a raise that did not commit closes the store"
    );
    restart(&mut harness);
    harness
        .service
        .note_restart(2, true)
        .expect("the next start");
    assert!(
        !refused(&harness),
        "the store is open again and lists nothing"
    );
}

/// A marker that could not be written leaves the file out of the list until the next record that
/// names it writes the first marker: the prompt is recorded either way.
#[test]
fn a_file_whose_marker_could_not_be_written_is_listed_once_a_later_record_writes_one() {
    let host = kr_ipc::testing::TempHost::create();
    let side = StagingArea::store_path(&host.environment()).with_file_name(FILE_NAME);
    let folder = side.parent().expect("a directory");
    std::fs::create_dir_all(folder).expect("makes it");
    #[cfg(unix)]
    std::fs::set_permissions(folder, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .expect("makes it the host's alone");
    Connection::open(&side)
        .expect("makes the file")
        .execute_batch(
            "CREATE TABLE prompt_markers_schema (version INTEGER NOT NULL);
             INSERT INTO prompt_markers_schema VALUES (9);",
        )
        .expect("writes another version");
    let clock = Arc::new(ManualClock::new(START_MS));
    let service = TransferService::with_clock(&host.environment(), Arc::clone(&clock) as Arc<_>)
        .expect("a transfer service");
    let mut harness = Harness {
        service,
        clock,
        actor: kr_protocol::ids::ActorId::new("local:transfer-test").expect("a principal"),
        host,
    };
    let created = draft(&harness);
    let (_, file) = bind(&harness, &created, "photo.png");
    assert!(matches!(prompt(&harness, created.draft_id, 2), Ok(1)));
    assert_eq!(
        rows(&journal_path(&harness), "draft_prompts").len(),
        1,
        "the journal's record exists"
    );
    assert!(
        page_of(&harness, session(), 2, 0).is_err(),
        "the closed store lists nothing"
    );
    for suffix in ["", "-wal", "-shm"] {
        let mut name = side_path(&harness).into_os_string();
        name.push(suffix);
        let _ = std::fs::remove_file(name);
    }
    restart(&mut harness);
    assert!(
        list(&harness, 2, 0).is_empty(),
        "no marker, so nothing listed"
    );
    harness.clock.set(moment(700));
    prompt(&harness, created.draft_id, 2).expect("records again");
    let images = list(&harness, 2, 0);
    assert_eq!(ids(&images), [file]);
    assert_eq!(images[0].sent_at_ms.get(), moment(700));
}

/// What a session's retention keeps: a stand-in host that retains the sessions it names.
struct Retains(BTreeSet<SessionId>);

impl SessionRetention for Retains {
    fn retained(&self, sessions: &BTreeSet<SessionId>) -> kr_transfer::Result<BTreeSet<SessionId>> {
        Ok(sessions.intersection(&self.0).copied().collect())
    }

    fn clock_is_proven(&self, _reading: kr_protocol::scalars::TimestampMs) -> bool {
        true
    }
}

/// KR-REQ-13.22: a file whose session's retention ended is expired by the sweep, its payload goes
/// from the staging folder, and the list shows nothing of it though its row still holds the
/// preview bytes; a file of a session that is still retained is listed.
#[test]
fn a_file_whose_retention_ended_is_not_listed() {
    let harness = Harness::create();
    let gone = a_served_file(&harness, "gone.png");
    let theirs = draft_for(&harness, another_session());
    let (_, kept) = bind(&harness, &theirs, "kept.png");
    prompt_to(&harness, theirs.draft_id, another_session(), 2).expect("records");
    assert_eq!(ids(&list(&harness, 2, 0)), [gone]);

    let swept = harness
        .service
        .sweep(&Retains(BTreeSet::from([another_session()])))
        .expect("sweeps");
    assert_eq!(swept.expired_attachments, 1);
    let stored: Option<Vec<u8>> = Connection::open(journal_path(&harness))
        .expect("opens")
        .query_row(
            "SELECT preview FROM uploads WHERE transfer_id = ?1 AND state = 'expired'",
            [gone.get().as_bytes().to_vec()],
            |row| row.get(0),
        )
        .expect("the row is expired");
    assert!(stored.is_some(), "the row still holds its preview bytes");
    let staged = std::fs::read_dir(harness.service.staging().complete().display_path())
        .expect("reads the completed area")
        .count();
    assert_eq!(staged, 1, "only the retained file's payload is left");
    assert!(
        list(&harness, 2, 0).is_empty(),
        "the state is what withholds it"
    );
    let theirs = page_of(&harness, another_session(), 2, 0).expect("their list");
    assert_eq!(ids(&theirs.images), [kept]);
}

/// A page is filled until the next file would take its whole encoding over the budget: every
/// page is within the budget, every file appears once across the pages, newest first, none of
/// another session's, and a prompt made between two pages changes none already returned.
#[test]
fn pages_cover_every_file_once_within_the_budget() {
    let harness = Harness::create();
    // A prompt for each file, in its own draft so that the moments differ.
    let mut files = Vec::new();
    for number in 0..6_u64 {
        let created = draft(&harness);
        let (_, file) = bind(&harness, &created, "photo.png");
        harness.clock.set(moment(100 + number));
        prompt(&harness, created.draft_id, 2).expect("records");
        files.push(file);
    }
    files.reverse();
    let theirs = draft_for(&harness, another_session());
    bind(&harness, &theirs, "theirs.png");
    prompt_to(&harness, theirs.draft_id, another_session(), 2).expect("records");

    let whole = page_of(&harness, session(), 2, 0).expect("reads");
    assert_eq!(ids(&whole.images), files, "newest first");
    assert_eq!(whole.next, Nullable::null());
    let one = kr_cbor::to_canonical_vec(&SessionImagesResult {
        images: whole.images[..1].to_vec(),
        next: Nullable::some(SessionImagesCursor {
            sent_at_ms: whole.images[0].sent_at_ms,
            transfer_id: files[0],
        }),
    })
    .expect("encodes")
    .len() as u64;
    // Room for two files and not for three.
    let budget = one * 2 + one / 2;

    let mut seen = Vec::new();
    let mut after: Option<SessionImagesCursor> = None;
    let mut pages = 0;
    loop {
        let page = harness
            .service
            .session_images(
                harness.environment_id(),
                session(),
                Carried {
                    generation: 2,
                    floor_ms: 0,
                },
                after.as_ref(),
                budget,
            )
            .expect("a page");
        assert!(
            kr_cbor::to_canonical_vec(&page).expect("encodes").len() as u64 <= budget,
            "the page's whole encoding is within the budget"
        );
        assert!(
            !page.images.is_empty(),
            "a page that has a successor holds a file"
        );
        pages += 1;
        if pages == 1 {
            // A prompt between the pages, stamped before and after the cursor: no page already
            // returned changes, and neither file is required to appear.
            for at in [moment(1), moment(900)] {
                let created = draft(&harness);
                bind(&harness, &created, "between.png");
                harness.clock.set(at);
                prompt(&harness, created.draft_id, 2).expect("records");
            }
        }
        seen.extend(ids(&page.images));
        match page.next.0 {
            Some(cursor) => {
                assert_eq!(
                    cursor.transfer_id,
                    page.images.last().expect("a file").handle.transfer_id,
                    "the cursor is the position of the page's last file"
                );
                after = Some(cursor);
            }
            None => break,
        }
    }
    assert!(pages >= 3, "six files do not fit in fewer pages: {pages}");
    let unique: BTreeSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), seen.len(), "no file appears twice");
    for file in &files {
        assert!(
            seen.contains(file),
            "every file eligible at the first page appears"
        );
    }
    assert!(
        seen.iter()
            .take(files.len().min(2))
            .eq(files.iter().take(2)),
        "the first page is the newest two"
    );
}

/// A batch of candidates the journal rejects does not end the list: the scan goes on to the
/// next batch, and an empty list is a success with no cursor.
#[test]
fn a_batch_the_journal_rejects_is_followed_by_the_next() {
    let harness = Harness::create();
    // An empty list is a success and carries no cursor.
    let page = page_of(&harness, session(), 2, 0).expect("reads");
    assert!(page.images.is_empty());
    assert_eq!(page.next, Nullable::null());

    // One old file, then enough newer files that a batch of the scan holds only rejected ones.
    let old = a_served_file(&harness, "old.png");
    harness.clock.set(moment(1_000));
    let mut rejected = Vec::new();
    for _ in 0..40 {
        let created = draft(&harness);
        let (_, file) = bind(&harness, &created, "photo.png");
        prompt(&harness, created.draft_id, 2).expect("records");
        rejected.push(file);
    }
    let connection = Connection::open(journal_path(&harness)).expect("opens");
    for file in &rejected {
        connection
            .execute(
                "UPDATE uploads SET state = 'expired' WHERE transfer_id = ?1",
                [file.get().as_bytes().to_vec()],
            )
            .expect("expires the row");
    }
    drop(connection);
    let page = page_of(&harness, session(), 2, 0).expect("reads");
    assert_eq!(ids(&page.images), [old]);
    assert_eq!(page.next, Nullable::null());
}

/// KR-REQ-13.22: files whose first prompts carried one moment are paged in the order of their
/// transfers, descending, and a page after a cursor starts at the file after the cursor's own: no
/// file of that moment is skipped or listed twice.
#[test]
fn files_prompted_at_one_moment_are_paged_in_the_order_of_their_transfer_ids() {
    let harness = Harness::create();
    harness.clock.set(moment(100));
    let mut expected = Vec::new();
    for _ in 0..5 {
        let created = draft(&harness);
        let (_, file) = bind(&harness, &created, "photo.png");
        prompt(&harness, created.draft_id, 2).expect("records");
        expected.push(file);
    }
    expected.sort_by_key(|file| std::cmp::Reverse(*file.get().as_bytes()));

    let whole = page_of(&harness, session(), 2, 0).expect("reads");
    assert_eq!(ids(&whole.images), expected, "descending by transfer");
    let one = kr_cbor::to_canonical_vec(&SessionImagesResult {
        images: whole.images[..1].to_vec(),
        next: Nullable::some(SessionImagesCursor {
            sent_at_ms: whole.images[0].sent_at_ms,
            transfer_id: expected[0],
        }),
    })
    .expect("encodes")
    .len() as u64;
    // Room for two files and not for three.
    let budget = one * 2 + one / 2;

    let mut seen = Vec::new();
    let mut after: Option<SessionImagesCursor> = None;
    let mut pages = 0;
    loop {
        let page = harness
            .service
            .session_images(
                harness.environment_id(),
                session(),
                Carried {
                    generation: 2,
                    floor_ms: 0,
                },
                after.as_ref(),
                budget,
            )
            .expect("a page");
        pages += 1;
        assert!(pages <= 5, "the pages end");
        seen.extend(ids(&page.images));
        match page.next.0 {
            Some(cursor) => after = Some(cursor),
            None => break,
        }
    }
    assert!(pages >= 3, "five files do not fit in fewer pages: {pages}");
    assert_eq!(
        seen, expected,
        "every file once, in the order of a whole read"
    );
}

/// KR-REQ-13.22: a prompted file that holds no preview is not listed, though its marker is held and
/// its upload is published; the served picture of the same session is listed beside it.
#[test]
fn a_prompted_file_without_a_preview_is_not_listed() {
    let harness = Harness::create();
    let served = a_served_file(&harness, "served.png");
    let created = draft(&harness);
    let plain = harness.publish(b"plain bytes", "application/octet-stream", "notes.bin");
    assert!(
        !plain.preview.is_present(),
        "a file that is no picture holds no preview"
    );
    bind_file(&harness, &created, plain.transfer_id);
    prompt(&harness, created.draft_id, 2).expect("records");
    assert_eq!(
        rows(&side_path(&harness), "prompt_markers").len(),
        2,
        "the plain file's marker is held"
    );
    assert_eq!(ids(&list(&harness, 2, 0)), [served]);
}

/// KR-REQ-13.22: a marker whose draft the journal holds no prompt for is not listed: the journal
/// is asked about every candidate, and the marker alone does not list a file.
#[test]
fn a_marker_the_journal_holds_no_prompt_for_is_not_listed() {
    let harness = Harness::create();
    let served = a_served_file(&harness, "served.png");
    let created = draft(&harness);
    let (_, orphan) = bind(&harness, &created, "orphan.png");
    prompt(&harness, created.draft_id, 2).expect("records");
    let listed: BTreeSet<_> = ids(&list(&harness, 2, 0)).into_iter().collect();
    assert_eq!(
        listed,
        BTreeSet::from([served, orphan]),
        "the control lists both"
    );

    let removed = Connection::open(journal_path(&harness))
        .expect("opens")
        .execute(
            "DELETE FROM draft_prompts WHERE draft_id = ?1",
            [created.draft_id.get().as_bytes().to_vec()],
        )
        .expect("removes the journal's prompt row");
    assert_eq!(removed, 1);
    assert_eq!(ids(&list(&harness, 2, 0)), [served]);
}

/// KR-REQ-13.22: a read made for another environment is refused by name, and the host's own is
/// served in the same body.
#[test]
fn a_read_for_another_environment_is_refused() {
    let harness = Harness::create();
    let served = a_served_file(&harness, "served.png");
    let carried = Carried {
        generation: 2,
        floor_ms: 0,
    };
    let elsewhere = EnvironmentId::new(Uuid::from_bytes([201; 16]));
    let refused = harness
        .service
        .session_images(
            elsewhere,
            session(),
            carried,
            None,
            MAX_TRANSFER_RESULT_BYTES,
        )
        .expect_err("another environment is refused");
    assert!(
        matches!(refused, TransferError::WrongEnvironment { .. }),
        "{refused:?}"
    );
    assert_eq!(ids(&list(&harness, 2, 0)), [served]);
}
