//! Snapshots of offered files: staged from an opened handle with no scope and no path, on two
//! clocks, released at their end, and never taken from under the task that writes them.
//!
//! Every case drives the real service, store and staging area on a disposable host tree, with a
//! clock the case sets. A file of two chunks is a megabyte and a few bytes (a chunk is a mebibyte),
//! the offer's cap is set small by the seam the service gives, and every loop has a count.

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kr_protocol::ids::{OfferId, QuestionId, SessionId, TransferId};
use kr_protocol::scalars::{Nullable, U64, Uuid};
use kr_protocol::transfer::{DownloadBeginParams, DownloadBeginResult, DownloadChunkParams};
use kr_transfer::download::{Confirmed, OfferPoint, OfferStaging, OfferedFile, Staged};
use kr_transfer::{
    AuthorisedDirectory, AuthorisedFile, ObjectPolicy, RelativeName, StagingArea, TransferError,
};
use support::{Harness, START_MS, pattern};

const MINUTE: u64 = 60_000;
const ONE_MIB: usize = 1024 * 1024;
const MARKER: &str = "marker-name-7f3a9c.dat";

fn offer_id() -> OfferId {
    OfferId::new(Uuid::from_bytes([0x41; 16]))
}

fn session_id() -> SessionId {
    SessionId::new(Uuid::from_bytes([0x42; 16]))
}

fn question_id() -> QuestionId {
    QuestionId::new(Uuid::from_bytes([0x43; 16]))
}

/// An offered file: its tree, its handle and what the offer recorded of it.
struct Offered {
    tree: tempfile::TempDir,
    source: AuthorisedFile,
    offered: OfferedFile,
}

impl Offered {
    fn path(&self) -> PathBuf {
        self.tree.path().join(MARKER)
    }
}

fn modified_ms(path: &Path) -> i64 {
    let elapsed = std::fs::metadata(path)
        .expect("reads the file")
        .modified()
        .expect("a modification time")
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch");
    i64::try_from(elapsed.as_millis()).expect("fits")
}

/// Writes a file of `bytes`, opens it as the caller of a begin would, and records its facts.
fn offer_of(harness: &Harness, bytes: &[u8]) -> Offered {
    let tree = tempfile::tempdir().expect("a temporary directory");
    let path = tree.path().join(MARKER);
    std::fs::write(&path, bytes).expect("writes the file");
    let directory = AuthorisedDirectory::open_root(harness.environment_id(), tree.path())
        .expect("opens the parent");
    let source = directory
        .open_read(
            &RelativeName::parse(MARKER).expect("a name"),
            ObjectPolicy::ReadableFile,
        )
        .expect("opens the file");
    let offered = OfferedFile {
        identity: source.identity(),
        byte_len: bytes.len() as u64,
        modified_ms: Some(modified_ms(&path)),
    };
    Offered {
        tree,
        source,
        offered,
    }
}

fn stage(
    harness: &Harness,
    offer: &mut Offered,
    cancel: &AtomicBool,
) -> Result<Staged, TransferError> {
    harness.service.stage_offer_snapshot(
        &OfferStaging {
            actor: &harness.actor,
            device_id: None,
            session_id: session_id(),
            offer_id: offer_id(),
            question_id: question_id(),
            offered: offer.offered,
            cancel,
        },
        &mut offer.source,
    )
}

/// Stages and confirms, for a case whose subject is what comes after.
fn begun(harness: &Harness, offer: &mut Offered) -> DownloadBeginResult {
    let cancel = AtomicBool::new(false);
    let Staged::Ready(staged) = stage(harness, offer, &cancel).expect("stages") else {
        panic!("the copy was ended");
    };
    match harness
        .service
        .confirm_offer_snapshot(*staged, &cancel)
        .expect("confirms")
    {
        Confirmed::Open(result) => result,
        Confirmed::Cancelled => panic!("the copy was ended"),
    }
}

fn chunk(harness: &Harness, transfer_id: TransferId, index: u64) -> Result<Vec<u8>, TransferError> {
    harness
        .service
        .download_chunk(
            &harness.actor,
            &DownloadChunkParams {
                transfer_id,
                index: U64::new(index),
            },
        )
        .map(|served| served.bytes.as_slice().to_vec())
}

/// What the journal says of one snapshot, read through a connection of its own.
struct Facts {
    state: String,
    reserved: i64,
    // Read only by the case that makes a removal fail, which stands on Unix alone.
    #[cfg_attr(not(unix), allow(dead_code))]
    cleanup_pending: i64,
    scope_is_null: bool,
    label: String,
    expires_at_ms: i64,
}

