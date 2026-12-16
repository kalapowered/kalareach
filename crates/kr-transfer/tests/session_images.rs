//! The list of the images a session's prompts carried: which files it holds, in which order, and
//! what withholds a file.
//!
//! Everything here runs against the real journal, the real store of prompt markers in the case's
//! own folder and a settable clock. A case that withholds a file lists a served file of the same
//! session in the same body, so a list that is empty for any reason does not pass it.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use kr_protocol::broker::ActionProvenance;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{
    ActionId, ApplicationInstanceId, DeviceId, DraftId, EnvironmentId, SessionId, TransferId,
};
use kr_protocol::insertion::{InsertionBegin, ReportedOutcome};
use kr_protocol::scalars::{Nullable, U64, Uuid};
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AttachmentContribution, DraftCreateParams, DraftRecord,
    InsertionMethod, InsertionState, MAX_TRANSFER_RESULT_BYTES, SessionImage, SessionImagesCursor,
    SessionImagesResult,
};
use kr_transfer::prompt_markers::{Carried, FILE_NAME};
use kr_transfer::service::Admission;
use kr_transfer::{ManualClock, SessionRetention, StagingArea, TransferError, TransferService};
use rusqlite::Connection;
use support::{BOOT_NOW_MS, Harness, START_MS, boot_clock_at};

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
        harness.service.draft(&harness.actor, draft)?.revision,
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

/// The cursor that names `image`'s position in the list.
fn cursor_of(image: &SessionImage) -> SessionImagesCursor {
    SessionImagesCursor {
        sent_at_ms: image.sent_at_ms,
        transfer_id: image.handle.transfer_id,
    }
}

/// The whole canonical encoding of a page that holds `images` and ends with `next`.
fn encoded(images: &[SessionImage], next: Option<SessionImagesCursor>) -> u64 {
    kr_cbor::to_canonical_vec(&SessionImagesResult {
        images: images.to_vec(),
        next: Nullable(next),
    })
    .expect("encodes")
    .len() as u64
}

/// The room `image` takes in a page: the whole encoding of a page of it alone, followed by the
/// cursor that names it.
fn room_of(image: &SessionImage) -> u64 {
    encoded(std::slice::from_ref(image), Some(cursor_of(image)))
}

/// The whole canonical encoding of `page`.
fn encoded_page(page: &SessionImagesResult) -> u64 {
    kr_cbor::to_canonical_vec(page).expect("encodes").len() as u64
}

/// The pages of the session's list under `size_budget`: each cursor past the one before it, and the
/// list ends. A case asserts that every page is within the budget.
fn pages_within(harness: &Harness, size_budget: u64) -> Vec<SessionImagesResult> {
    let mut pages = Vec::new();
    let mut after: Option<SessionImagesCursor> = None;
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
                size_budget,
            )
            .expect("a page");
        let next = page.next.0;
        pages.push(page);
        let Some(cursor) = next else {
            return pages;
        };
        assert_ne!(Some(cursor), after, "the cursor moved past the one before");
        assert!(
            pages.len() < 12,
            "the list ends: {} pages so far",
            pages.len()
        );
        after = Some(cursor);
    }
}

/// The pages `list` splits into under `size_budget` when each file is placed by encoding the whole
/// page that holds it, with the cursor that names it when a file follows it: how a page was
/// measured before its size was kept as a running sum. Every file fits a page of its own.
fn split_by_whole_encoding(list: &[SessionImage], size_budget: u64) -> Vec<SessionImagesResult> {
    let mut pages = Vec::new();
    let mut start = 0;
    while start < list.len() {
        let mut end = start;
        while end < list.len() {
            let next = (end + 1 < list.len()).then(|| cursor_of(&list[end]));
            if encoded(&list[start..=end], next) > size_budget {
                break;
            }
            end += 1;
        }
        assert!(end > start, "a file fits a page of its own");
        let next = (end < list.len()).then(|| cursor_of(&list[end - 1]));
        pages.push(SessionImagesResult {
            images: list[start..end].to_vec(),
            next: Nullable(next),
        });
        start = end;
    }
    pages
}

