//! The prompt markers: which files a prompt carried to a session, under which privacy generation
//! and at what moment, and the restart fence a restart-bound start raises over them.
//!
//! Everything here runs against the real journal, the real store of markers in the case's own
//! folder and a settable clock. The markers and the fence are read through a second connection to
//! the store's own file, so a value that is kept in memory only is not seen as stored.

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kr_protocol::ids::{ActionId, ApplicationInstanceId, DeviceId, DraftId, SessionId, TransferId};
use kr_protocol::insertion::ReportedOutcome;
use kr_protocol::scalars::{Nullable, U64, Uuid};
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AttachmentContribution, DraftCreateParams, DraftRecord,
    InsertionMethod,
};
use kr_transfer::prompt_markers::{Carried, FILE_NAME};
use kr_transfer::service::Admission;
use kr_transfer::{ManualClock, StagingArea, TransferService};
use rusqlite::Connection;
use support::{Harness, START_MS, pattern};

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([9; 16]))
}

fn side_path(harness: &Harness) -> PathBuf {
    StagingArea::store_path(&harness.host.environment()).with_file_name(FILE_NAME)
}

/// A harness whose side store file was prepared by `prepare` before the service opened it.
fn harness_over(prepare: impl FnOnce(&Path)) -> Harness {
    let host = kr_ipc::testing::TempHost::create();
    let side = StagingArea::store_path(&host.environment()).with_file_name(FILE_NAME);
    let folder = side.parent().expect("a directory");
    std::fs::create_dir_all(folder).expect("makes it");
    #[cfg(unix)]
    std::fs::set_permissions(folder, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .expect("makes it the host's alone");
    prepare(&side);
    let clock = Arc::new(ManualClock::new(START_MS));
    let service = TransferService::with_clock(&host.environment(), Arc::clone(&clock) as Arc<_>)
        .expect("a transfer service");
    Harness {
        service,
        clock,
        actor: kr_protocol::ids::ActorId::new("local:transfer-test").expect("a principal"),
        host,
    }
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

#[derive(Debug, PartialEq, Eq)]
struct Marker {
    seq: i64,
    draft: Vec<u8>,
    session: Vec<u8>,
    transfer: Vec<u8>,
    carried_at_ms: i64,
    generation: i64,
}

fn markers(harness: &Harness) -> Vec<Marker> {
    let connection = Connection::open(side_path(harness)).expect("opens the store");
    let mut statement = connection
        .prepare(
            "SELECT seq, draft_id, session_id, transfer_id, carried_at_ms, privacy_generation
             FROM prompt_markers ORDER BY seq",
        )
        .expect("prepares");
    statement
        .query_map([], |row| {
            Ok(Marker {
                seq: row.get(0)?,
                draft: row.get(1)?,
                session: row.get(2)?,
                transfer: row.get(3)?,
                carried_at_ms: row.get(4)?,
                generation: row.get(5)?,
            })
        })
        .expect("reads")
        .collect::<Result<_, _>>()
        .expect("rows")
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

/// The highest sequence number the store has given, which an insert that the store ignored
/// uses up too: the number a restart-bound start raises the fence to.
fn given(harness: &Harness) -> i64 {
    Connection::open(side_path(harness))
        .expect("opens the store")
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'prompt_markers'",
            [],
            |row| row.get(0),
        )
        .expect("reads the sequence")
}

fn draft(harness: &Harness) -> DraftRecord {
    harness
        .service
        .draft_create(
            &harness.actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                device_id: Nullable::some(DeviceId::new(Uuid::from_bytes([8; 16]))),
                session_id: Nullable::some(session()),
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

/// Binds a new file named `name` to `draft` and returns the draft and the file's transfer.
fn bind(harness: &Harness, draft: &DraftRecord, name: &str) -> (DraftRecord, TransferId) {
    let handle = harness.publish(&pattern(64 + name.len()), "image/png", name);
    let bound = harness
        .service
        .draft_add_attachment(
            &harness.actor,
            &AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                transfer_id: handle.transfer_id,
                contribution: AttachmentContribution {
                    operation_id: "attach".to_owned(),
                    accepted_media_types: vec![handle.declared_media_type.clone()],
                    max_byte_len: U64::new(1024 * 1024),
                    max_count: U64::new(8),
                    insertion_method: InsertionMethod::TypedSubmission,
                    external_destination: Nullable::null(),
                    model_media_capability: false,
                },
            },
            None,
            None,
        )
        .expect("binds the file");
    (bound.draft, handle.transfer_id)
}

/// Records a prompt of `draft` under `generation`, at the clock's moment.
fn prompt(harness: &Harness, draft: DraftId, generation: u64) -> kr_transfer::Result<usize> {
    harness.service.record_prompt(
        &harness.actor,
        draft,
        harness.service.draft(&harness.actor, draft)?.revision,
        session(),
        support::an_application(),
        support::a_binding(),
        generation,
        &Admission::none(),
    )
}

fn bytes(transfer: TransferId) -> Vec<u8> {
    transfer.get().as_bytes().to_vec()
}

fn prompt_rows(harness: &Harness) -> i64 {
    let journal = StagingArea::store_path(&harness.host.environment());
    Connection::open(journal)
        .expect("opens the journal")
        .query_row("SELECT COUNT(*) FROM draft_prompts", [], |row| row.get(0))
        .expect("counts")
}

/// A prompt writes one marker for each file the draft holds that is not failed, in one
/// transaction after the journal's record: the session, the prompt's moment and the generation it
/// carries. A file an earlier prompt already submitted gets none again, and a record that names
/// a file bound later gives it its first marker; the first marker of a file is never replaced.
#[test]
fn a_prompt_writes_one_marker_for_each_file_it_carries_and_never_replaces_the_first() {
    let harness = Harness::create();
    let created = draft(&harness);
    let (current, first) = bind(&harness, &created, "one.png");
    let (current, second) = bind(&harness, &current, "two.png");
    harness.clock.set(START_MS + 100);
    assert_eq!(prompt(&harness, created.draft_id, 2).expect("records"), 2);
    let written = markers(&harness);
    assert_eq!(
        written.len(),
        2,
        "one marker for each file the prompt carries"
    );
    assert_eq!(
        written.iter().map(|marker| marker.seq).collect::<Vec<_>>(),
        [1, 2],
        "given in the order of the commits"
    );
    for marker in &written {
        assert_eq!(marker.draft, created.draft_id.get().as_bytes().to_vec());
        assert_eq!(marker.session, session().get().as_bytes().to_vec());
        assert_eq!(
            marker.carried_at_ms,
            i64::try_from(START_MS + 100).expect("fits")
        );
        assert_eq!(marker.generation, 2);
    }
    let mut carried: Vec<_> = written
        .iter()
        .map(|marker| marker.transfer.clone())
        .collect();
    carried.sort();
    let mut expected = vec![bytes(first), bytes(second)];
    expected.sort();
    assert_eq!(carried, expected, "one marker for each file");

    // A file bound after the prompt, and the prompt recorded again under another generation at
    // another moment: the file that was bound gets its first marker; the first two keep theirs.
    let (_, third) = bind(&harness, &current, "three.png");
    harness.clock.set(START_MS + 500);
    prompt(&harness, created.draft_id, 3).expect("records again");
    let later = markers(&harness);
    assert_eq!(later.len(), 3);
    assert_eq!(
        later[..2],
        written[..],
        "a marker is never replaced: its sequence, moment and generation stand"
    );
    assert_eq!(later[2].transfer, bytes(third));
    assert_eq!(later[2].generation, 3);
    assert_eq!(
        later[2].carried_at_ms,
        i64::try_from(START_MS + 500).expect("fits")
    );
}

/// A binding that failed when the prompt ran gets no marker; once it is bound again and the draft
/// is recorded again, the next record gives it its first marker.
#[test]
fn a_failed_binding_gets_no_marker() {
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
    // The failed file is the only one that is a failed binding, and the claim of the other would
    // block the prompt, so the other was never claimed.
    prompt(&harness, created.draft_id, 2).expect("records");
    let written = markers(&harness);
    assert_eq!(
        written
            .iter()
            .map(|marker| marker.transfer.clone())
            .collect::<Vec<_>>(),
        [bytes(kept)],
        "the file whose binding failed carries no marker, and the other does"
    );
}

/// A marker write that fails after the journal's commit does not fail the prompt: the journal's
/// record stands, no marker is written, and a store that is at another version, or cannot be
/// read, is closed rather than absent. The next record that names the file, once the store is
/// open, gives it its first marker, judged by that record's generation and moment.
#[test]
fn a_marker_that_cannot_be_written_does_not_fail_the_prompt() {
    // A store at a version this build does not read, and one that cannot be read at all.
    for damage in ["version", "unreadable"] {
        let mut harness = harness_over(|path| {
            if damage == "version" {
                let connection = Connection::open(path).expect("makes the file");
                connection
                    .execute_batch(
                        "CREATE TABLE prompt_markers_schema (version INTEGER NOT NULL);
                         INSERT INTO prompt_markers_schema VALUES (9);",
                    )
                    .expect("writes another version");
            } else {
                std::fs::write(path, b"this is not a database").expect("writes the file");
            }
        });
        let created = draft(&harness);
        let (_, file) = bind(&harness, &created, "photo.png");
        harness.clock.set(START_MS + 10);
        assert!(
            matches!(prompt(&harness, created.draft_id, 1), Ok(1)),
            "{damage}: a closed store does not fail the prompt"
        );
        assert_eq!(
            prompt_rows(&harness),
            1,
            "{damage}: the journal's record exists"
        );
        assert!(
            Connection::open(side_path(&harness)).is_ok_and(|connection| connection
                .query_row("SELECT COUNT(*) FROM prompt_markers", [], |row| row
                    .get::<_, i64>(0))
                .is_err()),
            "{damage}: the file was left as it was, closed, with no marker table made"
        );
        if damage == "version" {
            // The file is made again at version 1 at the next start, and the same draft is
            // recorded again: the later record gives the file its first marker.
            let side = side_path(&harness);
            for suffix in ["", "-wal", "-shm"] {
                let mut name = side.clone().into_os_string();
                name.push(suffix);
                let _ = std::fs::remove_file(name);
            }
            restart(&mut harness);
            assert!(
                markers(&harness).is_empty(),
                "no marker for the earlier record"
            );
            harness.clock.set(START_MS + 99);
            prompt(&harness, created.draft_id, 4).expect("records again");
            let written = markers(&harness);
            assert_eq!(
                written.len(),
                1,
                "the later record gives the file its first marker"
            );
            assert_eq!(written[0].transfer, bytes(file));
            assert_eq!(written[0].generation, 4);
            assert_eq!(
                written[0].carried_at_ms,
                i64::try_from(START_MS + 99).expect("fits")
            );
        }
    }
}

/// The markers of one prompt are written in one transaction: a row that the store refuses leaves
/// none of the prompt's markers, and the prompt is still recorded. The store refuses every insert
/// that comes after the first, so the first row is written and then abandoned in whichever order
/// the files are read.
#[test]
fn the_markers_of_a_prompt_are_written_together_or_not_at_all() {
    let harness = Harness::create();
    let created = draft(&harness);
    let (current, _) = bind(&harness, &created, "one.png");
    bind(&harness, &current, "two.png");
    Connection::open(side_path(&harness))
        .expect("opens the store")
        .execute_batch(
            "CREATE TRIGGER refuse_the_second BEFORE INSERT ON prompt_markers
             WHEN (SELECT COUNT(*) FROM prompt_markers) >= 1
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .expect("makes the trigger");
    assert_eq!(prompt(&harness, created.draft_id, 2).expect("records"), 2);
    assert_eq!(prompt_rows(&harness), 1);
    assert!(
        markers(&harness).is_empty(),
        "the first row was not kept when the second was refused"
    );
}

/// The store is made empty at version 1 with its fence at 0, opened again it changes nothing, and
/// a restart over it keeps the markers it holds.
#[test]
fn the_store_is_made_empty_at_version_one_and_opened_again_changes_nothing() {
    let mut harness = Harness::create();
    let connection = Connection::open(side_path(&harness)).expect("opens");
    let version: Result<i64, String> = connection
        .query_row("SELECT version FROM prompt_markers_schema", [], |row| {
            row.get(0)
        })
        .map_err(|error| error.to_string());
    assert_eq!(
        version,
        Ok(kr_transfer::prompt_markers::SCHEMA_VERSION),
        "the store beside the journal holds its schema version"
    );
    assert_eq!(fence(&harness), 0);
    assert!(markers(&harness).is_empty());
    let created = draft(&harness);
    bind(&harness, &created, "photo.png");
    prompt(&harness, created.draft_id, 1).expect("records");
    let before = markers(&harness);
    restart(&mut harness);
    restart(&mut harness);
    assert_eq!(markers(&harness), before, "opened twice, nothing changes");
    assert_eq!(fence(&harness), 0);
}

/// A restart-bound start puts every marker the store held at its open behind the fence, for that
/// start and every later one, whatever the later readings say; a start that is not restart-bound,
/// and a start at generation 0 that is not restart-bound, raise nothing; and a marker recorded
/// after a start stays above the fence until the next restart-bound start.
#[test]
fn a_restart_bound_start_raises_the_fence_and_it_never_goes_down() {
    // Order A: no valid pair, generation 2. The first start finds nothing, a marker is recorded in
    // that boot, the next restart-bound start raises the fence over it, and a later one (the clock
    // went back) leaves it there.
    let mut harness = Harness::create();
    harness.service.note_restart(2, true).expect("start 1");
    assert_eq!(fence(&harness), 0, "nothing to raise at the first start");
    let created = draft(&harness);
    let (current, _) = bind(&harness, &created, "photo.png");
    prompt(&harness, created.draft_id, 2).expect("records");
    assert_eq!(
        markers(&harness)[0].seq,
        1,
        "m is above the fence in its own boot"
    );
    // The same draft is recorded again: its file already has a marker, so the store ignores the
    // insert and still uses up a number. The highest marker held is 1 and the number given is 2.
    prompt(&harness, created.draft_id, 2).expect("records again");
    assert_eq!(markers(&harness).len(), 1, "the first marker stands");
    assert_eq!(given(&harness), 2, "an ignored insert uses up a number");
    assert_eq!(fence(&harness), 0);
    restart(&mut harness);
    harness.service.note_restart(2, true).expect("start 2");
    assert_eq!(
        fence(&harness),
        2,
        "the raise is stored at the start, with no read, to the number the store has given"
    );
    restart(&mut harness);
    harness.service.note_restart(2, true).expect("start 3");
    assert_eq!(
        fence(&harness),
        2,
        "nothing to raise again; the number did not go down"
    );
    // A marker of this boot has a sequence above the fence.
    bind(&harness, &current, "late.png");
    prompt(&harness, created.draft_id, 2).expect("records");
    let held = markers(&harness);
    assert!(
        held[1].seq > fence(&harness),
        "a marker of this boot stays above the fence"
    );

    // Order B: a record that vouches for its moment at the first start, then a start that cannot
    // (the clock went back), then one that can again: the raise at the second is permanent.
    let mut harness = Harness::create();
    harness.service.note_restart(2, false).expect("start 1");
    let created = draft(&harness);
    bind(&harness, &created, "photo.png");
    prompt(&harness, created.draft_id, 2).expect("records");
    restart(&mut harness);
    harness.service.note_restart(2, true).expect("start 2");
    assert_eq!(fence(&harness), 1);
    restart(&mut harness);
    harness
        .service
        .note_restart(2, false)
        .expect("start 3, vouched again");
    assert_eq!(
        fence(&harness),
        1,
        "the fence stays over m at a later vouched start"
    );

    // Vouched readings, and generation 0 with a marker of generation 0, are not fenced.
    for (marker_generation, generations) in [(2, [2, 2, 3]), (0, [0, 0, 0])] {
        let mut harness = Harness::create();
        let created = draft(&harness);
        bind(&harness, &created, "photo.png");
        prompt(&harness, created.draft_id, marker_generation).expect("records");
        for generation in generations {
            restart(&mut harness);
            harness
                .service
                .note_restart(generation, false)
                .expect("a vouched start");
            assert_eq!(
                fence(&harness),
                0,
                "a start that is not restart-bound raises nothing"
            );
        }
    }
}

/// A raise that cannot commit leaves the fence where it was, and the next start that is not
/// restart-bound raises nothing: a marker that the failed raise should have fenced stays above
/// the fence. This is a stated limit of the fence, asserted here so that it is not widened or
/// forgotten.
#[test]
fn a_failed_raise_leaves_the_marker_above_the_fence_at_a_later_vouched_start() {
    let mut harness = Harness::create();
    let created = draft(&harness);
    bind(&harness, &created, "photo.png");
    prompt(&harness, created.draft_id, 2).expect("records");
    restart(&mut harness);
    // The write lock is held by a second connection while the start raises.
    let lock = Connection::open(side_path(&harness)).expect("opens");
    lock.execute_batch("BEGIN IMMEDIATE")
        .expect("holds the write lock");
    harness
        .service
        .note_restart(2, true)
        .expect("the start goes on");
    lock.execute_batch("ROLLBACK").expect("releases");
    assert_eq!(fence(&harness), 0, "the raise did not commit");
    restart(&mut harness);
    harness
        .service
        .note_restart(2, false)
        .expect("a vouched start");
    assert_eq!(fence(&harness), 0, "nothing raises it");
    assert_eq!(
        markers(&harness)[0].seq,
        1,
        "m is above the fence: it can be listed at a start that vouches"
    );
}

/// A privacy record that was lost or put back shows as a restored generation below the highest
/// generation among the markers above the fence: the start raises the fence over them whatever the
/// reading's source, and a marker already behind the fence does not raise it again.
#[test]
fn a_restored_generation_below_a_marker_raises_the_fence_at_the_start() {
    let mut harness = Harness::create();
    let created = draft(&harness);
    bind(&harness, &created, "photo.png");
    prompt(&harness, created.draft_id, 3).expect("records under generation 3");
    let current = harness
        .service
        .draft(&harness.actor, created.draft_id)
        .expect("reads");
    // The generation is equal: no raise. Above it: no raise.
    for generation in [3, 4] {
        restart(&mut harness);
        harness
            .service
            .note_restart(generation, false)
            .expect("a start");
        assert_eq!(
            fence(&harness),
            0,
            "generation {generation} is not below the marker's"
        );
    }
    // The record was lost: it restores generation 1.
    restart(&mut harness);
    harness.service.note_restart(1, false).expect("a start");
    assert_eq!(fence(&harness), 1, "the marker of generation 3 is fenced");
    // A new marker under generation 1, and a start at generation 1: the marker behind the fence
    // no longer counts, so nothing is raised.
    bind(&harness, &current, "late.png");
    prompt(&harness, created.draft_id, 1).expect("records under generation 1");
    restart(&mut harness);
    harness.service.note_restart(1, false).expect("a start");
    assert_eq!(
        fence(&harness),
        1,
        "only markers above the fence are looked at"
    );
    assert!(
        markers(&harness)[1].seq > fence(&harness),
        "a marker recorded after the raise is above the fence"
    );
}

/// KR-REQ-13.22: a session that has no image is answered with an empty page and no cursor. The
/// answer is a success and not a refusal, so a caller can tell a session with nothing to show
/// from a list it could not read.
#[test]
fn a_session_with_no_image_is_answered_with_an_empty_page_and_no_cursor() {
    let harness = harness_over(|_| {});
    let answered = harness.service.session_images(
        harness.environment_id(),
        session(),
        Carried {
            generation: 0,
            floor_ms: 0,
        },
        None,
        kr_protocol::transfer::MAX_TRANSFER_RESULT_BYTES,
    );
    assert!(
        answered.is_ok(),
        "a session with no image is answered, not refused: {answered:?}"
    );
    let page = answered.expect("answered");
    assert!(page.images.is_empty(), "no image is listed");
    assert_eq!(
        page.next,
        Nullable::null(),
        "no cursor follows an empty page"
    );
}