fn journal(harness: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        StagingArea::store_path(&harness.host.environment()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("opens the journal")
}

fn facts(harness: &Harness, transfer_id: TransferId) -> Facts {
    journal(harness)
        .query_row(
            "SELECT state, reserved_byte_len, cleanup_pending, scope_id IS NULL, source_label,
                    expires_at_ms
             FROM snapshots WHERE transfer_id = ?1",
            [transfer_id.get().as_bytes().to_vec()],
            |row| {
                Ok(Facts {
                    state: row.get(0)?,
                    reserved: row.get(1)?,
                    cleanup_pending: row.get(2)?,
                    scope_is_null: row.get(3)?,
                    label: row.get(4)?,
                    expires_at_ms: row.get(5)?,
                })
            },
        )
        .expect("the row is there")
}

fn payloads_on_disk(harness: &Harness) -> usize {
    std::fs::read_dir(harness.service.staging().snapshots().display_path())
        .expect("reads the snapshot area")
        .count()
}

/// Whether any file of the journal holds `needle`.
fn journal_holds(harness: &Harness, needle: &str) -> bool {
    let store = StagingArea::store_path(&harness.host.environment());
    ["", "-wal", "-shm"].iter().any(|suffix| {
        let mut name = store.clone().into_os_string();
        name.push(suffix);
        std::fs::read(name)
            .map(|bytes| {
                bytes
                    .windows(needle.len())
                    .any(|window| window == needle.as_bytes())
            })
            .unwrap_or(false)
    })
}

fn harness_with_a_small_cap() -> Harness {
    let harness = Harness::create();
    harness.service.set_offer_cap(8 * ONE_MIB as u64);
    harness
}

/// Replacing the directory entry after the host opens the file must not change the source.
#[tokio::test]
async fn staging_uses_the_host_open_handle_and_its_facts_after_a_name_is_replaced() {
    let harness = harness_with_a_small_cap();
    let tree = tempfile::tempdir().expect("a temporary directory");
    let base = std::fs::canonicalize(tree.path()).expect("an absolute directory");
    let path = base.join(MARKER);
    let bytes = pattern(ONE_MIB + 17);
    std::fs::write(&path, &bytes).expect("writes the source");
    let opened = kr_transfer::host_open::open_host_file(
        harness.environment_id(),
        path.to_str().expect("a text path"),
        std::time::Duration::from_millis(kr_protocol::offer::OFFER_OPEN_DEADLINE.get()),
    )
    .await
    .expect("the public host open succeeds");
    let (source, recorded) = opened.into_parts();
    assert_eq!(source.identity(), recorded.identity);
    assert_eq!(recorded.byte_len, bytes.len() as u64);
    assert_eq!(recorded.modified_ms, modified_ms(&path));
    let mut offer = Offered {
        tree,
        source,
        offered: OfferedFile {
            identity: recorded.identity,
            byte_len: recorded.byte_len,
            modified_ms: Some(recorded.modified_ms),
        },
    };
    std::fs::rename(&path, base.join("original.dat")).expect("moves the opened file");
    let replacement = vec![0x5a; bytes.len()];
    std::fs::write(&path, &replacement).expect("reuses the original name");
    let result = begun(&harness, &mut offer);
    drop(offer.source);
    assert_eq!(result.byte_len.get(), recorded.byte_len);
    assert_eq!(result.chunks.len(), 2);
    assert_eq!(
        chunk(&harness, result.transfer_id, 0).expect("first chunk"),
        bytes[..ONE_MIB]
    );
    assert_eq!(
        chunk(&harness, result.transfer_id, 1).expect("last chunk"),
        bytes[ONE_MIB..]
    );
    assert_eq!(
        std::fs::read(&path).expect("the replacement remains"),
        replacement
    );
    let released = harness
        .service
        .download_release(&harness.actor, result.transfer_id)
        .expect("releases the copy")
        .expect("an offer");
    assert_eq!(released.offer_id, offer_id());
    assert_eq!(payloads_on_disk(&harness), 0);
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
}

#[test]
fn an_offered_file_is_staged_confirmed_and_served_in_two_chunks_from_a_row_with_no_scope() {
    let harness = harness_with_a_small_cap();
    let bytes = pattern(ONE_MIB + 17);
    let mut offer = offer_of(&harness, &bytes);
    let cancel = AtomicBool::new(false);

    let Staged::Ready(staged) = stage(&harness, &mut offer, &cancel).expect("stages") else {
        panic!("the copy was ended");
    };
    let row = facts(&harness, staged.transfer_id());
    assert_eq!(
        row.state, "reserving",
        "the row serves nothing until it is confirmed"
    );
    assert!(row.scope_is_null, "an offer has no scope row");
    assert_eq!(
        row.label,
        offer_id().to_string(),
        "the label is the offer, never a name"
    );
    assert!(
        chunk(&harness, staged.transfer_id(), 0).is_err(),
        "a copy that is not confirmed is not readable"
    );

    let Confirmed::Open(result) = harness
        .service
        .confirm_offer_snapshot(*staged, &cancel)
        .expect("confirms")
    else {
        panic!("the copy was ended");
    };
    assert_eq!(
        result.immutability,
        kr_protocol::transfer::DownloadImmutability::StagedSnapshot
    );
    assert_eq!(result.chunks.len(), 2);
    assert!(!result.resumed);
    assert_eq!(
        chunk(&harness, result.transfer_id, 0).expect("chunk 0"),
        bytes[..ONE_MIB]
    );
    assert_eq!(
        chunk(&harness, result.transfer_id, 1).expect("chunk 1"),
        bytes[ONE_MIB..]
    );

    let resumed = harness
        .service
        .download_begin(&harness.actor, &resume_params(&harness, result.transfer_id))
        .expect("resumes");
    assert!(resumed.resumed);

    let released = harness
        .service
        .download_release(&harness.actor, result.transfer_id)
        .expect("releases")
        .expect("the row names its offer");
    assert_eq!(released.offer_id, offer_id());
    assert_eq!(released.session_id, session_id());
    assert_eq!(released.question_id, question_id());
    let repeated = harness
        .service
        .download_release(&harness.actor, result.transfer_id)
        .expect("a repeat answers")
        .expect("a closed row still names its offer");
    assert_eq!(repeated, released);
    assert!(chunk(&harness, result.transfer_id, 0).is_err());
    assert_eq!(payloads_on_disk(&harness), 0);
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
}

#[test]
fn a_closed_row_keeps_no_digest_of_the_content() {
    let harness = harness_with_a_small_cap();
    let bytes = pattern(ONE_MIB + 17);
    let mut offer = offer_of(&harness, &bytes);
    let begun = begun(&harness, &mut offer);
    let digest = begun.content_digest.as_bytes().to_vec();
    let released = harness
        .service
        .download_release(&harness.actor, begun.transfer_id);
    assert!(released.is_ok());
    let connection = journal(&harness);
    let kept: Vec<u8> = connection
        .query_row(
            "SELECT content_digest FROM snapshots WHERE transfer_id = ?1",
            [begun.transfer_id.get().as_bytes().to_vec()],
            |row| row.get(0),
        )
        .expect("the row stays");
    assert_eq!(kept, vec![0_u8; 32], "the whole-file digest is gone");
    assert_ne!(kept, digest);
    let chunks: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM snapshot_chunks WHERE transfer_id = ?1",
            [begun.transfer_id.get().as_bytes().to_vec()],
            |row| row.get(0),
        )
        .expect("counts");
    assert_eq!(chunks, 0, "the chunk digests are gone");
}