/// Every budget, from the one that holds any one file of `list` up, that is one byte short of,
/// exactly, or one byte over the whole encoding of a page of `windows`, a pair of positions in
/// `list` where a page begins and where it ends.
fn budgets_around(list: &[SessionImage], windows: &[(usize, usize)]) -> BTreeSet<u64> {
    let each = |at: usize| {
        let next = (at + 1 < list.len()).then(|| cursor_of(&list[at]));
        encoded(&list[at..=at], next)
    };
    let floor = (0..list.len()).map(each).max().expect("a list");
    let mut budgets = BTreeSet::new();
    for &(start, end) in windows {
        let next = (end < list.len()).then(|| cursor_of(&list[end - 1]));
        let exact = encoded(&list[start..end], next);
        budgets.extend(
            [exact - 1, exact, exact + 1]
                .into_iter()
                .filter(|b| *b >= floor),
        );
    }
    budgets
}

/// A copy of one picture, named `name`, bound to a draft of its own and prompted to the session at
/// the clock's moment: the room a file made this way takes in a page depends on the length of
/// `name` alone, whatever ran before it.
fn prompted_copy(harness: &Harness, name: &str) -> TransferId {
    let created = draft(harness);
    let file = harness
        .publish(&support::png(4, 2), "image/png", name)
        .transfer_id;
    bind_file(harness, &created, file);
    prompt(harness, created.draft_id, 2).expect("records");
    file
}

/// `count` files of the session, each a copy of one picture, prompted one moment apart, newest
/// first.
fn served_files(harness: &Harness, count: u64) -> Vec<TransferId> {
    let mut files = Vec::new();
    for number in 0..count {
        harness.clock.set(moment(100 + number));
        files.push(prompted_copy(harness, "photo.png"));
    }
    files.reverse();
    files
}

/// A file prompted to the session, listed under generation 2 with a floor of 0: the served control
/// of the cases that withhold.
fn a_served_file(harness: &Harness, name: &str) -> TransferId {
    let created = draft(harness);
    let (_, file) = bind(harness, &created, name);
    prompt(harness, created.draft_id, 2).expect("records");
    file
}

/// The cells of one row, as text.
fn cells(row: &rusqlite::Row<'_>, width: usize) -> rusqlite::Result<Vec<String>> {
    (0..width)
        .map(|index| {
            Ok(match row.get_ref(index)? {
                rusqlite::types::ValueRef::Blob(bytes) => format!("{bytes:?}"),
                other => format!("{other:?}"),
            })
        })
        .collect()
}

/// Every row of `table` of the database at `path`, as text.
fn rows(path: &std::path::Path, table: &str) -> Vec<Vec<String>> {
    let connection = Connection::open(path).expect("opens");
    let mut statement = connection
        .prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2"))
        .expect("prepares");
    let width = statement.column_count();
    statement
        .query_map([], |row| cells(row, width))
        .expect("reads")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// Every row of every table of every store the journal's folder holds, as text, the tables SQLite
/// keeps for its own sequences among them. The key is the store's file name and the table's name;
/// the rows of a table are sorted.
fn everything_stored(harness: &Harness) -> BTreeMap<(String, String), Vec<Vec<String>>> {
    let folder = journal_path(harness)
        .parent()
        .expect("the journal lies in a folder")
        .to_path_buf();
    let mut stored = BTreeMap::new();
    for entry in std::fs::read_dir(&folder).expect("reads the folder") {
        let path = entry.expect("an entry").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        if !(name.ends_with(".sqlite") || name.ends_with(".sqlite3")) {
            continue;
        }
        let connection = Connection::open(&path).expect("opens");
        let tables: Vec<String> = connection
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .expect("prepares")
            .query_map([], |row| row.get(0))
            .expect("reads")
            .collect::<Result<_, _>>()
            .expect("names");
        for table in tables {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM \"{table}\""))
                .expect("prepares");
            let width = statement.column_count();
            let mut found: Vec<Vec<String>> = statement
                .query_map([], |row| cells(row, width))
                .expect("reads")
                .collect::<Result<_, _>>()
                .expect("rows");
            found.sort();
            stored.insert((name.clone(), table), found);
        }
    }
    stored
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