/// A row, the journal and the refusal of a changed file hold no name and no path. The refusal's
/// text is a fixed sentence at its source, so this case shows what stands in the places it reads
/// and does not reach `without_detail`, the replacement of a detail that could hold a name: the
/// case of the held journal reaches it for the store's text, and no case reaches it for a failure
/// of the staging area.
#[test]
fn no_name_and_no_path_stands_in_a_row_a_journal_or_an_error() {
    let harness = harness_with_a_small_cap();
    let bytes = pattern(ONE_MIB + 17);
    let mut offer = offer_of(&harness, &bytes);
    let tree_text = offer.tree.path().to_string_lossy().into_owned();
    let begun = begun(&harness, &mut offer);
    harness
        .service
        .download_release(&harness.actor, begun.transfer_id)
        .expect("releases");

    // A second offer of a file that changed after it was offered: the refusal names no file.
    let mut changed = offer_of(&harness, &bytes);
    std::fs::write(changed.path(), pattern(ONE_MIB + 18)).expect("rewrites the file");
    let cancel = AtomicBool::new(false);
    let refused = stage(&harness, &mut changed, &cancel).expect_err("the file changed");
    let text = refused.to_string();
    assert!(
        !text.contains(MARKER) && !text.contains(&tree_text),
        "{text}"
    );
    assert!(
        !journal_holds(&harness, MARKER),
        "no file name stands in the journal or its log"
    );
    assert!(
        !journal_holds(&harness, &tree_text),
        "no path stands in the journal or its log"
    );
}

#[test]
fn the_offers_cap_is_tested_before_the_reservation_and_the_copy() {
    let harness = Harness::create();
    harness.service.set_offer_cap(100);
    let held = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&held);
    harness.service.set_offer_hold(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    let mut offer = offer_of(&harness, &pattern(101));
    let cancel = AtomicBool::new(false);
    let refused = stage(&harness, &mut offer, &cancel).expect_err("over the cap");
    assert!(
        matches!(refused, TransferError::QuotaExceeded { .. }),
        "{refused:?}"
    );
    assert_eq!(
        held.load(Ordering::SeqCst),
        0,
        "nothing was reserved or copied"
    );
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
    harness.service.clear_offer_hold();
}

#[test]
fn a_journal_held_before_its_migration_ends_takes_no_offer_and_leaves_no_payload() {
    let harness = harness_with_a_small_cap();
    let path = StagingArea::store_path(&harness.host.environment());
    let set_version = |version: i64| {
        rusqlite::Connection::open(&path)
            .expect("opens the journal")
            .execute("UPDATE schema_version SET version = ?1", [version])
            .expect("sets the version");
    };
    let snapshots = || -> i64 {
        journal(&harness)
            .query_row("SELECT COUNT(*) FROM snapshots", [], |row| row.get(0))
            .expect("counts the rows")
    };
    // The journal is held where an earlier build's sessions are still owed their settling.
    set_version(2);
    let mut offer = offer_of(&harness, &pattern(1000));
    let cancel = AtomicBool::new(false);
    let refused = stage(&harness, &mut offer, &cancel).expect_err("the journal is held");
    assert!(
        matches!(refused, TransferError::StoreUnavailable { .. }),
        "{refused:?}"
    );
    // The store's own text is replaced on its way out of the staging (`without_detail`).
    let text = refused.to_string();
    assert!(
        text.contains("could not be recorded") && !text.contains("schema version"),
        "{text}"
    );
    assert_eq!(snapshots(), 0, "no row was made");
    assert_eq!(payloads_on_disk(&harness), 0, "no copy was made");
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);

    // After the migration's end the same offer is taken.
    set_version(kr_transfer::store::SCHEMA_VERSION);
    let staged = stage(&harness, &mut offer, &cancel).expect("stages after the settling");
    assert!(matches!(staged, Staged::Ready(_)));
    assert_eq!(snapshots(), 1);
    assert_eq!(payloads_on_disk(&harness), 1);
}

#[test]
fn a_file_that_is_not_the_one_offered_makes_no_row_for_identity_size_or_time() {
    let harness = harness_with_a_small_cap();
    let held = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&held);
    harness.service.set_offer_hold(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    let cancel = AtomicBool::new(false);

    let mut swapped = offer_of(&harness, &pattern(1000));
    let other = offer_of(&harness, &pattern(1000));
    swapped.offered.identity = other.source.identity();
    assert!(matches!(
        stage(&harness, &mut swapped, &cancel),
        Err(TransferError::SourceChanged { .. })
    ));

    let mut grown = offer_of(&harness, &pattern(1000));
    grown.offered.byte_len = 999;
    assert!(matches!(
        stage(&harness, &mut grown, &cancel),
        Err(TransferError::SourceChanged { .. })
    ));

    let mut touched = offer_of(&harness, &pattern(1000));
    touched.offered.modified_ms = touched.offered.modified_ms.map(|ms| ms - 5_000);
    assert!(matches!(
        stage(&harness, &mut touched, &cancel),
        Err(TransferError::SourceChanged { .. })
    ));

    assert_eq!(
        held.load(Ordering::SeqCst),
        0,
        "no row was made and nothing was copied"
    );
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
    assert_eq!(payloads_on_disk(&harness), 0);
    harness.service.clear_offer_hold();
}

fn append_byte(path: &Path) {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("opens the source")
        .write_all(b"x")
        .expect("changes it in place");
}

#[test]
fn growth_between_copy_blocks_stops_the_offer_and_releases_the_charge() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(ONE_MIB));
    harness.service.set_offer_cap(offer.offered.byte_len);
    let path = offer.path();
    let blocks = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&blocks);
    harness.service.set_offer_hold(move |point| {
        if point == OfferPoint::CopyBlock && observed.fetch_add(1, Ordering::SeqCst) == 1 {
            append_byte(&path);
        }
    });
    let result = stage(&harness, &mut offer, &AtomicBool::new(false));
    harness.service.clear_offer_hold();
    assert!(blocks.load(Ordering::SeqCst) >= 2);
    assert!(
        matches!(result, Err(TransferError::SourceChanged { .. })),
        "{result:?}"
    );
    assert_eq!(payloads_on_disk(&harness), 0);
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
    assert_eq!(
        harness.service.offer_work_outstanding().expect("counts"),
        kr_transfer::store::OfferWork::default()
    );
}

#[cfg(unix)]
fn block_removal(area: &Path) -> (PathBuf, PathBuf) {
    let mut entries = std::fs::read_dir(area).expect("reads the snapshot area");
    let payload = entries.next().expect("one payload").expect("entry").path();
    assert!(entries.next().is_none());
    // File removal fails while a directory occupies the payload name.
    let held = area.join("held-aside");
    std::fs::rename(&payload, &held).expect("sets the file aside");
    std::fs::create_dir(&payload).expect("blocks removal");
    (payload, held)
}

#[cfg(unix)]
#[test]
fn growth_after_reservation_cannot_leave_an_oversized_payload_when_cleanup_fails() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(ONE_MIB));
    let admitted = offer.offered.byte_len;
    harness.service.set_offer_cap(admitted);
    let source = offer.path();
    let area = harness
        .service
        .staging()
        .snapshots()
        .display_path()
        .to_path_buf();
    let blocked = Arc::new(std::sync::OnceLock::new());
    let saved = Arc::clone(&blocked);
    harness.service.set_offer_hold(move |point| match point {
        OfferPoint::Reserved => append_byte(&source),
        OfferPoint::CopyFailed => {
            saved.set(block_removal(&area)).expect("one failed copy");
        }
        _ => {}
    });
    let result = stage(&harness, &mut offer, &AtomicBool::new(false));
    harness.service.clear_offer_hold();
    assert!(
        matches!(result, Err(TransferError::SourceChanged { .. })),
        "{result:?}"
    );
    assert_eq!(
        std::fs::metadata(offer.path()).expect("source").len(),
        admitted + 1
    );
    let (payload, held) = blocked.get().expect("cleanup was blocked");
    let raw: [u8; 16] = journal(&harness)
        .query_row("SELECT transfer_id FROM snapshots", [], |row| row.get(0))
        .expect("the failed reservation");
    let id = TransferId::new(Uuid::from_bytes(raw));
    let failed = facts(&harness, id);
    assert_eq!(failed.state, "failed");
    assert_eq!(failed.cleanup_pending, 1);
    assert_eq!(u64::try_from(failed.reserved).expect("charge"), admitted);
    assert_eq!(harness.service.staged_byte_len().expect("sums"), admitted);
    assert!(chunk(&harness, id, 0).is_err());
    let retained = std::fs::metadata(held).expect("retained payload").len();
    assert!(
        retained <= admitted,
        "retained {retained} bytes under a charge of {admitted}"
    );

    std::fs::remove_dir(payload).expect("unblocks removal");
    std::fs::rename(held, payload).expect("restores the payload");
    harness
        .service
        .release_ended_offer_snapshots()
        .expect("retries cleanup");
    assert_eq!(payloads_on_disk(&harness), 0);
    let cleared = facts(&harness, id);
    assert_eq!(cleared.state, "failed");
    assert_eq!(cleared.cleanup_pending, 0);
    assert_eq!(cleared.reserved, 0);
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
}

/// A timestamp change alone must fail even if both digests agree.
#[test]
fn a_change_between_the_copy_and_the_compare_is_found() {
    for grown in [true, false] {
        let harness = harness_with_a_small_cap();
        let mut offer = offer_of(&harness, &pattern(ONE_MIB + 17));
        let path = offer.path();
        harness.service.set_offer_hold(move |point| {
            if point != OfferPoint::AfterTheCopy {
                return;
            }
            if grown {
                append_byte(&path);
            } else {
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .expect("opens the source")
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))
                    .expect("moves the modification time");
            }
        });
        let cancel = AtomicBool::new(false);
        let refused = stage(&harness, &mut offer, &cancel).expect_err("the file changed");
        assert!(
            matches!(refused, TransferError::SourceChanged { .. }),
            "{refused:?}"
        );
        assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
        assert_eq!(payloads_on_disk(&harness), 0);
        harness.service.clear_offer_hold();
    }
}

#[test]
fn a_same_size_rewrite_after_the_metadata_check_fails_the_source_digest() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, b"abc");
    let path = offer.path();
    let changed = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&changed);
    harness.service.set_offer_hold(move |point| {
        if point == OfferPoint::SourceDigest && !seen.swap(true, Ordering::SeqCst) {
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .expect("opens the source")
                .write_all(b"xyz")
                .expect("rewrites the same three bytes");
        }
    });
    let result = stage(&harness, &mut offer, &AtomicBool::new(false));
    harness.service.clear_offer_hold();
    assert!(changed.load(Ordering::SeqCst));
    assert!(
        matches!(result, Err(TransferError::SourceChanged { .. })),
        "{result:?}"
    );
    assert_eq!(payloads_on_disk(&harness), 0);
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
}

/// An end that comes while the writer writes marks the row and nothing more: the payload and the
/// charge stay with the task until its writer has stopped.
#[test]
fn a_cancel_during_the_copy_leaves_the_payload_and_the_charge_to_the_task_until_it_stops() {
    let harness = Arc::new(harness_with_a_small_cap());
    let bytes = pattern(3 * ONE_MIB);
    let total = bytes.len() as u64;
    let mut offer = offer_of(&harness, &bytes);
    let blocks = Arc::new(AtomicUsize::new(0));
    let inside = Arc::new(AtomicBool::new(false));
    {
        let harness = Arc::clone(&harness);
        let blocks = Arc::clone(&blocks);
        let inside = Arc::clone(&inside);
        let hook_harness = Arc::clone(&harness);
        hook_harness.service.set_offer_hold(move |point| {
            if point == OfferPoint::CopyBlock && blocks.fetch_add(1, Ordering::SeqCst) == 2 {
                let cancelled = harness
                    .service
                    .cancel_offer(offer_id())
                    .expect("ends the offer");
                assert_eq!(cancelled.staging.len(), 1, "the row is marked, not closed");
                assert!(cancelled.released.is_empty());
                assert_eq!(
                    harness.service.staged_byte_len().expect("sums"),
                    total,
                    "the charge stays while the writer writes"
                );
                assert_eq!(payloads_on_disk(&harness), 1, "so does the payload");
                assert_eq!(
                    harness
                        .service
                        .offer_work_outstanding()
                        .expect("counts")
                        .staging,
                    1
                );
                inside.store(true, Ordering::SeqCst);
            }
        });
    }
    let cancel = AtomicBool::new(false);
    let outcome = stage(&harness, &mut offer, &cancel).expect("the task stops without an error");
    harness.service.clear_offer_hold();
    assert!(matches!(outcome, Staged::Cancelled));
    assert!(
        inside.load(Ordering::SeqCst),
        "the hook ran inside the copy"
    );
    assert!(
        blocks.load(Ordering::SeqCst) < 12,
        "the copy stopped at the next block"
    );
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
    assert_eq!(payloads_on_disk(&harness), 0);
    assert_eq!(
        harness.service.offer_work_outstanding().expect("counts"),
        kr_transfer::store::OfferWork::default()
    );
}