/// KR-REQ-13.22: what happens to an offer after the prompt that carried its file changes nothing the
/// list reads. The same settled report again is answered as it stands and changes no row of any
/// table of the journal or of the stores beside it, nor any sequence; a report that differs, one
/// from another action, a claim, and a prompt while an offer is in flight are refused and write
/// no marker either.
#[test]
fn an_offer_after_a_prompt_changes_nothing_the_list_reads() {
    let harness = Harness::create();
    let created = draft(&harness);
    harness.clock.set(moment(100));
    let (current, kept) = bind(&harness, &created, "kept.png");
    let (_, offered) = bind(&harness, &current, "offered.png");
    let owner = ActionId::new(Uuid::from_bytes([61; 16]));
    harness
        .claim(session(), created.draft_id, offered, owner)
        .expect("claims the binding");
    let begin = harness.begin_of(session(), created.draft_id, offered, owner);
    let accepted = || ReportedOutcome::AcceptedByAgent {
        provenance: ActionProvenance::UpstreamTypedRpc,
        evidence: "the agent took it".to_owned(),
    };
    assert_eq!(
        harness
            .report(session(), &begin, accepted())
            .expect("settles the offer"),
        InsertionState::AcceptedByAgent
    );
    harness.clock.set(moment(200));
    prompt(&harness, created.draft_id, 2).expect("records");
    let before = list(&harness, 2, 0);
    assert!(
        ids(&before).contains(&kept),
        "the file the offer did not name is listed"
    );

    let recorded = everything_stored(&harness);
    for table in [
        "events",
        "grants",
        "prompt_marker_restart",
        "sqlite_sequence",
    ] {
        assert!(
            recorded.keys().any(|(_, stored)| stored == table),
            "the comparison reads {table}"
        );
    }
    let markers = rows(&side_path(&harness), "prompt_markers");

    assert_eq!(
        harness
            .report(session(), &begin, accepted())
            .expect("the same report again"),
        InsertionState::AcceptedByAgent
    );
    assert_eq!(
        everything_stored(&harness),
        recorded,
        "the repeat wrote nothing to any table of any store"
    );

    let other = harness
        .report(
            session(),
            &begin,
            ReportedOutcome::Failed {
                detail: "it did not go".to_owned(),
            },
        )
        .expect_err("a report that differs");
    assert_eq!(other.code(), ErrorCode::DraftConflict);
    let mut stranger = begin.clone();
    stranger.action_id = ActionId::new(Uuid::from_bytes([62; 16]));
    let foreign = harness
        .report(session(), &stranger, accepted())
        .expect_err("a report from another action");
    assert_eq!(foreign.code(), ErrorCode::DraftConflict);
    let late = InsertionBegin {
        action_id: ActionId::new(Uuid::from_bytes([63; 16])),
        transfer_id: kept,
        max_count: U64::new(4),
        deadline_boot_ms: U64::new(BOOT_NOW_MS + 60_000),
        ..begin.clone()
    };
    let claim = harness
        .service
        .insertion_begin(
            &harness.actor,
            session(),
            &late,
            &boot_clock_at(BOOT_NOW_MS),
        )
        .expect_err("a claim after the prompt");
    assert_eq!(claim.code(), ErrorCode::DraftConflict);

    // A prompt of a draft one of whose offers is in flight is refused, and lists nothing.
    let busy = draft(&harness);
    let (_, in_flight) = bind(&harness, &busy, "busy.png");
    harness
        .claim(
            session(),
            busy.draft_id,
            in_flight,
            ActionId::new(Uuid::from_bytes([64; 16])),
        )
        .expect("claims the binding");
    let refused =
        prompt(&harness, busy.draft_id, 2).expect_err("a prompt while an offer is in flight");
    assert_eq!(refused.code(), ErrorCode::DraftConflict);

    assert_eq!(list(&harness, 2, 0), before, "nothing the list reads moved");
    assert_eq!(
        rows(&side_path(&harness), "prompt_markers"),
        markers,
        "no marker was written by any of them"
    );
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
    // A prompt for each file, in its own draft so that the moments differ, and a copy of one
    // picture so that the budget below is every file's room, whatever ran before.
    let files = served_files(&harness, 6);
    let theirs = draft_for(&harness, another_session());
    bind(&harness, &theirs, "theirs.png");
    prompt_to(&harness, theirs.draft_id, another_session(), 2).expect("records");

    let whole = page_of(&harness, session(), 2, 0).expect("reads");
    assert_eq!(ids(&whole.images), files, "newest first");
    assert_eq!(whole.next, Nullable::null());
    // The budget below is one file's room, so every file must take the same.
    let rooms: Vec<u64> = whole.images.iter().map(room_of).collect();
    let one = rooms[0];
    assert!(
        rooms.iter().all(|room| *room == one),
        "every file takes the same room in a page: {rooms:?}"
    );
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
                harness.clock.set(at);
                prompted_copy(&harness, "between.png");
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
                assert_ne!(Some(cursor), after, "the cursor moved past the one before");
                assert!(pages < 12, "the list ends: {pages} pages so far");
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
    // Copies of one picture: the budget below is one file's room, and pictures of different sizes
    // would let five files fit in two pages.
    let mut expected: Vec<_> = (0..5)
        .map(|_| prompted_copy(&harness, "photo.png"))
        .collect();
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

/// KR-REQ-13.22: the page is measured as it is sent. A list that fits whole is one page with no
/// cursor, though its last file with a cursor after it would not fit, and a budget one byte short
/// of it splits the list without losing or repeating a file.
#[test]
fn a_list_that_fits_one_page_whole_is_not_split() {
    let harness = Harness::create();
    let files = served_files(&harness, 3);
    let whole = page_of(&harness, session(), 2, 0).expect("reads");
    assert_eq!(ids(&whole.images), files);
    assert_eq!(whole.next, Nullable::null());
    let exact = encoded(&whole.images, None);
    assert!(
        encoded(&whole.images, Some(cursor_of(&whole.images[2]))) > exact,
        "a cursor after the last file takes the page over the budget"
    );

    let pages = pages_within(&harness, exact);
    assert!(
        pages.iter().all(|page| encoded_page(page) <= exact),
        "every page is within the budget"
    );
    assert_eq!(pages.len(), 1, "a list that fits whole is one page");
    assert_eq!(ids(&pages[0].images), files);
    assert_eq!(pages[0].next, Nullable::null());

    let short = exact - 1;
    let pages = pages_within(&harness, short);
    assert!(
        pages.iter().all(|page| encoded_page(page) <= short),
        "every page is within the budget"
    );
    assert!(pages.len() >= 2, "a list that does not fit whole is split");
    let seen: Vec<_> = pages.iter().flat_map(|page| ids(&page.images)).collect();
    assert_eq!(seen, files, "every file once, in order");
}

/// KR-REQ-13.22: one file that fits a page with no cursor is listed, not dropped as too large.
#[test]
fn a_single_file_that_fits_a_page_is_listed() {
    let harness = Harness::create();
    let file = a_served_file(&harness, "photo.png");
    let whole = page_of(&harness, session(), 2, 0).expect("reads");
    assert_eq!(ids(&whole.images), [file]);
    let exact = encoded(&whole.images, None);
    assert!(
        encoded(&whole.images, Some(cursor_of(&whole.images[0]))) > exact,
        "a cursor takes the page over the budget"
    );

    let pages = pages_within(&harness, exact);
    assert!(
        pages.iter().all(|page| encoded_page(page) <= exact),
        "every page is within the budget"
    );
    assert_eq!(pages.len(), 1);
    assert_eq!(ids(&pages[0].images), [file]);
    assert_eq!(pages[0].next, Nullable::null());
}

/// KR-REQ-13.22: the last page of a list is measured without a cursor too: the files after the
/// first page fit exactly, and they are one page.
#[test]
fn the_last_page_of_a_list_is_filled_to_the_exact_budget() {
    let harness = Harness::create();
    let files = served_files(&harness, 3);
    let whole = page_of(&harness, session(), 2, 0).expect("reads");
    let last_two = &whole.images[1..];
    let budget = encoded(last_two, None);
    assert!(
        encoded(last_two, Some(cursor_of(&last_two[1]))) > budget,
        "two files with a cursor do not fit"
    );
    assert!(
        encoded(&whole.images[..1], Some(cursor_of(&whole.images[0]))) <= budget,
        "one file with a cursor fits"
    );

    let pages = pages_within(&harness, budget);
    assert!(
        pages.iter().all(|page| encoded_page(page) <= budget),
        "every page is within the budget"
    );
    assert_eq!(pages.len(), 2, "{pages:?}");
    assert_eq!(ids(&pages[0].images), files[..1]);
    assert_eq!(pages[0].next, Nullable::some(cursor_of(&whole.images[0])));
    assert_eq!(ids(&pages[1].images), files[1..]);
    assert_eq!(pages[1].next, Nullable::null());
}

/// KR-REQ-13.22: a page that has a successor is filled to the byte: a budget that holds two files
/// and the cursor after them gives two, and one byte less gives one.
#[test]
fn a_page_with_a_successor_is_filled_to_the_exact_budget() {
    let harness = Harness::create();
    let files = served_files(&harness, 3);
    let whole = page_of(&harness, session(), 2, 0).expect("reads");
    let budget = encoded(&whole.images[..2], Some(cursor_of(&whole.images[1])));

    let pages = pages_within(&harness, budget);
    assert!(
        pages.iter().all(|page| encoded_page(page) <= budget),
        "every page is within the budget"
    );
    assert_eq!(pages.len(), 2, "{pages:?}");
    assert_eq!(ids(&pages[0].images), files[..2]);
    assert_eq!(pages[0].next, Nullable::some(cursor_of(&whole.images[1])));
    assert_eq!(ids(&pages[1].images), files[2..]);
    assert_eq!(pages[1].next, Nullable::null());

    let short = budget - 1;
    let pages = pages_within(&harness, short);
    assert!(
        pages.iter().all(|page| encoded_page(page) <= short),
        "every page is within the budget"
    );
    assert_eq!(ids(&pages[0].images), files[..1]);
    assert_eq!(pages[0].next, Nullable::some(cursor_of(&whole.images[0])));
    let seen: Vec<_> = pages.iter().flat_map(|page| ids(&page.images)).collect();
    assert_eq!(seen, files, "every file once, in order");
}

/// KR-REQ-13.22: a list is split into the pages that measuring each page whole splits it into: at
/// every budget around the length of a page of any run of its files, the pages are the same files
/// with the same cursors, and each is within the budget.
#[test]
fn a_list_is_split_where_measuring_each_page_whole_splits_it() {
    let harness = Harness::create();
    // Files of different lengths: the names differ and the picture is one.
    for number in 0..6_u64 {
        harness.clock.set(moment(100 + number));
        prompted_copy(&harness, &"n".repeat(1 + number as usize * 13));
    }
    let list = page_of(&harness, session(), 2, 0).expect("reads").images;
    assert_eq!(list.len(), 6);
    // Only the names are meant to differ: a larger thumbnail would set the floor above most windows.
    let thumbnails: Vec<usize> = list
        .iter()
        .map(|image| {
            image
                .handle
                .preview
                .0
                .as_ref()
                .map_or(0, |p| p.thumbnail.len())
        })
        .collect();
    assert!(
        thumbnails.iter().all(|len| *len == thumbnails[0]) && thumbnails[0] > 0,
        "the files differ in their names only: thumbnails of {thumbnails:?} bytes"
    );
    let windows: Vec<_> = (0..list.len())
        .flat_map(|start| (start + 1..=list.len()).map(move |end| (start, end)))
        .collect();
    let mut split = 0;
    for budget in budgets_around(&list, &windows) {
        let pages = pages_within(&harness, budget);
        assert!(
            pages.iter().all(|page| encoded_page(page) <= budget),
            "every page is within the budget {budget}"
        );
        assert_eq!(pages, split_by_whole_encoding(&list, budget), "{budget}");
        split += usize::from(pages.len() > 1);
    }
    assert!(split > 20, "the budgets split the list: {split}");
}

/// KR-REQ-13.22: a page whose array head grows with its 24th file is filled to the byte too: the
/// pages are those that measuring each page whole gives, around 23, 24 and 25 files.
#[test]
fn a_page_of_twenty_four_files_is_filled_to_the_byte() {
    let harness = Harness::create();
    served_files(&harness, 25);
    let list = page_of(&harness, session(), 2, 0).expect("reads").images;
    assert_eq!(list.len(), 25);
    let mut split = 0;
    for budget in budgets_around(&list, &[(0, 23), (0, 24), (0, 25)]) {
        let pages = pages_within(&harness, budget);
        assert!(
            pages.iter().all(|page| encoded_page(page) <= budget),
            "every page is within the budget {budget}"
        );
        assert_eq!(pages, split_by_whole_encoding(&list, budget), "{budget}");
        split += usize::from(pages.len() > 1);
    }
    assert!(split >= 4, "the budgets split the list: {split}");
}

/// The prompt names the content revision returned by the confirmed edit.
fn record_confirmed(harness: &Harness, draft: &DraftRecord) -> kr_transfer::Result<usize> {
    harness.service.record_prompt(
        &harness.actor,
        draft.draft_id,
        draft.revision,
        session(),
        support::an_application(),
        support::a_binding(),
        2,
        &Admission::none(),
    )
}

fn edit_text(harness: &Harness, draft: &DraftRecord, text: &str) -> DraftRecord {
    harness
        .service
        .draft_update(
            &harness.actor,
            &kr_protocol::transfer::DraftUpdateParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                text: text.to_owned(),
            },
            None,
        )
        .expect("edits the text")
        .draft
}