/// An end at each later point of the staging stops the task there, and the task cleans up. The end
/// comes once as the mark of the row (an end from outside) and once as the flag its caller supplied
/// and nothing else, and no block and no later stage of the staging follows it: the last point the
/// task reached is the one the end came at, so a later test cannot hide an end that was ignored.
#[test]
fn a_cancel_at_the_reservation_after_the_copy_in_each_digest_pass_and_in_the_chunk_digests_stops_the_task()
 {
    for by_flag in [false, true] {
        for stop_at in [
            OfferPoint::Reserved,
            OfferPoint::AfterTheCopy,
            OfferPoint::Digest,
            OfferPoint::SourceDigest,
            OfferPoint::ChunkDigests,
        ] {
            let harness = Arc::new(harness_with_a_small_cap());
            let mut offer = offer_of(&harness, &pattern(ONE_MIB + 17));
            let done = Arc::new(AtomicBool::new(false));
            let cancel = Arc::new(AtomicBool::new(false));
            let reached = Arc::new(std::sync::Mutex::new(Vec::new()));
            let hook_harness = Arc::clone(&harness);
            let hook_cancel = Arc::clone(&cancel);
            let seen = Arc::clone(&done);
            let hook_reached = Arc::clone(&reached);
            harness.service.set_offer_hold(move |point| {
                hook_reached.lock().expect("not poisoned").push(point);
                if point == stop_at && !seen.swap(true, Ordering::SeqCst) {
                    if by_flag {
                        hook_cancel.store(true, Ordering::SeqCst);
                    } else {
                        hook_harness
                            .service
                            .cancel_offer(offer_id())
                            .expect("ends the offer");
                    }
                }
            });
            let outcome = stage(&harness, &mut offer, &cancel).expect("stops without an error");
            harness.service.clear_offer_hold();
            let which = format!("{stop_at:?}, by the flag: {by_flag}");
            assert!(matches!(outcome, Staged::Cancelled), "{which}");
            assert!(done.load(Ordering::SeqCst), "{which} was reached");
            let reached = reached.lock().expect("not poisoned").clone();
            assert_eq!(
                reached.last().copied(),
                Some(stop_at),
                "nothing follows the end: {which}; the task reached {reached:?}"
            );
            assert_eq!(
                reached.iter().filter(|point| **point == stop_at).count(),
                1,
                "no second block or stage of the same pass: {which}"
            );
            assert_eq!(
                harness.service.staged_byte_len().expect("sums"),
                0,
                "{which}"
            );
            assert_eq!(payloads_on_disk(&harness), 0, "{which}");
        }
    }
}

#[test]
fn a_cancel_after_the_copy_is_whole_and_before_it_is_confirmed_keeps_the_charge_until_the_confirm()
{
    let harness = harness_with_a_small_cap();
    let bytes = pattern(ONE_MIB + 17);
    let total = bytes.len() as u64;
    let mut offer = offer_of(&harness, &bytes);
    let cancel = AtomicBool::new(false);
    let Staged::Ready(staged) = stage(&harness, &mut offer, &cancel).expect("stages") else {
        panic!("the copy was ended");
    };
    let cancelled = harness
        .service
        .cancel_offer(offer_id())
        .expect("ends the offer");
    let transfer_id = staged.transfer_id();
    assert_eq!(cancelled.staging, vec![transfer_id]);
    assert_eq!(harness.service.staged_byte_len().expect("sums"), total);
    assert_eq!(
        harness
            .service
            .offer_work_outstanding()
            .expect("counts")
            .staging,
        1
    );

    let confirmed = harness
        .service
        .confirm_offer_snapshot(*staged, &cancel)
        .expect("answers");
    assert!(matches!(confirmed, Confirmed::Cancelled));
    assert!(chunk(&harness, transfer_id, 0).is_err());
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
    assert_eq!(payloads_on_disk(&harness), 0);
    assert_eq!(facts(&harness, transfer_id).state, "released");
}

/// A staged copy that is dropped, with no confirm and no refusal, is left as the staging left it.
#[test]
fn a_staged_copy_that_is_dropped_stays_reserving_and_charged() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let cancel = AtomicBool::new(false);
    let Staged::Ready(staged) = stage(&harness, &mut offer, &cancel).expect("stages") else {
        panic!("the copy was ended");
    };
    let transfer_id = staged.transfer_id();
    drop(staged);
    let row = facts(&harness, transfer_id);
    assert_eq!(row.state, "reserving");
    assert_eq!(row.reserved, 1000, "the charge stays");
    assert_eq!(payloads_on_disk(&harness), 1);
    assert!(chunk(&harness, transfer_id, 0).is_err());
}

#[test]
fn an_end_from_outside_releases_the_open_snapshots_of_its_offer_and_of_its_session() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    assert!(chunk(&harness, begun.transfer_id, 0).is_ok());
    let cancelled = harness
        .service
        .cancel_session_offers(session_id())
        .expect("ends");
    assert_eq!(cancelled.released.len(), 1);
    assert!(chunk(&harness, begun.transfer_id, 0).is_err());
    assert_eq!(facts(&harness, begun.transfer_id).state, "released");
    assert_eq!(payloads_on_disk(&harness), 0);
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
}

#[test]
fn the_life_is_fifteen_minutes_after_each_chunk_and_never_past_two_hours() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    // Chunks every fourteen minutes keep it alive: ninety-eight minutes in seven steps.
    for _ in 0..7 {
        harness.clock.advance(14 * MINUTE);
        assert!(chunk(&harness, begun.transfer_id, 0).is_ok());
    }
    harness.clock.advance(12 * MINUTE);
    assert!(chunk(&harness, begun.transfer_id, 0).is_ok(), "minute 110");
    // Fifteen minutes after that chunk would be minute 125: the ceiling is minute 120.
    assert_eq!(
        u64::try_from(facts(&harness, begun.transfer_id).expires_at_ms).expect("positive"),
        START_MS + 120 * MINUTE,
        "the renewed end stops at the ceiling"
    );
    harness.clock.advance(11 * MINUTE);
    let refused =
        chunk(&harness, begun.transfer_id, 0).expect_err("minute 121 is past the ceiling");
    assert!(
        matches!(refused, TransferError::SourceChanged { .. }),
        "{refused:?}"
    );
    assert_eq!(facts(&harness, begun.transfer_id).state, "expired");
    assert_eq!(payloads_on_disk(&harness), 0);
}

#[test]
fn a_snapshot_with_no_chunk_ends_at_fifteen_minutes() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let id = begun(&harness, &mut offer).transfer_id;
    harness.clock.advance(15 * MINUTE - 1);
    assert_eq!(
        harness
            .service
            .release_ended_offer_snapshots()
            .expect("sweeps"),
        0
    );
    assert_eq!(facts(&harness, id).state, "open");
    assert_eq!(payloads_on_disk(&harness), 1);
    harness.clock.advance(1);
    assert_eq!(
        harness
            .service
            .release_ended_offer_snapshots()
            .expect("sweeps"),
        1
    );
    assert_expired(&harness, id);
}

fn assert_expired(harness: &Harness, id: TransferId) {
    let row = facts(harness, id);
    assert_eq!(row.state, "expired");
    assert_eq!(row.reserved, 0);
    assert_eq!(payloads_on_disk(harness), 0);
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
}

#[test]
fn a_chunk_renews_the_idle_life_from_the_end_of_its_read() {
    let harness = harness_with_a_small_cap();
    let bytes = pattern(1000);
    let mut offer = offer_of(&harness, &bytes);
    let id = begun(&harness, &mut offer).transfer_id;
    let clock = Arc::clone(&harness.clock);
    harness.service.set_offer_hold(move |point| {
        assert_eq!(point, OfferPoint::ChunkRead);
        clock.set(START_MS + 2 * MINUTE);
        clock.advance_boot_only(3 * MINUTE);
    });
    assert_eq!(chunk(&harness, id, 0).expect("served"), bytes);
    let wall = u64::try_from(facts(&harness, id).expires_at_ms).expect("positive");
    assert_eq!(wall, START_MS + 17 * MINUTE);
    assert_eq!(
        u64::try_from(boot_expiry(&harness, id)).expect("positive"),
        18 * MINUTE
    );
}

#[test]
fn a_chunk_read_that_reaches_the_boot_idle_deadline_serves_no_bytes() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, b"x");
    let id = begun(&harness, &mut offer).transfer_id;
    harness.clock.advance(15 * MINUTE - 1);
    let clock = Arc::clone(&harness.clock);
    harness.service.set_offer_hold(move |point| {
        assert_eq!(point, OfferPoint::ChunkRead);
        clock.advance_boot_only(1);
    });
    let refused = chunk(&harness, id, 0).expect_err("the idle deadline passed during the read");
    assert!(
        matches!(refused, TransferError::SourceChanged { .. }),
        "{refused:?}"
    );
    assert_expired(&harness, id);
}

#[test]
fn a_chunk_read_that_reaches_the_wall_clock_ceiling_serves_no_bytes() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, b"x");
    let id = begun(&harness, &mut offer).transfer_id;
    for _ in 0..9 {
        harness.clock.advance(12 * MINUTE);
        chunk(&harness, id, 0).expect("served before the ceiling");
    }
    harness.clock.advance(12 * MINUTE - 1);
    let clock = Arc::clone(&harness.clock);
    harness.service.set_offer_hold(move |point| {
        assert_eq!(point, OfferPoint::ChunkRead);
        clock.set(START_MS + 120 * MINUTE);
    });
    let refused = chunk(&harness, id, 0).expect_err("the ceiling was reached during the read");
    assert!(
        matches!(refused, TransferError::SourceChanged { .. }),
        "{refused:?}"
    );
    assert_expired(&harness, id);
}

#[test]
fn each_served_chunk_restarts_the_fifteen_minute_idle_life() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    harness.clock.advance(14 * MINUTE);
    assert!(chunk(&harness, begun.transfer_id, 0).is_ok(), "minute 14");
    harness.clock.advance(14 * MINUTE);
    assert!(
        chunk(&harness, begun.transfer_id, 0).is_ok(),
        "fourteen minutes after the chunk"
    );
    harness.clock.advance(16 * MINUTE);
    assert!(
        chunk(&harness, begun.transfer_id, 0).is_err(),
        "sixteen minutes after the chunk"
    );
}

/// The end of a snapshot's idle life on the boot's counter, as the journal holds it.
fn boot_expiry(harness: &Harness, transfer_id: TransferId) -> i64 {
    journal(harness)
        .query_row(
            "SELECT expires_boot_ms FROM snapshots WHERE transfer_id = ?1",
            [transfer_id.get().as_bytes().to_vec()],
            |row| row.get(0),
        )
        .expect("the row is there")
}

/// A request that delivers no byte gives the copy no more life: a chunk the layout does not have
/// and a chunk whose payload cannot be read leave both ends where they were, and a chunk that is
/// delivered moves both.
#[test]
fn a_wrong_or_failing_chunk_request_does_not_move_the_expiry_and_a_delivered_chunk_does() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    let wall_end = facts(&harness, begun.transfer_id).expires_at_ms;
    let boot_end = boot_expiry(&harness, begun.transfer_id);
    harness.clock.advance(10 * MINUTE);

    let wrong = chunk(&harness, begun.transfer_id, 5).expect_err("the layout has no chunk 5");
    assert!(
        matches!(wrong, TransferError::InvalidArgument(_)),
        "{wrong:?}"
    );
    assert_eq!(facts(&harness, begun.transfer_id).expires_at_ms, wall_end);
    assert_eq!(boot_expiry(&harness, begun.transfer_id), boot_end);

    // The payload is set aside, so the read of the chunk fails.
    let area = harness
        .service
        .staging()
        .snapshots()
        .display_path()
        .to_path_buf();
    let names: Vec<PathBuf> = std::fs::read_dir(&area)
        .expect("reads the snapshot area")
        .map(|entry| entry.expect("an entry").path())
        .collect();
    assert_eq!(names.len(), 1);
    let payload = names[0].clone();
    let held_aside = area.join("held-aside");
    std::fs::rename(&payload, &held_aside).expect("sets the file aside");
    assert!(chunk(&harness, begun.transfer_id, 0).is_err());
    assert_eq!(facts(&harness, begun.transfer_id).expires_at_ms, wall_end);
    assert_eq!(boot_expiry(&harness, begun.transfer_id), boot_end);
    assert_eq!(facts(&harness, begun.transfer_id).state, "open");

    std::fs::rename(&held_aside, &payload).expect("puts the file back");
    assert!(chunk(&harness, begun.transfer_id, 0).is_ok());
    assert_eq!(
        u64::try_from(facts(&harness, begun.transfer_id).expires_at_ms).expect("positive"),
        START_MS + 25 * MINUTE,
        "a delivered chunk gave fifteen minutes more on the wall clock"
    );
    assert_eq!(
        u64::try_from(boot_expiry(&harness, begun.transfer_id)).expect("positive"),
        25 * MINUTE,
        "and on the boot's counter"
    );
}