fn transfer_ids(draft: &DraftRecord) -> Vec<TransferId> {
    draft
        .attachments
        .iter()
        .map(|file| file.handle.transfer_id)
        .collect()
}

fn unchanged_after_refusal(harness: &Harness, confirmed: &DraftRecord) {
    let before = everything_stored(harness);
    let refused =
        record_confirmed(harness, confirmed).expect_err("a stale prompt must not be recorded");
    assert!(matches!(refused, TransferError::DraftConflict { .. }));
    assert_eq!(everything_stored(harness), before);
}

#[test]
fn a_late_binding_before_the_prompt_preserves_both_files_without_submitting_them() {
    let harness = Harness::create();
    let (a, first) = bind(&harness, &draft(&harness), "first.png");
    let shown = edit_text(&harness, &a, "confirmed");
    let (later, second) = bind(&harness, &shown, "second.png");
    assert_eq!(later.revision.get(), shown.revision.get() + 1);
    unchanged_after_refusal(&harness, &shown);
    let current = harness
        .service
        .draft(&harness.actor, shown.draft_id)
        .expect("reads the draft");
    assert_eq!(transfer_ids(&current), [first, second]);
    assert!(
        current
            .attachments
            .iter()
            .all(|file| !file.handle.submitted)
    );
    assert!(list(&harness, 2, 0).is_empty());
    assert_eq!(
        record_confirmed(&harness, &current).expect("fresh prompt"),
        2
    );
    assert_eq!(list(&harness, 2, 0).len(), 2);
}

#[test]
fn a_text_change_refuses_the_old_prompt_even_if_the_text_changes_back() {
    let harness = Harness::create();
    let (a, _) = bind(&harness, &draft(&harness), "first.png");
    let shown = edit_text(&harness, &a, "confirmed");
    let later = edit_text(&harness, &shown, "later");
    unchanged_after_refusal(&harness, &shown);
    let restored = edit_text(&harness, &later, "confirmed");
    assert_eq!(restored.revision.get(), shown.revision.get() + 2);
    assert_eq!(restored.text, shown.text);
    assert_eq!(transfer_ids(&restored), transfer_ids(&shown));
    unchanged_after_refusal(&harness, &shown);
    assert_eq!(
        record_confirmed(&harness, &restored).expect("fresh prompt"),
        1
    );
}

#[test]
fn a_rebind_that_changes_only_the_order_refuses_the_earlier_prompt() {
    let harness = Harness::create();
    let (a, first) = bind(&harness, &draft(&harness), "first.png");
    let (shown, second) = bind(&harness, &a, "second.png");
    let moved = bind_file(&harness, &shown, first);
    assert_eq!(transfer_ids(&shown), [first, second]);
    assert_eq!(transfer_ids(&moved), [second, first]);
    assert_eq!(moved.revision.get(), shown.revision.get() + 1);
    unchanged_after_refusal(&harness, &shown);
    assert_eq!(record_confirmed(&harness, &moved).expect("fresh prompt"), 2);
}