#[test]
fn a_step_back_of_the_wall_clock_lengthens_nothing() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    harness.clock.set(START_MS - 10 * MINUTE);
    harness.clock.advance_boot_only(16 * MINUTE);
    assert!(
        chunk(&harness, begun.transfer_id, 0).is_err(),
        "the boot's counter says sixteen minutes have passed"
    );
}

/// A boot identity above the largest signed number, which about half of all boots have.
const HIGH_BOOT: u64 = 0xF1E2_D3C4_B5A6_9788;

/// A harness that reads as the high boot, from before its first begin.
fn harness_in_the_high_boot() -> Harness {
    let harness = harness_with_a_small_cap();
    harness.clock.set_boot(HIGH_BOOT, 0);
    harness
}

#[test]
fn a_step_back_of_the_wall_clock_lengthens_nothing_in_a_boot_whose_identity_has_its_top_bit_set() {
    let harness = harness_in_the_high_boot();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    harness.clock.set(START_MS - 10 * MINUTE);
    harness.clock.advance_boot_only(14 * MINUTE);
    assert!(
        chunk(&harness, begun.transfer_id, 0).is_ok(),
        "fourteen minutes on the counter have not ended it"
    );
    harness.clock.advance_boot_only(16 * MINUTE);
    assert!(
        chunk(&harness, begun.transfer_id, 0).is_err(),
        "the boot's counter says thirty minutes have passed since the begin"
    );
}

#[test]
fn a_chunk_renews_the_life_in_a_boot_whose_identity_has_its_top_bit_set() {
    let harness = harness_in_the_high_boot();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    assert_eq!(
        u64::try_from(facts(&harness, begun.transfer_id).expires_at_ms).expect("positive"),
        START_MS + 15 * MINUTE
    );
    harness.clock.advance(14 * MINUTE);
    assert!(chunk(&harness, begun.transfer_id, 0).is_ok(), "minute 14");
    assert_eq!(
        u64::try_from(facts(&harness, begun.transfer_id).expires_at_ms).expect("positive"),
        START_MS + 29 * MINUTE,
        "the chunk gave fifteen minutes more"
    );
    harness.clock.advance(14 * MINUTE);
    assert!(
        chunk(&harness, begun.transfer_id, 0).is_ok(),
        "minute 28, past the first end"
    );
}

#[test]
fn a_row_of_another_boot_ends_by_its_wall_time_and_is_never_renewed() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    let expiry = facts(&harness, begun.transfer_id).expires_at_ms;
    // The other boot's counter is past the end of the first boot's life, which says nothing of it.
    harness.clock.set_boot(2, 20 * MINUTE);
    harness.clock.set(START_MS + 10 * MINUTE);
    assert!(
        chunk(&harness, begun.transfer_id, 0).is_ok(),
        "the wall time has not passed"
    );
    assert_eq!(
        facts(&harness, begun.transfer_id).expires_at_ms,
        expiry,
        "a row of another boot is not renewed"
    );
    harness.clock.set(START_MS + 16 * MINUTE);
    assert!(chunk(&harness, begun.transfer_id, 0).is_err());
}

#[test]
fn a_row_read_after_the_host_lost_its_boot_is_never_renewed() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    let expiry = facts(&harness, begun.transfer_id).expires_at_ms;
    harness.clock.lose_boot();
    harness.clock.set(START_MS + 10 * MINUTE);
    assert!(
        chunk(&harness, begun.transfer_id, 0).is_ok(),
        "the wall time has not passed"
    );
    assert_eq!(
        facts(&harness, begun.transfer_id).expires_at_ms,
        expiry,
        "a row read with no boot is not renewed"
    );
    harness.clock.set(START_MS + 16 * MINUTE);
    assert!(chunk(&harness, begun.transfer_id, 0).is_err());
}

#[test]
fn a_row_made_while_the_host_cannot_vouch_for_its_boot_ends_by_its_wall_time_alone() {
    let harness = harness_with_a_small_cap();
    harness.clock.lose_boot();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    let expiry = facts(&harness, begun.transfer_id).expires_at_ms;
    // The host vouches for a boot again after the begin, so a reading with a counter reaches a row
    // that has none, and only the row's own lack of a boot life keeps it from being renewed.
    harness.clock.set_boot(1, 10 * MINUTE);
    harness.clock.set(START_MS + 10 * MINUTE);
    assert!(chunk(&harness, begun.transfer_id, 0).is_ok());
    assert_eq!(
        facts(&harness, begun.transfer_id).expires_at_ms,
        expiry,
        "a row with no boot time is not renewed"
    );
    harness.clock.set(START_MS + 16 * MINUTE);
    assert!(chunk(&harness, begun.transfer_id, 0).is_err());
}

fn resume_params(harness: &Harness, transfer_id: TransferId) -> DownloadBeginParams {
    DownloadBeginParams {
        environment_id: harness.environment_id(),
        resume_transfer_id: Nullable::some(transfer_id),
        source: Nullable::null(),
        device_id: Nullable::null(),
    }
}