#[test]
fn a_prompt_cannot_name_a_future_content_revision() {
    let harness = Harness::create();
    let mut future = draft(&harness);
    future.revision = kr_protocol::ids::DraftRevision::new(u64::MAX);
    unchanged_after_refusal(&harness, &future);
}

#[test]
fn a_prompt_for_a_missing_draft_keeps_the_unknown_draft_error() {
    let harness = Harness::create();
    let mut missing = draft(&harness);
    missing.draft_id = DraftId::new(kr_ipc::new_uuid());
    let before = everything_stored(&harness);
    assert!(matches!(
        record_confirmed(&harness, &missing),
        Err(TransferError::UnknownDraft { .. })
    ));
    assert_eq!(everything_stored(&harness), before);
}

#[test]
fn an_old_prompt_after_a_later_bind_cannot_mark_the_second_file() {
    let mut harness = Harness::create();
    let (a, first) = bind(&harness, &draft(&harness), "first.png");
    let shown = edit_text(&harness, &a, "confirmed");
    let id = shown.draft_id;
    harness.clock.set(moment(100));
    assert_eq!(record_confirmed(&harness, &shown).expect("first prompt"), 1);
    let first_list = list(&harness, 2, 0);
    assert_eq!(ids(&first_list), [first]);
    let original = harness
        .service
        .insertion_submission(&harness.actor, session(), id)
        .expect("first submission");
    assert_eq!(original.text, shown.text);
    assert_eq!(original.facts.revision, shown.revision);
    let markers = rows(&side_path(&harness), "prompt_markers");
    let sent = rows(&journal_path(&harness), "draft_prompts");
    assert_eq!((markers.len(), sent.len()), (1, 1));

    harness.clock.set(moment(200));
    let (later, second) = bind(&harness, &shown, "second.png");
    let changed = edit_text(&harness, &later, "later");
    assert_eq!(changed.revision.get(), shown.revision.get() + 2);
    // A later file follows the session's retention. Only a new prompt may add its marker.
    assert!(
        harness
            .service
            .attachment_handle(&harness.actor, second)
            .expect("second handle")
            .submitted
    );
    assert_eq!(list(&harness, 2, 0), first_list);
    restart(&mut harness);
    harness.service.note_restart(2, false).expect("restart");
    let latest = harness
        .service
        .insertion_submission(&harness.actor, session(), id)
        .expect("latest submission");
    assert_eq!(latest.facts.revision, changed.revision);
    assert_ne!(latest.facts.revision, original.facts.revision);
    assert_eq!(latest.text, "later");
    assert_eq!(
        latest
            .facts
            .bindings
            .iter()
            .map(|b| b.transfer_id)
            .collect::<Vec<_>>(),
        [first, second]
    );
    assert_eq!(rows(&side_path(&harness), "prompt_markers"), markers);
    assert_eq!(rows(&journal_path(&harness), "draft_prompts"), sent);
    unchanged_after_refusal(&harness, &shown);
    assert_eq!(list(&harness, 2, 0), first_list);

    harness.clock.set(moment(300));
    assert_eq!(
        record_confirmed(&harness, &changed).expect("confirmed again"),
        2
    );
    let both = list(&harness, 2, 0);
    assert_eq!(ids(&both), [second, first]);
    assert_eq!(both[0].sent_at_ms.get(), moment(300));
    assert_eq!(both[1].sent_at_ms.get(), moment(100));
    assert_eq!(rows(&side_path(&harness), "prompt_markers").len(), 2);
    assert_eq!(rows(&journal_path(&harness), "draft_prompts"), sent);
}

#[test]
fn a_draft_without_an_application_still_requires_its_exact_content_revision() {
    let harness = Harness::create();
    let created = harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::null(),
                session_id: Nullable::some(session()),
                application_instance_id: Nullable::null(),
                text: "confirmed".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect("paired draft")
        .draft;
    let newer = edit_text(&harness, &created, "changed");
    unchanged_after_refusal(&harness, &created);
    assert_eq!(
        record_confirmed(&harness, &newer).expect("confirmed again"),
        0
    );
}