#[test]
fn a_resumed_begin_extends_the_idle_life() {
    let harness = harness_with_a_small_cap();
    let bytes = pattern(ONE_MIB + 17);
    let mut offer = offer_of(&harness, &bytes);
    let original = begun(&harness, &mut offer);
    let id = original.transfer_id;
    assert_eq!(original.expires_at_ms.get(), START_MS + 15 * MINUTE);
    assert_eq!(chunk(&harness, id, 0).expect("chunk 0"), bytes[..ONE_MIB]);
    drop(offer.source);
    offer.tree.close().expect("removes the original file");

    harness.clock.advance(14 * MINUTE);
    let resumed = harness
        .service
        .download_begin(&harness.actor, &resume_params(&harness, id))
        .expect("resumes");
    let renewed = START_MS + 29 * MINUTE;
    assert_eq!(
        resumed,
        DownloadBeginResult {
            resumed: true,
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(renewed),
            ..original
        }
    );
    assert_eq!(
        u64::try_from(facts(&harness, id).expires_at_ms).expect("positive"),
        renewed
    );
    assert_eq!(payloads_on_disk(&harness), 1);
    assert_eq!(
        harness.service.staged_byte_len().expect("sums"),
        bytes.len() as u64
    );

    // Minute 16 is past the original deadline. The second chunk still comes from the same copy.
    harness.clock.advance(2 * MINUTE);
    assert_eq!(
        chunk(&harness, resumed.transfer_id, 1).expect("chunk 1 after resume"),
        bytes[ONE_MIB..]
    );
}

#[test]
fn another_actor_cannot_resume_or_renew_an_offered_copy() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let id = begun(&harness, &mut offer).transfer_id;
    let wall_end = facts(&harness, id).expires_at_ms;
    let boot_end = boot_expiry(&harness, id);
    harness.clock.advance(14 * MINUTE);
    let other = kr_protocol::ids::ActorId::new("local:someone-else").expect("a valid principal");
    let refused = harness
        .service
        .download_begin(&other, &resume_params(&harness, id));
    assert!(matches!(
        refused,
        Err(TransferError::UnknownTransfer { .. })
    ));
    assert_eq!(facts(&harness, id).state, "open");
    assert_eq!(facts(&harness, id).expires_at_ms, wall_end);
    assert_eq!(boot_expiry(&harness, id), boot_end);
    harness.clock.advance(MINUTE);
    assert_eq!(
        harness
            .service
            .release_ended_offer_snapshots()
            .expect("sweeps"),
        1
    );
    assert_expired(&harness, id);
}

#[test]
fn resuming_a_released_offer_cannot_reopen_or_replace_it() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let id = begun(&harness, &mut offer).transfer_id;
    harness
        .service
        .download_release(&harness.actor, id)
        .expect("releases")
        .expect("an offer");
    let closed = facts(&harness, id);
    harness.clock.advance(MINUTE);
    let refused = harness
        .service
        .download_begin(&harness.actor, &resume_params(&harness, id));
    assert!(matches!(refused, Err(TransferError::SourceChanged { .. })));
    let row = facts(&harness, id);
    assert_eq!(row.state, "released");
    assert_eq!(row.expires_at_ms, closed.expires_at_ms);
    assert_eq!(row.reserved, 0);
    assert_eq!(payloads_on_disk(&harness), 0);
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 0);
}

#[test]
fn the_pass_releases_what_ended_and_not_what_a_chunk_just_extended() {
    let harness = harness_with_a_small_cap();
    let mut first = offer_of(&harness, &pattern(1000));
    let kept = begun(&harness, &mut first);
    // A second offer, of its own identifier, made at the same instant.
    let mut second = offer_of(&harness, &pattern(2000));
    let cancel = AtomicBool::new(false);
    let ended = match harness
        .service
        .stage_offer_snapshot(
            &OfferStaging {
                actor: &harness.actor,
                device_id: None,
                session_id: session_id(),
                offer_id: OfferId::new(Uuid::from_bytes([0x44; 16])),
                question_id: question_id(),
                offered: second.offered,
                cancel: &cancel,
            },
            &mut second.source,
        )
        .expect("stages")
    {
        Staged::Ready(staged) => {
            let transfer_id = staged.transfer_id();
            let result = harness.service.confirm_offer_snapshot(*staged, &cancel);
            assert!(matches!(result, Ok(Confirmed::Open(_))));
            transfer_id
        }
        Staged::Cancelled => panic!("the copy was ended"),
    };
    harness.clock.advance(14 * MINUTE);
    assert!(chunk(&harness, kept.transfer_id, 0).is_ok());
    harness.clock.advance(2 * MINUTE);
    let released = harness
        .service
        .release_ended_offer_snapshots()
        .expect("runs the pass");
    assert_eq!(released, 1);
    assert_eq!(facts(&harness, ended).state, "expired");
    assert_eq!(facts(&harness, ended).reserved, 0);
    assert_eq!(facts(&harness, kept.transfer_id).state, "open");
    assert_eq!(harness.service.staged_byte_len().expect("sums"), 1000);
}

/// A removal that fails keeps its charge and its mark, and the next pass tries again.
#[cfg(unix)]
#[test]
fn a_failed_removal_keeps_its_charge_and_the_pass_retries_it() {
    let harness = harness_with_a_small_cap();
    let mut offer = offer_of(&harness, &pattern(1000));
    let begun = begun(&harness, &mut offer);
    let (payload, held_aside) = block_removal(harness.service.staging().snapshots().display_path());

    harness.clock.advance(16 * MINUTE);
    assert_eq!(
        harness
            .service
            .release_ended_offer_snapshots()
            .expect("runs the pass"),
        1
    );
    let stuck = facts(&harness, begun.transfer_id);
    assert_eq!(stuck.state, "expired");
    assert_eq!(stuck.cleanup_pending, 1);
    assert_eq!(
        stuck.reserved, 1000,
        "the charge stays while the payload does"
    );

    // The payload is put back at its name, so the retry meets a file that it has to remove, and
    // not a name that is absent.
    std::fs::remove_dir(&payload).expect("takes the directory away");
    std::fs::rename(&held_aside, &payload).expect("puts the file back");
    assert_eq!(payloads_on_disk(&harness), 1);
    harness
        .service
        .release_ended_offer_snapshots()
        .expect("runs the pass again");
    assert!(!payload.exists(), "the retry removed the payload");
    assert_eq!(payloads_on_disk(&harness), 0);
    let cleared = facts(&harness, begun.transfer_id);
    assert_eq!(cleared.cleanup_pending, 0);
    assert_eq!(cleared.reserved, 0);
}
