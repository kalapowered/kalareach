//! The environment's backup service: its store, its reconciliation and its privacy hook.
//!
//! Section 24's ownership row for backup generations, and section 24's privacy paragraphs. Rule 12
//! applies to every path here: `backup.sqlite` and every staged byte live under the platform
//! temporary directory, which is on the internal disk, and nothing in this file launches a process.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use futures_util::FutureExt as _;
use kr_client::error::ClientError;
use kr_client::retry::UserAction;
use kr_client::services::{
    ArchiveAnswer, BackupManifestService, BackupState, CollectionSummary, Enrolled,
    FetchedGeneration, GenerationSummary, NewUpload, ObjectDeleted, ObjectRange, PartStored,
    PartTable, Published, RetentionAnswer, RetentionChange, RetentionPolicy, ServiceFuture,
    StorageLimits, StoragePrincipal, StorageService, StorageStatus, StorageUsage, StoredObject,
    UploadAborted, UploadCompleted, UploadCreated, UploadId, UploadPart, WriterSummary,
};
use kr_controller::backup::store::{
    AttemptOutcome, AttemptStatus, BackupStore, FenceRelease, GenerationRecord, LocalState,
    MadeFrom, NewGeneration, NewObject, ObligationKind, Production, Publication,
    READS_THROUGH_SCHEMA_VERSION, Remote, SCHEMA_VERSION, SetupCommit, SetupRecord, Step,
    UploadRecord, VERSION_9_RELEASE_RULE, definition_of_version_9,
};
use kr_controller::backup::uploader::{
    EXECUTOR as UPLOADER, Idle, SERVICE_CHAIN_LENGTH, Stepped, Uploader, generations_kept,
};
use kr_controller::backup::{Admitted, BackupService, SUBSYSTEM_NAME};
use kr_controller::error::ControllerError;
use kr_controller::quiet::{Quiet, RealTimer, Timer};
use kr_crypto::backup::{
    ArchivePlan, ArchiveRecipients, CollectionKind, KeyRotation, ObjectSource, SealedArchive,
    StagedObject, seal_archive, stage_object,
};
use kr_crypto::keys::{AuthorisationKeyPair, StoredEnvelopeKeyPair};
use kr_protocol::archive::{
    ArchiveDescriptor, BackupGenerationPublication, BackupGenerationPublicationPayload,
    BackupWriterRecord,
};
use kr_protocol::backup_checkpoint::HostCheckpoint;
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{ArchiveId, BackupGeneration, BackupObjectId, DeviceId};
use kr_protocol::pairing::GenerationCheckpoint;
use kr_protocol::scalars::{AuthorisationKey, Digest256, KeyId, TimestampMs, Uuid};
use kr_protocol::service::GatewayOrigin;
use kr_worker::privacy::{PrivacyGeneration, PrivacyMode, PrivacySubsystem};

/// Who these tests hand a dispatch attempt to. A real one names the transport that carries it.
const EXECUTOR: &str = "the test transport";

/// Privacy mode's hook over one backup service, for one pass at the current time.
fn privacy(service: &BackupService) -> kr_controller::backup::BackupPrivacy<'_> {
    service.privacy(kr_ipc::now_ms())
}

fn archive_id() -> ArchiveId {
    ArchiveId::new(Uuid::from_bytes([0x11; 16]))
}

fn owner_device() -> DeviceId {
    DeviceId::new(Uuid::from_bytes([0x33; 16]))
}

fn object_id(seed: u8) -> BackupObjectId {
    BackupObjectId::new(Uuid::from_bytes([seed; 16]))
}

/// A service whose store and staging directory live on the internal disk and go with the test.
struct Environment {
    service: BackupService,
    _root: tempfile::TempDir,
}

impl Environment {
    fn open() -> Self {
        let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
        let service = BackupService::in_memory(&root.path().join("backup"))
            .expect("a backup service with its own staging directory");
        Self::started(service, root)
    }

    /// One whose store is a file, so a test can read and write the same database beside it.
    fn at(state: &std::path::Path) -> Self {
        Self::started(
            BackupService::open(state).expect("a backup service on the internal disk"),
            tempfile::tempdir().expect("a disposable directory on the internal disk"),
        )
    }

    /// A service opens unready, so a started one has reconciled, exactly as a daemon does.
    fn started(service: BackupService, root: tempfile::TempDir) -> Self {
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("startup reconciliation");
        Self {
            service,
            _root: root,
        }
    }

    fn service(&self) -> &BackupService {
        &self.service
    }
}

/// One writer, one producer key and one recipient.
struct Producer {
    writer: AuthorisationKeyPair,
    sender: StoredEnvelopeKeyPair,
    device: StoredEnvelopeKeyPair,
}

impl Producer {
    fn generate() -> Self {
        Self {
            writer: AuthorisationKeyPair::generate().expect("a writer key"),
            sender: StoredEnvelopeKeyPair::generate().expect("a producer key"),
            device: StoredEnvelopeKeyPair::generate().expect("a device key"),
        }
    }

    fn seal(&self, generation: u64, objects: &[StagedObject]) -> SealedArchive {
        self.seal_with_manifest(generation, objects, object_id(0xf0))
    }

    /// Seals as [`Self::seal`] does, with the encrypted manifest under a name of the caller's.
    fn seal_with_manifest(
        &self,
        generation: u64,
        objects: &[StagedObject],
        manifest_object_id: BackupObjectId,
    ) -> SealedArchive {
        let mut recipients = ArchiveRecipients::new(CollectionKind::Owned);
        assert!(recipients.add(*self.device.public()));
        seal_archive(
            &self.writer,
            &self.sender,
            &recipients,
            &ArchivePlan {
                archive_id: archive_id(),
                backup_generation: BackupGeneration::new(generation),
                owner_device_id: owner_device(),
                manifest_object_id,
                created_at_ms: TimestampMs::new(1_700_000_000_000),
            },
            objects,
        )
        .expect("a sealed archive")
    }
}

fn stage(seed: u8, filename: &str, plaintext: &[u8]) -> StagedObject {
    stage_object(
        &ObjectSource {
            object_id: object_id(seed),
            filename,
            plaintext,
        },
        KeyRotation::INITIAL,
    )
    .expect("a staged object")
}

/// Acknowledges every object of one generation, as the upload attempt that carried them.
fn acknowledge_every_object(
    service: &BackupService,
    upload: u64,
    backup_generation: BackupGeneration,
    now_ms: TimestampMs,
) {
    for row in service
        .objects(archive_id(), backup_generation)
        .expect("a read")
    {
        service
            .note_object_uploaded(
                upload,
                archive_id(),
                backup_generation,
                row.object_id,
                now_ms,
            )
            .expect("the object is acknowledged");
    }
}

/// Carries one admitted generation as far as a publication attempt this host has dispatched.
///
/// Every object arrives, the executor holding the upload says that transfer finished, and the
/// descriptor the completion enqueues leaves too. Returns the publication attempt's sequence,
/// which is what an answer about it has to name.
fn dispatch_publication(
    service: &BackupService,
    upload: u64,
    backup_generation: BackupGeneration,
    now_ms: TimestampMs,
) -> u64 {
    acknowledge_every_object(service, upload, backup_generation, now_ms);
    service
        .note_attempt_accepted(upload, now_ms)
        .expect("the executor reports its upload finished");
    let publication = service
        .outbox()
        .expect("a read")
        .into_iter()
        .find(|attempt| {
            attempt.step == Step::Publish && attempt.backup_generation == backup_generation
        })
        .expect("a publication attempt");
    service
        .note_dispatched(publication.sequence, EXECUTOR, now_ms)
        .expect("the publication is in flight");
    publication.sequence
}

// ---------------------------------------------------------------------------------------------
// The store: one transaction per state transition.
// ---------------------------------------------------------------------------------------------

#[test]
fn admitting_a_generation_writes_its_objects_and_its_outbox_entry_with_it() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one"), stage(2, "b.cbor", b"two")];
    let sealed = producer.seal(1, &objects);

    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    assert_eq!(admitted.archive_id, archive_id());
    assert_eq!(
        admitted.staged_objects, 3,
        "two members and the encrypted manifest"
    );
    assert!(admitted.staged_bytes > 0);

    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.production, Production::Producing);
    assert_eq!(record.remote, Remote::Nothing);
    assert_eq!(record.writer_key_id, producer.writer.key_id());
    // The store's own durable generation, stamped inside the transaction that wrote the row. The
    // caller supplies none, so there is nothing for a stale one to be read from.
    let current = environment
        .service()
        .privacy_status()
        .expect("a read")
        .current_generation;
    assert_eq!(record.privacy_generation, current);
    assert_eq!(admitted.privacy_generation, current);
    assert_eq!(
        record.descriptor.as_deref(),
        Some(sealed.descriptor_bytes.as_slice())
    );

    let rows = environment
        .service()
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read");
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(row.local_state, LocalState::Present);
        assert_eq!(row.acknowledged_bytes, 0);
        assert!(!row.is_acknowledged());
        assert!(
            row.staged_path.exists(),
            "the ciphertext is on this host at {}",
            row.staged_path.display()
        );
        let bytes = std::fs::read(&row.staged_path).expect("the staged ciphertext");
        assert_eq!(bytes.len() as u64, row.encrypted_len);
    }

    let outbox = environment.service().outbox().expect("a read");
    assert_eq!(outbox.len(), 1, "one attempt, admitted with the generation");
    assert_eq!(outbox[0].step, Step::Upload);
    assert_eq!(outbox[0].status, AttemptStatus::Queued);
    assert_eq!(outbox[0].outcome, None);
    assert_eq!(outbox[0].executor, None);
    assert_eq!(outbox[0].privacy_generation, current);
    assert_eq!(outbox[0].sequence, admitted.sequence);
}

#[test]
fn the_publish_step_is_enqueued_with_the_last_object_that_finished_uploading() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one"), stage(2, "b.cbor", b"two")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_500))
        .expect("the upload is in flight");

    let rows = environment
        .service()
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read");
    for (index, row) in rows.iter().enumerate() {
        let complete = environment
            .service()
            .note_object_uploaded(
                admitted.sequence,
                archive_id(),
                BackupGeneration::new(1),
                row.object_id,
                TimestampMs::new(6_000),
            )
            .expect("the object is recorded");
        assert_eq!(
            complete,
            index + 1 == rows.len(),
            "only the last object completes the generation"
        );
    }

    // The object that completed the generation enqueues the publish step in the same transaction.
    // It ends no attempt: the upload keeps its place, because one object arriving is not the end
    // of a transfer and the objects say nothing about whether that executor is still sending.
    let outbox = environment.service().outbox().expect("a read");
    assert_eq!(outbox.len(), 2);
    assert!(
        outbox
            .iter()
            .any(|attempt| attempt.step == Step::Upload
                && attempt.status == AttemptStatus::Dispatched),
        "the upload attempt is still owed an answer"
    );
    assert!(
        outbox
            .iter()
            .any(|attempt| attempt.step == Step::Publish
                && attempt.status == AttemptStatus::Queued),
        "the publish step is enqueued"
    );

    // And a repeated acknowledgement of an object that had already arrived does not enqueue a
    // second publication.
    let first = rows[0].object_id;
    environment
        .service()
        .note_object_uploaded(
            admitted.sequence,
            archive_id(),
            BackupGeneration::new(1),
            first,
            TimestampMs::new(6_500),
        )
        .expect("a repeated acknowledgement");
    let outbox = environment.service().outbox().expect("a read");
    assert_eq!(outbox.len(), 2, "one publication, however often it is told");

    // The executor that held the upload says its transfer finished. That, and nothing else, ends
    // it; nothing can resume an upload that has finished.
    environment
        .service()
        .note_attempt_accepted(admitted.sequence, TimestampMs::new(6_600))
        .expect("the executor reports its upload finished");
    let outbox = environment.service().outbox().expect("a read");
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].step, Step::Publish);
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.production, Production::Producing);
    assert_eq!(
        record.remote,
        Remote::Objects,
        "the service holds its ciphertext, and no descriptor of it yet"
    );
}

// ---------------------------------------------------------------------------------------------
// Startup reconciliation.
// ---------------------------------------------------------------------------------------------

#[test]
fn reconciliation_resumes_what_is_authorised_and_cancels_what_is_not() {
    let environment = Environment::open();
    let producer = Producer::generate();
    // A second producer of the same collection, with its own signing key. The writer a generation
    // is admitted under has to be the writer that signed it, so the second generation is sealed by
    // the writer it is admitted under.
    let leaving = Producer::generate();
    for writer in [producer.writer.key_id(), leaving.writer.key_id()] {
        environment
            .service()
            .enrol_writer(writer, archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
    }

    let objects = [stage(1, "a.cbor", b"one")];
    let first = producer.seal(1, &objects);
    let second = leaving.seal(2, &objects);
    for (sealed, writer) in [
        (&first, producer.writer.key_id()),
        (&second, leaving.writer.key_id()),
    ] {
        environment
            .service()
            .admit(sealed, &objects, writer, TimestampMs::new(5_000))
            .expect("the generation is admitted");
    }

    // The owner retires the second writer, and the daemon restarts.
    environment
        .service()
        .retire_writer(
            archive_id(),
            leaving.writer.key_id(),
            TimestampMs::new(6_000),
        )
        .expect("the writer is retired");
    let outcome = environment
        .service()
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");

    assert_eq!(
        outcome.resumed,
        vec![(archive_id(), BackupGeneration::new(1))]
    );
    assert_eq!(
        outcome.no_longer_authorised,
        vec![(archive_id(), BackupGeneration::new(2))]
    );
    assert!(outcome.outcome_unknown.is_empty());

    let cancelled = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(2))
        .expect("a read")
        .expect("the generation");
    assert_eq!(cancelled.production, Production::Cancelled);
    assert!(
        cancelled
            .detail
            .as_deref()
            .expect("a reason")
            .contains("no longer holds an enrolment")
    );
    assert!(
        environment
            .service()
            .outbox()
            .expect("a read")
            .iter()
            .all(|entry| entry.backup_generation == BackupGeneration::new(1)),
        "a cancelled generation leaves nothing in the outbox"
    );
}

#[test]
fn a_publication_that_left_this_host_and_was_never_answered_is_recorded_as_unknown() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_500))
        .expect("the upload is in flight");

    // Every object arrives, the publish step is enqueued and dispatched, and then this host stops.
    for row in environment
        .service()
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        environment
            .service()
            .note_object_uploaded(
                admitted.sequence,
                archive_id(),
                BackupGeneration::new(1),
                row.object_id,
                TimestampMs::new(6_000),
            )
            .expect("the object is recorded");
    }
    let publish = environment
        .service()
        .outbox()
        .expect("a read")
        .into_iter()
        .find(|entry| entry.step == Step::Publish)
        .expect("a publish entry");
    environment
        .service()
        .note_dispatched(publish.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("the entry is dispatched");

    let outcome = environment
        .service()
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    assert_eq!(
        outcome.outcome_unknown,
        vec![(archive_id(), BackupGeneration::new(1))]
    );
    assert!(outcome.resumed.is_empty());
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.remote, Remote::Unknown);
    assert_eq!(record.production, Production::Cancelled);
    assert!(
        record
            .detail
            .as_deref()
            .expect("a reason")
            .contains("not something this host can say")
    );
}

#[test]
fn a_resumed_upload_is_a_new_attempt_and_the_one_that_left_stays_unanswered() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("the upload is dispatched");

    // The same object under the same identity and hash is the same object, so sending it again is
    // not a second publication. It is, however, a second *attempt*: the one that left this host
    // keeps its identity and its unanswered status, because a restart establishes nothing about
    // what became of it.
    let outcome = environment
        .service()
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    assert_eq!(
        outcome.resumed,
        vec![(archive_id(), BackupGeneration::new(1))]
    );
    assert_eq!(
        outcome.unanswered,
        vec![(archive_id(), BackupGeneration::new(1))]
    );
    assert!(outcome.outcome_unknown.is_empty());
    let outbox = environment.service().outbox().expect("a read");
    assert_eq!(outbox.len(), 2, "the attempt that left, and a fresh one");
    assert_eq!(outbox[0].sequence, admitted.sequence);
    assert_eq!(
        outbox[0].status,
        AttemptStatus::Dispatched,
        "nothing here establishes how the attempt that left ended"
    );
    assert_eq!(outbox[0].executor.as_deref(), Some(EXECUTOR));
    assert_eq!(outbox[1].status, AttemptStatus::Queued);
    assert_eq!(outbox[1].step, Step::Upload);
    assert_ne!(outbox[1].sequence, admitted.sequence);

    // A fence arriving now therefore writes down what each one really is: the attempt that left is
    // followed, and only the fresh one is cancelled. A cancellation of the first would have ended
    // the only record that anything of this generation had gone anywhere.
    environment
        .service()
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(8_000))
        .expect("the fence is raised");
    let owed = environment.service().obligations().expect("a read");
    let resolve: Vec<u64> = owed
        .iter()
        .filter(|obligation| obligation.kind == ObligationKind::ResolveUpload)
        .filter_map(|obligation| obligation.entry_sequence)
        .collect();
    let cancel: Vec<u64> = owed
        .iter()
        .filter(|obligation| obligation.kind == ObligationKind::CancelEntry)
        .filter_map(|obligation| obligation.entry_sequence)
        .collect();
    assert_eq!(resolve, vec![admitted.sequence]);
    assert_eq!(cancel, vec![outbox[1].sequence]);
}

#[test]
fn a_fence_stops_admission_and_dispatch_and_survives_a_restart() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let second = producer.seal(2, &objects);
    let admitted;
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        admitted = service
            .admit(
                &sealed,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");

        privacy(&service)
            .fence(PrivacyGeneration::new(4))
            .expect("the fence goes up");
        assert_eq!(service.fenced_at().expect("a read"), Some(4));

        // A fence that recorded a number and let the queue go would be a fence in name only.
        assert!(
            service
                .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
                .is_err(),
            "the entry the fence stopped does not leave this host"
        );
        assert!(
            service
                .admit(
                    &second,
                    &objects,
                    producer.writer.key_id(),
                    TimestampMs::new(6_000),
                )
                .is_err(),
            "no more content-bearing backup work is admitted while the fence holds"
        );
    }

    // A restart comes back fenced, and its reconciliation puts nothing back in hand. The fence
    // prohibited production for that generation when it went up, and a restart does not undo it.
    let service = BackupService::open(&state).expect("the service opens again");
    assert_eq!(service.fenced_at().expect("a read"), Some(4));
    assert!(
        service
            .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
            .is_err()
    );
    let outcome = service
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    assert!(outcome.resumed.is_empty());
    assert!(outcome.unanswered.is_empty(), "nothing had left this host");
    let record = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the record");
    assert_eq!(record.production, Production::Cancelled);
    assert!(
        record
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("privacy generation 4")),
        "the record says which fence stopped it: {:?}",
        record.detail
    );
}

#[test]
fn a_writer_enrolled_for_one_archive_does_not_authorise_another() {
    let environment = Environment::open();
    let producer = Producer::generate();
    let elsewhere = ArchiveId::new(Uuid::from_bytes([0x99; 16]));
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), elsewhere, TimestampMs::new(1))
        .expect("the writer is enrolled for another archive");

    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    assert!(
        environment
            .service()
            .admit(
                &sealed,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .is_err(),
        "an enrolment for one collection does not authorise work for another"
    );
}

#[test]
fn a_generation_already_admitted_is_not_admitted_again() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    let staged: Vec<std::path::PathBuf> = environment
        .service()
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .into_iter()
        .map(|row| row.staged_path)
        .collect();
    let before: Vec<Vec<u8>> = staged
        .iter()
        .map(|path| std::fs::read(path).expect("the staged ciphertext"))
        .collect();

    // Sealing the same generation again produces different ciphertext under different keys. If it
    // were staged over the top of the first, the rows this host has committed would name bytes
    // that no longer open.
    let again = producer.seal(1, &objects);
    assert!(
        environment
            .service()
            .admit(
                &again,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(6_000),
            )
            .is_err(),
        "a generation this host already accounts for is not admitted again"
    );
    for (path, bytes) in staged.iter().zip(before) {
        assert_eq!(
            std::fs::read(path).expect("the staged ciphertext"),
            bytes,
            "nothing wrote over the ciphertext this host is accounting for"
        );
    }
}

#[test]
fn releasing_the_fence_admits_backup_production_again_under_the_new_generation() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];

    let environment = environment;
    let mut mode = PrivacyMode::new();
    mode.open_generation(TimestampMs::new(6_000));
    {
        let mut backup = privacy(&environment.service);
        let mut subsystems: Vec<&mut dyn PrivacySubsystem> = vec![&mut backup];
        mode.apply(&mut subsystems, TimestampMs::new(6_000));
    }
    assert!(
        environment
            .service()
            .admit(
                &producer.seal(1, &objects),
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(6_500),
            )
            .is_err(),
        "nothing is admitted while the fence holds"
    );

    // Turning privacy mode off releases the fence, under a generation of its own. Nothing the
    // fence cancelled comes back.
    let fenced_at = mode.generation();
    let resumed = mode.disable(TimestampMs::new(7_000));
    assert_eq!(
        environment
            .service()
            .release_fence(fenced_at, resumed.generation, TimestampMs::new(7_000))
            .expect("the release is attempted"),
        FenceRelease::Released,
        "nothing was left staged, so the fence has nothing outstanding under it"
    );
    assert_eq!(environment.service().fenced_at().expect("a read"), None);
    environment
        .service()
        .admit(
            &producer.seal(2, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(8_000),
        )
        .expect("backup production is admitted again");
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(2))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.privacy_generation, resumed.generation.get());
    assert!(
        environment
            .service()
            .generation(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .is_none(),
        "what the fence stopped is not reconstructed"
    );
}

// ---------------------------------------------------------------------------------------------
// The privacy hook, under the privacy generation contract.
// ---------------------------------------------------------------------------------------------

/// KR-REQ-24.27: privacy mode fences the backup service, takes back what was not sent and removes
/// the ciphertext this host staged.
#[test]
fn privacy_mode_fences_cancels_and_removes_what_this_host_still_holds() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");

    // One generation is staged and undispatched; a second has already been published.
    let objects = [stage(1, "a.cbor", b"one")];
    let staged = producer.seal(1, &objects);
    environment
        .service()
        .admit(
            &staged,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    let published = producer.seal(2, &objects);
    let second = environment
        .service()
        .admit(
            &published,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_100),
        )
        .expect("the generation is admitted");
    // The second generation goes the whole way: its upload leaves, every object arrives, its
    // executor reports the transfer finished, and the descriptor it enqueues leaves and is
    // accepted.
    environment
        .service()
        .note_dispatched(second.sequence, EXECUTOR, TimestampMs::new(5_110))
        .expect("its upload is in flight");
    let publication = dispatch_publication(
        environment.service(),
        second.sequence,
        BackupGeneration::new(2),
        TimestampMs::new(5_180),
    );
    assert_eq!(
        environment
            .service()
            .note_published(
                publication,
                PrivacyGeneration::INITIAL,
                TimestampMs::new(5_200)
            )
            .expect("the second generation is published"),
        Publication::Recorded
    );

    let mut mode = PrivacyMode::new();
    let generation = mode.open_generation(TimestampMs::new(6_000));
    let staged_paths: Vec<std::path::PathBuf> = environment
        .service()
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .into_iter()
        .map(|row| row.staged_path)
        .collect();

    let enabling = {
        let mut backup = privacy(&environment.service);
        let mut subsystems: Vec<&mut dyn PrivacySubsystem> = vec![&mut backup];
        mode.apply(&mut subsystems, TimestampMs::new(6_000))
    };
    assert_eq!(enabling.generation, generation);

    let (name, fenced) = enabling.fenced[0];
    assert_eq!(name, SUBSYSTEM_NAME);
    assert_eq!(fenced.queues, 1);
    assert_eq!(
        fenced.items, 1,
        "one undispatched entry was holding content"
    );

    let (_, cancelled) = enabling.cancelled[0];
    assert_eq!(cancelled.undispatched, 1);
    assert_eq!(cancelled.in_flight, 0);

    let (_, removed) = enabling.removed[0];
    assert!(removed.bytes > 0, "staged ciphertext left this host");
    assert!(removed.records > 0);
    for path in &staged_paths {
        assert!(
            !path.exists(),
            "the staged ciphertext at {} is gone",
            path.display()
        );
    }

    // The unpublished generation is forgotten; the published one is kept as a retained artifact.
    assert!(
        environment
            .service()
            .generation(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .is_none()
    );
    let kept = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(2))
        .expect("a read")
        .expect("the published generation is kept");
    assert_eq!(kept.remote, Remote::Published);
    for row in environment
        .service()
        .objects(archive_id(), BackupGeneration::new(2))
        .expect("a read")
    {
        assert_eq!(row.local_state, LocalState::Absent);
        assert!(!row.staged_path.exists());
    }

    // What had already left is shown rather than erased, with a deletion of its own.
    assert_eq!(enabling.exported.len(), 1);
    let exported = &enabling.exported[0];
    assert_eq!(exported.kind, "backup archive");
    assert!(exported.reference.contains("generation 2"));
    assert!(
        !exported.deletable,
        "this host holds no route to ask for the removal, and does not claim one"
    );
    assert!(
        !exported.reference.contains('/'),
        "the reference is an archive, never a path: {}",
        exported.reference
    );

    // What is kept is named rather than quietly retained.
    assert_eq!(enabling.kept.len(), 3);
    assert!(
        enabling
            .kept
            .iter()
            .any(|kept| kept.what.contains("folders sessions started in")),
        "the folders the restore list keeps are named"
    );
    for kept in &enabling.kept {
        assert!(!kept.what.is_empty());
        assert!(!kept.why.is_empty());
    }

    // Nothing is outstanding, and nothing failed, so cleanup is complete.
    assert!(
        environment
            .service()
            .obligations()
            .expect("a read")
            .is_empty()
    );
    let backup = privacy(&environment.service);
    let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
    assert!(PrivacyMode::reconcile(&subsystems).is_complete());
}

#[test]
fn dispatched_backup_work_keeps_reconciliation_open_until_it_is_settled() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("the upload is in flight");

    let mut mode = PrivacyMode::new();
    mode.open_generation(TimestampMs::new(6_000));
    let enabling = {
        let mut backup = privacy(&environment.service);
        let mut subsystems: Vec<&mut dyn PrivacySubsystem> = vec![&mut backup];
        mode.apply(&mut subsystems, TimestampMs::new(6_000))
    };
    let (_, cancelled) = enabling.cancelled[0];
    assert_eq!(cancelled.undispatched, 0);
    assert_eq!(cancelled.in_flight, 1, "it had already left this host");
    assert_eq!(enabling.in_flight(), 1);

    {
        let backup = privacy(&environment.service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(
            !PrivacyMode::reconcile(&subsystems).is_complete(),
            "cleanup is not complete while a backup is still in flight"
        );
    }

    // The upload is followed to its end and the generation is settled, and only then is cleanup
    // complete.
    environment
        .service()
        .note_attempt_stopped(admitted.sequence, TimestampMs::new(7_000))
        .expect("the outcome is recorded");
    let backup = privacy(&environment.service);
    let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
    assert!(PrivacyMode::reconcile(&subsystems).is_complete());
}

#[test]
fn a_result_is_published_only_under_the_generation_this_host_admitted_the_work_under() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
        .expect("the upload is in flight");
    let publication = dispatch_publication(
        environment.service(),
        admitted.sequence,
        BackupGeneration::new(1),
        TimestampMs::new(5_200),
    );

    // Privacy mode is enabled. The boundary is the store's own: raising the fence is what moves
    // the generation in force, so nothing a caller says can put the line somewhere else.
    privacy(&environment.service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");

    // The answer to work admitted before privacy mode was enabled comes back afterwards. It is an
    // answer, so it is recorded as one: the service holds that archive. It is not a publication of
    // this host's, because this host was stopped before it could make one.
    assert_eq!(
        environment
            .service()
            .note_published(
                publication,
                PrivacyGeneration::INITIAL,
                TimestampMs::new(7_000),
            )
            .expect("a late old-generation answer is recorded"),
        Publication::RetainedArtifact {
            privacy_generation: 0
        }
    );

    // And relabelling it does not help: the generation the work was admitted under is the store's,
    // not the caller's, so a caller that could name it could not name its way past the boundary.
    let relabelled = environment
        .service()
        .note_published(
            publication,
            PrivacyGeneration::new(1),
            TimestampMs::new(7_000),
        )
        .expect_err("a result relabelled with the generation in force");
    assert!(
        relabelled
            .to_string()
            .contains("this host admitted the work under 0")
    );
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(
        record.remote,
        Remote::Published,
        "the service holds it, and that is written down"
    );
    assert_ne!(
        record.production,
        Production::Complete,
        "no production of this host's completed after privacy mode stopped it"
    );

    // Work admitted under the generation in force publishes. Privacy mode is off again here,
    // because a host in privacy mode admits no content-bearing backup work at all, and the fence
    // comes down only once the cleanup it wrote down is finished.
    privacy(&environment.service)
        .cancel_undispatched(PrivacyGeneration::new(1))
        .expect("the undispatched work is taken back");
    privacy(&environment.service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert_eq!(
        environment
            .service()
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(8_000),
            )
            .expect("a release"),
        FenceRelease::Released
    );
    // With the fence down, the work it cancelled still cannot publish. Its ciphertext went, its
    // production is over for good, and what the service holds of it stays a retained artifact
    // however often the answer is repeated.
    assert_eq!(
        environment
            .service()
            .note_published(
                publication,
                PrivacyGeneration::INITIAL,
                TimestampMs::new(8_500),
            )
            .expect("a repeated answer about the old archive"),
        Publication::RetainedArtifact {
            privacy_generation: 0
        }
    );
    let old = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the record a service's copy is accounted for by");
    assert_eq!(old.production, Production::Cancelled);
    assert_eq!(old.remote, Remote::Published);

    let second = producer.seal(2, &objects);
    let resumed = environment
        .service()
        .admit(
            &second,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(9_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(resumed.sequence, EXECUTOR, TimestampMs::new(9_100))
        .expect("the upload is in flight");
    let second_publication = dispatch_publication(
        environment.service(),
        resumed.sequence,
        BackupGeneration::new(2),
        TimestampMs::new(9_500),
    );
    environment
        .service()
        .note_published(
            second_publication,
            PrivacyGeneration::new(2),
            TimestampMs::new(10_000),
        )
        .expect("a result from the generation in force");
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(2))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.production, Production::Complete);
    assert_eq!(record.remote, Remote::Published);
}

#[test]
fn a_publication_answered_after_the_line_is_an_artifact_and_never_a_new_one() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    // The upload leaves, every object arrives, the executor says that transfer finished, and the
    // descriptor it enqueues leaves too.
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
        .expect("the upload is in flight");
    let publication = dispatch_publication(
        environment.service(),
        admitted.sequence,
        BackupGeneration::new(1),
        TimestampMs::new(5_300),
    );

    // The request is accepted and the fence does not go up. The host is stopped all the same, so
    // an answer arriving now is an artifact this host accounts for rather than a publication it
    // made.
    environment
        .service()
        .accept_privacy_request(PrivacyGeneration::new(1), TimestampMs::new(6_000))
        .expect("the request is accepted");
    assert_eq!(
        environment
            .service()
            .note_published(
                publication,
                PrivacyGeneration::INITIAL,
                TimestampMs::new(7_000)
            )
            .expect("an answer while this host is stopped"),
        Publication::RetainedArtifact {
            privacy_generation: 0
        }
    );
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_ne!(record.production, Production::Complete);
    assert_eq!(record.remote, Remote::Published);

    // And the publication attempt that carried it is over, so nothing is left waiting for an
    // answer it has already had.
    assert!(
        environment.service().outbox().expect("a read").is_empty(),
        "the answer ended the attempt that carried it"
    );
    let attempts = environment.service().attempts().expect("a read");
    assert_eq!(attempts.len(), 2, "the upload and the publication");
    for attempt in &attempts {
        assert_eq!(attempt.status, AttemptStatus::Terminal);
        assert_eq!(attempt.outcome, Some(AttemptOutcome::Accepted));
    }
}

/// The caller's record of the privacy boundary and the fence are one step for backup production.
/// An answer that arrives once the record is written, and before the fence is up, waits for the
/// fence and is then an artifact; a record that fails changes nothing here.
#[test]
fn an_answer_between_the_callers_record_and_the_fence_waits_and_finds_the_fence_up() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
        .expect("the upload is in flight");
    let publication = dispatch_publication(
        environment.service(),
        admitted.sequence,
        BackupGeneration::new(1),
        TimestampMs::new(5_300),
    );

    let (recorded_tx, recorded_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        // Owned here, so a failed assertion lets the paused record finish rather than wait.
        let go_tx = go_tx;
        let service = environment.service();
        let fencing = scope.spawn(move || {
            service.raise_fence_recorded(PrivacyGeneration::new(1), TimestampMs::new(6_000), || {
                // The caller's record is written; the fence has not gone up yet.
                let _ = recorded_tx.send(());
                let _ = go_rx.recv();
                Ok::<(), &str>(())
            })
        });
        recorded_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the record is written");
        let (answered_tx, answered_rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let answered = service.note_published(
                publication,
                PrivacyGeneration::INITIAL,
                TimestampMs::new(6_500),
            );
            let _ = answered_tx.send(answered);
        });
        assert!(
            answered_rx
                .recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "no backup decision falls between the record and the fence"
        );
        go_tx.send(()).expect("the paused record goes on");
        fencing
            .join()
            .expect("the fencing finishes")
            .expect("the record was written")
            .expect("the fence goes up");
        let answered = answered_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the decision is made")
            .expect("the answer is recorded");
        assert_eq!(
            answered,
            Publication::RetainedArtifact {
                privacy_generation: 0
            },
            "decided after this host stopped at the boundary"
        );
    });
    assert_eq!(environment.service().fenced_at().expect("a read"), Some(1));

    // A record that fails returns its own error, and the service is as it was.
    let untouched = Environment::open();
    let refused = untouched.service().raise_fence_recorded(
        PrivacyGeneration::new(1),
        TimestampMs::new(6_000),
        || Err("the record was refused"),
    );
    assert!(matches!(refused, Err("the record was refused")));
    assert_eq!(untouched.service().fenced_at().expect("a read"), None);
    assert_eq!(untouched.service().unready(), None);
    assert!(
        untouched
            .service()
            .outstanding_work()
            .expect("a read")
            .failed_steps
            .is_empty()
    );
}

#[test]
fn a_fence_is_recorded_durably_and_a_restart_comes_back_fenced() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        assert_eq!(service.fenced_at().expect("a read"), None);
        let fenced = privacy(&service)
            .fence(PrivacyGeneration::new(4))
            .expect("the fence goes up");
        assert_eq!(fenced.queues, 1);
        // The fence writes its own scope down. There is nothing staged here, so the only thing it
        // owes is the walk of the staging directory, which is how ciphertext no row names is found.
        let owed = service.obligations().expect("a read");
        assert_eq!(owed.len(), 1);
        assert_eq!(owed[0].kind, ObligationKind::ScanStaging);
        assert_eq!(service.fenced_at().expect("a read"), Some(4));
    }
    // A host that held the fence in memory would come back and dispatch what it had just stopped.
    let reopened = BackupService::open(&state).expect("the service opens again");
    reopened
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");
    assert_eq!(reopened.fenced_at().expect("a read"), Some(4));
    assert_eq!(reopened.obligations().expect("a read").len(), 1);
}

#[test]
fn a_store_that_will_not_take_the_request_reports_work_outstanding_rather_than_completion() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let service = BackupService::open(&state).expect("a backup service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");

    // Put SQLite into query-only mode so writes fail while reads still work.
    service.set_query_only(true).expect("query_only pragma");

    // The request cannot be accepted, so there is no request and no obligation: no design can
    // persist a request in the database that would not take it.
    let error = service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(6_000))
        .expect_err("a store that will not write says so");
    assert!(
        matches!(
            error,
            kr_controller::error::ControllerError::RegistryUnavailable { .. }
        ),
        "the reason is the answer: {error}"
    );
    let refused = privacy(&service)
        .fence(PrivacyGeneration::new(1))
        .expect_err("a store that will not take the request raises no fence");
    assert!(
        refused.reason().contains("could not be raised"),
        "{refused}"
    );
    assert_eq!(
        service.privacy_status().expect("a read").pending_activation,
        None
    );
    assert!(service.fenced_at().expect("a read").is_none());
    assert!(service.obligations().expect("a read").is_empty());

    // And the subsystem says it cannot say, with the store's own reason, to any hook built
    // afterwards as well. A host that cannot say what it owes does not owe nothing, and privacy
    // mode must never read the first as the second.
    let reason = privacy(&service)
        .outstanding()
        .expect_err("a refused step is in the way");
    assert!(reason.reason().contains("readonly"), "{reason}");
    let work = service.outstanding_work().expect("reads still work");
    assert!(!work.is_complete());
    assert_eq!(work.failed_steps.len(), 1);
    assert!(
        work.failed_steps[0]
            .starts_with("raise the backup privacy fence for privacy generation 1 ("),
        "{:?}",
        work.failed_steps
    );

    // Production is stopped by that guard, and the gates are where it is enforced. The store holds
    // no row for this: the request it would not take left nothing behind.
    service.set_query_only(false).expect("query_only pragma");
    assert_eq!(
        service.privacy_status().expect("a read").pending_activation,
        None
    );
    assert!(service.fenced_at().expect("a read").is_none());
    let producer = Producer::generate();
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let refusal = service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(6_500),
        )
        .expect_err("nothing is admitted by a host that failed to stop");
    assert!(
        refusal
            .to_string()
            .contains("could not raise the backup privacy fence for privacy generation 1"),
        "{refusal}"
    );
    assert!(
        service
            .note_dispatched(1, EXECUTOR, TimestampMs::new(6_500))
            .is_err(),
        "and nothing is dispatched either"
    );

    // That step, for its own request, is what ends it.
    let fenced = privacy(&service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    assert_eq!(fenced.queues, 1, "the backup outbox is fenced");
    assert_eq!(fenced.items, 0, "nothing was admitted to cancel");
    assert!(
        service
            .outstanding_work()
            .expect("a read")
            .failed_steps
            .is_empty()
    );
    assert!(service.unready().is_none());
    assert_eq!(service.fenced_at().expect("a read"), Some(1));

    // A newer request now fails to be accepted, and this host is stopped again.
    service.set_query_only(true).expect("query_only pragma");
    service
        .raise_fence(PrivacyGeneration::new(3), TimestampMs::new(7_000))
        .expect_err("a store that will not write says so");
    service.set_query_only(false).expect("query_only pragma");
    let failed = service.outstanding_work().expect("a read").failed_steps;
    assert_eq!(failed.len(), 1);
    assert!(
        failed[0].starts_with("raise the backup privacy fence for privacy generation 3 ("),
        "{failed:?}"
    );

    // Repeating the older request, which this host already applied, succeeds and establishes
    // nothing whatever about the newer one that failed. The guard holds, and so does the gate.
    service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(7_500))
        .expect("a repeat of an applied request reads its record back");
    assert_eq!(
        service.outstanding_work().expect("a read").failed_steps,
        failed,
        "an older success does not establish that the newer failure recovered"
    );
    assert!(service.unready().is_some());

    // Its own retry does.
    service
        .raise_fence(PrivacyGeneration::new(3), TimestampMs::new(8_000))
        .expect("the request that failed is accepted at last");
    assert!(
        service
            .outstanding_work()
            .expect("a read")
            .failed_steps
            .is_empty()
    );
    assert!(service.unready().is_none());
}

#[test]
fn a_service_admits_and_dispatches_nothing_until_it_has_reconciled() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let service = BackupService::open(&state).expect("a backup service");
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");

    // What an earlier process left unfinished is not established until reconciliation has read it
    // back, so nothing is admitted into a store nothing has read.
    let refusal = service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect_err("a store nothing has reconciled admits nothing");
    assert!(
        refusal.to_string().contains("has not reconciled"),
        "{refusal}"
    );
    assert!(service.unready().is_some());

    service
        .reconcile(TimestampMs::new(4_000))
        .expect("startup reconciliation");
    assert!(service.unready().is_none());
    let admitted = service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("production is admitted once the store has been read back");
    service
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("and dispatched");
}

#[test]
fn an_activation_that_fails_leaves_the_request_and_its_obligation_behind() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .accept_privacy_request(PrivacyGeneration::new(4), TimestampMs::new(6_000))
            .expect("the request is accepted");
        // Everything after the request fails. The request stands, because it was committed on its
        // own before anything was attempted over it.
        service.set_query_only(true).expect("query_only pragma");
        assert!(
            privacy(&service).fence(PrivacyGeneration::new(4)).is_err(),
            "no fence is reported that did not go up"
        );
        assert!(privacy(&service).outstanding().is_err());
    }

    // A restart reads the request and its obligation back. Neither an empty list nor another
    // step's success can stand in for the activation this host never performed.
    let reopened = BackupService::open(&state).expect("the service opens again");
    reopened
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");
    assert_eq!(
        reopened
            .privacy_status()
            .expect("a read")
            .pending_activation,
        Some(4),
        "the accepted request waits for its activation"
    );
    let owed = reopened.obligations().expect("a read");
    assert_eq!(owed.len(), 1);
    assert_eq!(owed[0].kind, ObligationKind::ActivateFence);
    assert_eq!(owed[0].target_key, "request:4");
    assert!(privacy(&reopened).outstanding().expect("a count") > 0);
    assert_eq!(
        reopened.fenced_at().expect("a read"),
        Some(4),
        "a request whose fence never went up still stops production"
    );

    // Its own retry is what ends it.
    let fenced = privacy(&reopened)
        .fence(PrivacyGeneration::new(4))
        .expect("its own retry raises it");
    assert_eq!(fenced.queues, 1);
    let owed = reopened.obligations().expect("a read");
    assert!(
        owed.iter()
            .all(|obligation| obligation.kind != ObligationKind::ActivateFence),
        "the activation is done, and what is left is the scope it wrote: {owed:?}"
    );
    let status = reopened.privacy_status().expect("a read");
    assert_eq!(
        (status.pending_activation, status.unreleased_fence),
        (None, Some(4)),
        "the request is applied and its fence is raised and not yet released"
    );
}

#[test]
fn a_fence_is_released_only_when_nothing_is_owed_under_it_and_never_by_hand() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let service = BackupService::open(&state).expect("a backup service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");
    service
        .accept_privacy_request(PrivacyGeneration::new(2), TimestampMs::new(6_000))
        .expect("the request is accepted");

    // The activation obligation is outstanding, so the fence stands.
    assert_eq!(
        service
            .release_fence(
                PrivacyGeneration::new(2),
                PrivacyGeneration::new(3),
                TimestampMs::new(7_000),
            )
            .expect("the release is attempted"),
        FenceRelease::NotHeld,
        "there is no raised fence yet, only the obligation to raise one"
    );
    let fenced = privacy(&service)
        .fence(PrivacyGeneration::new(2))
        .expect("the fence goes up");
    assert_eq!(fenced.queues, 1);

    // A release under a generation that is not newer is refused outright.
    assert!(
        service
            .release_fence(
                PrivacyGeneration::new(2),
                PrivacyGeneration::new(2),
                TimestampMs::new(7_000),
            )
            .is_err(),
        "production never resumes under the generation the fence stopped it at"
    );

    // The fence wrote down a walk of the staging directory, and that is outstanding, so the fence
    // stands. Backup production does not resume into a scope this host has not finished clearing.
    assert_eq!(
        service
            .release_fence(
                PrivacyGeneration::new(2),
                PrivacyGeneration::new(3),
                TimestampMs::new(7_000),
            )
            .expect("the release is attempted"),
        FenceRelease::Pending { obligations: 1 }
    );
    assert_eq!(service.fenced_at().expect("a read"), Some(2));

    // Direct SQL cannot get round it either: the trigger refuses the release and the deletion.
    service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(7_000))
        .expect("cleanup");

    // With nothing outstanding the release goes through, once.
    assert_eq!(
        service
            .release_fence(
                PrivacyGeneration::new(2),
                PrivacyGeneration::new(3),
                TimestampMs::new(7_000),
            )
            .expect("a release"),
        FenceRelease::Released
    );
    assert_eq!(
        service
            .release_fence(
                PrivacyGeneration::new(2),
                PrivacyGeneration::new(4),
                TimestampMs::new(7_500),
            )
            .expect("a second release"),
        FenceRelease::NotHeld,
        "a released fence is not released again"
    );
    let status = service.privacy_status().expect("a read");
    assert_eq!(status.current_generation, 3);
    assert!(!status.enabled);
    assert_eq!(service.fenced_at().expect("a read"), None);
}

#[test]
fn a_late_upload_acknowledgement_while_fenced_does_not_enqueue_publication() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");

    // The upload outbox entry is dispatched to the service.
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("dispatched");

    // Privacy mode is enabled: fence is recorded.
    let fenced = privacy(&environment.service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    assert_eq!(fenced.queues, 1);
    let cancelled = privacy(&environment.service)
        .cancel_undispatched(PrivacyGeneration::new(1))
        .expect("the undispatched work is taken back");
    assert_eq!(cancelled.in_flight, 1);

    // Now the in-flight uploads complete while fenced.
    let manifest_id = sealed.descriptor.encrypted_manifest.object_id;
    environment
        .service()
        .note_object_uploaded(
            admitted.sequence,
            archive_id(),
            BackupGeneration::new(1),
            objects[0].object_id(),
            TimestampMs::new(6_000),
        )
        .expect("upload noted");
    let complete = environment
        .service()
        .note_object_uploaded(
            admitted.sequence,
            archive_id(),
            BackupGeneration::new(1),
            manifest_id,
            TimestampMs::new(6_001),
        )
        .expect("manifest upload noted");
    assert!(complete);

    // It was the last object, but because the host was fenced, NO publish entry was enqueued into
    // outbox! The upload attempt that had already left keeps its place: acknowledgements say a
    // service holds the ciphertext and say nothing about whether that transfer ended.
    let outbox = environment.service().outbox().expect("outbox");
    assert!(
        outbox.iter().all(|attempt| attempt.step == Step::Upload),
        "no publish step may be enqueued while fenced: {outbox:?}"
    );
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].status, AttemptStatus::Dispatched);

    // The generation was settled as Cancelled rather than Uploading/Published.
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("read")
        .expect("record");
    assert_eq!(record.production, Production::Cancelled);

    // When the fence is released later, nothing becomes dispatchable.
    environment
        .service()
        .release_fence(
            PrivacyGeneration::new(1),
            PrivacyGeneration::new(2),
            TimestampMs::new(7_000),
        )
        .expect("a release");
    let outbox_after = environment
        .service()
        .outbox()
        .expect("outbox after release");
    assert!(
        outbox_after
            .iter()
            .all(|attempt| attempt.status == AttemptStatus::Dispatched),
        "nothing the fence stopped becomes dispatchable again: {outbox_after:?}"
    );
}

/// KR-REQ-24.28: an upload that finishes after privacy mode stopped it enqueues no publication,
/// and the reconciliation completes.
#[test]
fn an_upload_finishing_after_privacy_mode_stops_does_not_enqueue_publication_and_completes_reconciliation()
 {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");

    // The upload outbox entry is dispatched to the service.
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("dispatched");

    // Privacy mode is enabled: fence is recorded and undispatched work cancelled.
    privacy(&environment.service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    let cancelled = privacy(&environment.service)
        .cancel_undispatched(PrivacyGeneration::new(1))
        .expect("the undispatched work is taken back");
    assert_eq!(cancelled.in_flight, 1);

    // Privacy mode is reconciling because work is in flight.
    {
        let backup = privacy(&environment.service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(!PrivacyMode::reconcile(&subsystems).is_complete());
    }

    // Privacy mode is turned off before the in-flight upload completes, and the fence does not
    // come down: backup production does not resume into a scope this host has not finished
    // clearing, and the upload that left is still unanswered.
    privacy(&environment.service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert!(matches!(
        environment
            .service()
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(7_000),
            )
            .expect("the release is attempted"),
        FenceRelease::Pending { .. }
    ));
    assert_eq!(environment.service().fenced_at().expect("read"), Some(1));

    // The in-flight upload completes now, after privacy mode has stopped.
    let manifest_id = sealed.descriptor.encrypted_manifest.object_id;
    environment
        .service()
        .note_object_uploaded(
            admitted.sequence,
            archive_id(),
            BackupGeneration::new(1),
            objects[0].object_id(),
            TimestampMs::new(6_000),
        )
        .expect("upload noted");
    let complete = environment
        .service()
        .note_object_uploaded(
            admitted.sequence,
            archive_id(),
            BackupGeneration::new(1),
            manifest_id,
            TimestampMs::new(6_001),
        )
        .expect("manifest upload noted");
    assert!(complete);

    // No publish step is enqueued: the generation was cancelled when privacy mode was enabled.
    let outbox = environment.service().outbox().expect("outbox");
    assert!(
        outbox.iter().all(|attempt| attempt.step == Step::Upload),
        "no publish step may be enqueued for a generation cancelled by privacy mode: {outbox:?}"
    );

    // Every object of the generation is at a service, and that is *not* the end of the transfer
    // that carried them. The attempt keeps its place and its obligation, so cleanup is not
    // complete and the fence stays up.
    assert!(
        environment
            .service()
            .obligations()
            .expect("a read")
            .iter()
            .any(|obligation| obligation.kind == ObligationKind::ResolveUpload),
        "the attempt that left is still owed an answer"
    );
    {
        let backup = privacy(&environment.service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(!PrivacyMode::reconcile(&subsystems).is_complete());
    }

    // The executor holding it says the transfer finished. That is evidence about that exact
    // attempt, so it ends with the obligation that named it. The staged ciphertext went before,
    // and nothing else is owed, so cleanup is complete and the fence can come down.
    environment
        .service()
        .note_attempt_accepted(admitted.sequence, TimestampMs::new(6_002))
        .expect("the executor reports its upload finished");
    assert!(
        environment
            .service()
            .obligations()
            .expect("a read")
            .is_empty()
    );
    {
        let backup = privacy(&environment.service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(PrivacyMode::reconcile(&subsystems).is_complete());
    }
    assert_eq!(
        environment
            .service()
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(8_000),
            )
            .expect("a release"),
        FenceRelease::Released
    );

    // No ciphertext of it is left on this host. Its record is, and has to be: the service
    // acknowledged every object before the fence came down, so those bytes are somewhere else.
    // Deleting the record with the production it belonged to would leave this host unable to say
    // that anything of this generation had ever been uploaded.
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("read")
        .expect("the record that accounts for the copy the service holds");
    assert_eq!(record.production, Production::Cancelled);
    assert_eq!(record.remote, Remote::Objects);
    for row in environment
        .service()
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert_eq!(row.local_state, LocalState::Absent);
        assert!(
            row.is_acknowledged(),
            "the acknowledgement survives the cleanup that removed the file"
        );
        assert!(!row.staged_path.exists());
    }
    assert!(
        privacy(environment.service())
            .exported()
            .expect("a list")
            .iter()
            .any(
                |artifact| artifact.kind.starts_with("backup object ciphertext")
                    && !artifact.deletable
            ),
        "privacy mode shows what the service holds rather than deleting the evidence of it, and \
         offers no deletion at a host that has no setup"
    );
}

#[test]
fn a_publication_that_left_before_the_cancellation_survives_a_repeated_upload_acknowledgement() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("the upload is in flight");

    // Both objects arrive, so the publication is enqueued, and it leaves this host.
    let manifest_id = sealed.descriptor.encrypted_manifest.object_id;
    environment
        .service()
        .note_object_uploaded(
            admitted.sequence,
            archive_id(),
            BackupGeneration::new(1),
            objects[0].object_id(),
            TimestampMs::new(6_000),
        )
        .expect("the member is acknowledged");
    assert!(
        environment
            .service()
            .note_object_uploaded(
                admitted.sequence,
                archive_id(),
                BackupGeneration::new(1),
                manifest_id,
                TimestampMs::new(6_001),
            )
            .expect("the manifest is acknowledged")
    );
    environment
        .service()
        .note_attempt_accepted(admitted.sequence, TimestampMs::new(6_002))
        .expect("the executor reports its upload finished");
    let publication = environment.service().outbox().expect("a read");
    assert_eq!(publication.len(), 1);
    assert_eq!(publication[0].step, Step::Publish);
    environment
        .service()
        .note_dispatched(publication[0].sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("the publication is in flight");

    // Privacy mode draws its line while the publication is out there.
    privacy(&environment.service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    let cancelled = privacy(&environment.service)
        .cancel_undispatched(PrivacyGeneration::new(1))
        .expect("the undispatched work is taken back");
    assert_eq!(cancelled.in_flight, 1, "the publication had already left");

    // The service acknowledges an object a second time. That says nothing about the publication,
    // and the entry this host is still owed an answer for stays where it is.
    assert!(
        environment
            .service()
            .note_object_uploaded(
                admitted.sequence,
                archive_id(),
                BackupGeneration::new(1),
                objects[0].object_id(),
                TimestampMs::new(7_000),
            )
            .expect("the repeated acknowledgement is recorded")
    );
    let outbox = environment.service().outbox().expect("a read");
    assert_eq!(
        outbox.len(),
        1,
        "the dispatched publication is not deleted by an upload acknowledgement: {outbox:?}"
    );
    assert_eq!(outbox[0].step, Step::Publish);
    assert_eq!(outbox[0].status, AttemptStatus::Dispatched);

    // And cleanup is not reported complete over it.
    let backup = privacy(&environment.service);
    let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
    assert!(
        !PrivacyMode::reconcile(&subsystems).is_complete(),
        "a publication whose answer is still owed keeps cleanup open"
    );
}

#[test]
fn a_restart_does_not_end_the_wait_over_an_upload_that_left_this_host() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let admitted = service
            .admit(
                &sealed,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");
        service
            .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
            .expect("the upload is in flight");
        privacy(&service)
            .fence(PrivacyGeneration::new(1))
            .expect("the fence goes up");
        privacy(&service)
            .cancel_undispatched(PrivacyGeneration::new(1))
            .expect("the undispatched work is taken back");
        privacy(&service)
            .remove_retained(PrivacyGeneration::new(1))
            .expect("the cleanup pass runs");

        // The fence cannot be released while the attempt that left this host is unanswered: the
        // obligation that names it is still there, and the guarded statement finds it.
        assert_eq!(
            service
                .release_fence(
                    PrivacyGeneration::new(1),
                    PrivacyGeneration::new(2),
                    TimestampMs::new(7_000),
                )
                .expect("the release is attempted"),
            FenceRelease::Pending { obligations: 2 },
            "the unanswered attempt, and the bookkeeping that waits on it"
        );
    }

    // A restart is not evidence about what the service did. The attempt stays, its obligation
    // stays, and cleanup is not complete. Only an answer, or the caller establishing that the
    // transfer stopped, ends it.
    let service = BackupService::open(&state).expect("the service opens again");
    let outcome = service
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    assert_eq!(
        outcome.unanswered,
        vec![(archive_id(), BackupGeneration::new(1))]
    );
    assert!(outcome.outcome_unknown.is_empty());
    assert!(outcome.resumed.is_empty());
    assert_eq!(service.outbox().expect("a read").len(), 1);
    let owed = service.obligations().expect("a read");
    assert_eq!(owed.len(), 2, "the unanswered attempt and its bookkeeping");
    assert!(
        owed.iter()
            .any(|obligation| obligation.kind == ObligationKind::ResolveUpload)
    );
    let record = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the record");
    assert_eq!(record.production, Production::Cancelled);
    {
        let backup = privacy(&service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(!PrivacyMode::reconcile(&subsystems).is_complete());
    }

    // The caller establishes that the transfer stopped without an answer. That is evidence about
    // this attempt, so the attempt and its obligation end together, and cleanup is complete.
    let unanswered = service.outbox().expect("a read");
    assert_eq!(unanswered.len(), 1);
    service
        .note_attempt_stopped(unanswered[0].sequence, TimestampMs::new(8_000))
        .expect("the outcome is recorded");
    assert!(service.outbox().expect("a read").is_empty());
    assert!(service.obligations().expect("a read").is_empty());
    let backup = privacy(&service);
    let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
    assert!(PrivacyMode::reconcile(&subsystems).is_complete());
}

#[test]
fn a_cancelled_generation_whose_publication_left_keeps_its_unanswered_attempt() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let admitted = service
            .admit(
                &sealed,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");
        service
            .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
            .expect("the upload is in flight");
        dispatch_publication(
            &service,
            admitted.sequence,
            BackupGeneration::new(1),
            TimestampMs::new(6_500),
        );
        privacy(&service)
            .fence(PrivacyGeneration::new(1))
            .expect("the fence goes up");
        privacy(&service)
            .cancel_undispatched(PrivacyGeneration::new(1))
            .expect("the undispatched work is taken back");
    }

    // A publication left this host and was never answered. Whether the service holds it is not
    // something this host can say, and neither a cancellation nor a restart makes it say
    // otherwise.
    let service = BackupService::open(&state).expect("the service opens again");
    let outcome = service
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    assert!(outcome.outcome_unknown.is_empty());
    assert_eq!(
        outcome.unanswered,
        vec![(archive_id(), BackupGeneration::new(1))]
    );
    // The outcome is recorded as unknown and the attempt is still there. The two say different
    // things: what the service did is unknown, and this host has not established that the attempt
    // ended. A restart may say the first and never the second.
    assert_eq!(service.outbox().expect("a read").len(), 1);
    let owed = service.obligations().expect("a read");
    assert!(
        owed.iter()
            .any(|obligation| obligation.kind == ObligationKind::ResolvePublication),
        "the publication attempt keeps its own obligation: {owed:?}"
    );
    let record = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the record");
    // Both facts, side by side: production is stopped, and the service acknowledged this
    // generation's ciphertext. Neither one is written over the other.
    assert_eq!(record.production, Production::Cancelled);
    assert_eq!(record.remote, Remote::Objects);
    assert!(
        privacy(&service)
            .exported()
            .expect("a list")
            .iter()
            .any(|artifact| artifact.kind == "backup archive, outcome unknown"),
        "a copy this host cannot account for is shown rather than pretended away"
    );
}

#[test]
fn an_object_acknowledged_after_its_staged_copy_went_arrives_without_ending_its_transfer() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("the upload is in flight");
    environment
        .service()
        .note_object_uploaded(
            admitted.sequence,
            archive_id(),
            BackupGeneration::new(1),
            objects[0].object_id(),
            TimestampMs::new(6_000),
        )
        .expect("the member arrives before privacy mode is enabled");

    // The whole privacy sequence, staged ciphertext and all.
    let mut mode = PrivacyMode::new();
    mode.open_generation(TimestampMs::new(6_500));
    let enabling = {
        let mut backup = privacy(&environment.service);
        let mut subsystems: Vec<&mut dyn PrivacySubsystem> = vec![&mut backup];
        mode.apply(&mut subsystems, TimestampMs::new(6_500))
    };
    assert_eq!(enabling.in_flight(), 1);
    for row in environment
        .service()
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert!(!row.staged_path.exists(), "the ciphertext left this host");
    }

    // The last object of the transfer that was already out there reaches the service. Every object
    // has now arrived, and nothing is published in its place - but the transfer that carried them
    // has not been reported over, so cleanup is not complete either.
    let manifest_id = sealed.descriptor.encrypted_manifest.object_id;
    assert!(
        environment
            .service()
            .note_object_uploaded(
                admitted.sequence,
                archive_id(),
                BackupGeneration::new(1),
                manifest_id,
                TimestampMs::new(7_000),
            )
            .expect("the manifest is acknowledged")
    );
    let outbox = environment.service().outbox().expect("a read");
    assert!(
        outbox.iter().all(|attempt| attempt.step == Step::Upload),
        "nothing is published in place of a cancelled generation's upload: {outbox:?}"
    );
    {
        let backup = privacy(&environment.service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(
            !PrivacyMode::reconcile(&subsystems).is_complete(),
            "a complete set of objects is not evidence that the transfer ended"
        );
    }

    // The executor says that transfer finished, and only then is every transfer over and the
    // cleanup with it.
    environment
        .service()
        .note_attempt_accepted(admitted.sequence, TimestampMs::new(7_100))
        .expect("the executor reports its upload finished");
    assert!(environment.service().outbox().expect("a read").is_empty());
    let backup = privacy(&environment.service);
    let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
    assert!(
        PrivacyMode::reconcile(&subsystems).is_complete(),
        "every transfer has ended, so the cleanup has too"
    );
}

#[test]
fn a_restart_over_an_unanswered_attempt_still_owes_the_ciphertext_this_host_holds() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let staged_paths: Vec<std::path::PathBuf>;
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let admitted = service
            .admit(
                &sealed,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");
        service
            .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
            .expect("the upload is in flight");
        staged_paths = service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .into_iter()
            .map(|row| row.staged_path)
            .collect();

        // Privacy mode fences and cancels, and this host stops before it removes anything.
        privacy(&service)
            .fence(PrivacyGeneration::new(1))
            .expect("the fence goes up");
        privacy(&service)
            .cancel_undispatched(PrivacyGeneration::new(1))
            .expect("the undispatched work is taken back");
    }

    // The restart reads back what the fence wrote down: the staged ciphertext is still here, and
    // the removal obligations say so. The attempt that left this host is still unanswered too.
    let service = BackupService::open(&state).expect("the service opens again");
    let outcome = service
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    assert_eq!(
        outcome.unanswered,
        vec![(archive_id(), BackupGeneration::new(1))]
    );
    assert_eq!(service.outbox().expect("a read").len(), 1);
    for path in &staged_paths {
        assert!(path.exists(), "the ciphertext is still on this host");
    }
    assert!(!service.obligations().expect("a read").is_empty());
    {
        let backup = privacy(&service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(
            !PrivacyMode::reconcile(&subsystems).is_complete(),
            "cleanup is not complete while this host still holds the ciphertext"
        );
    }

    // The removal it owed clears those obligations, and the attempt that left this host keeps its
    // own: removing the local copy says nothing about what the service did with the bytes.
    let removed = privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert!(removed.bytes > 0);
    for path in &staged_paths {
        assert!(!path.exists(), "the ciphertext left this host");
    }
    {
        let owed = service.obligations().expect("a read");
        assert!(
            owed.iter()
                .any(|obligation| obligation.kind == ObligationKind::ResolveUpload),
            "removing the local copy is not evidence about the transfer: {owed:?}"
        );
        let backup = privacy(&service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(!PrivacyMode::reconcile(&subsystems).is_complete());
    }

    // Evidence about that attempt is what ends it, and only then is the cleanup complete.
    let unanswered = service.outbox().expect("a read");
    assert_eq!(unanswered.len(), 1);
    service
        .note_attempt_stopped(unanswered[0].sequence, TimestampMs::new(8_000))
        .expect("the outcome is recorded");
    assert!(service.obligations().expect("a read").is_empty());
    let backup = privacy(&service);
    let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
    assert!(PrivacyMode::reconcile(&subsystems).is_complete());
}

#[test]
fn an_acknowledgement_repeated_after_publication_still_says_the_upload_had_finished() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("the upload is in flight");
    let manifest_id = sealed.descriptor.encrypted_manifest.object_id;
    environment
        .service()
        .note_object_uploaded(
            admitted.sequence,
            archive_id(),
            BackupGeneration::new(1),
            objects[0].object_id(),
            TimestampMs::new(6_000),
        )
        .expect("the member is acknowledged");
    assert!(
        environment
            .service()
            .note_object_uploaded(
                admitted.sequence,
                archive_id(),
                BackupGeneration::new(1),
                manifest_id,
                TimestampMs::new(6_001),
            )
            .expect("the manifest is acknowledged")
    );

    environment
        .service()
        .note_attempt_accepted(admitted.sequence, TimestampMs::new(6_002))
        .expect("the executor reports its upload finished");
    let publication = environment
        .service()
        .outbox()
        .expect("a read")
        .into_iter()
        .find(|attempt| attempt.step == Step::Publish)
        .expect("a publication attempt");
    environment
        .service()
        .note_dispatched(publication.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("the publication is in flight");
    environment
        .service()
        .note_published(
            publication.sequence,
            PrivacyGeneration::INITIAL,
            TimestampMs::new(6_500),
        )
        .expect("the service accepted it");

    // What the answer says is what the objects say, and every object had arrived. A settled
    // generation takes no more transitions, and nothing is enqueued in its place.
    assert!(
        environment
            .service()
            .note_object_uploaded(
                admitted.sequence,
                archive_id(),
                BackupGeneration::new(1),
                objects[0].object_id(),
                TimestampMs::new(7_000),
            )
            .expect("the repeated acknowledgement is recorded")
    );
    assert!(environment.service().outbox().expect("a read").is_empty());
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the record");
    assert_eq!(record.remote, Remote::Published);
}

#[test]
fn a_restart_owes_the_ciphertext_of_cancelled_work_that_never_left_this_host() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let staged_paths: Vec<std::path::PathBuf>;
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        service
            .admit(
                &sealed,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");
        staged_paths = service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .into_iter()
            .map(|row| row.staged_path)
            .collect();

        // Nothing was dispatched, so the cancellation empties the outbox outright. This host then
        // stops before it removes anything.
        privacy(&service)
            .fence(PrivacyGeneration::new(1))
            .expect("the fence goes up");
        let cancelled = privacy(&service)
            .cancel_undispatched(PrivacyGeneration::new(1))
            .expect("the undispatched work is taken back");
        assert_eq!(cancelled.in_flight, 0);
        assert!(service.outbox().expect("a read").is_empty());
    }

    // There is no outbox entry left to say the cleanup is unfinished, and the ciphertext is still
    // here. The restart says so itself rather than reporting a cleanup that did not happen.
    let service = BackupService::open(&state).expect("the service opens again");
    service
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    for path in &staged_paths {
        assert!(path.exists(), "the ciphertext is still on this host");
    }
    assert!(!service.obligations().expect("a read").is_empty());
    {
        let backup = privacy(&service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(!PrivacyMode::reconcile(&subsystems).is_complete());
    }

    // A second restart before the removal still owes it: the obligation is durable, not something
    // the first reconciliation spent.
    drop(service);
    let service = BackupService::open(&state).expect("the service opens a third time");
    service
        .reconcile(TimestampMs::new(8_000))
        .expect("reconciliation");
    assert!(!service.obligations().expect("a read").is_empty());
    let removed = privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert!(removed.bytes > 0);
    let backup = privacy(&service);
    let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
    assert!(PrivacyMode::reconcile(&subsystems).is_complete());
}

#[test]
fn a_late_acknowledgement_does_not_bring_back_a_cleanup_that_is_finished() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let admitted = service
            .admit(
                &sealed,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");
        service
            .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
            .expect("the upload is in flight");
        service
            .note_object_uploaded(
                admitted.sequence,
                archive_id(),
                BackupGeneration::new(1),
                objects[0].object_id(),
                TimestampMs::new(6_000),
            )
            .expect("the member arrives first");

        // The whole privacy sequence, staged ciphertext and all.
        let mut mode = PrivacyMode::new();
        mode.open_generation(TimestampMs::new(6_500));
        {
            let mut backup = privacy(&service);
            let mut subsystems: Vec<&mut dyn PrivacySubsystem> = vec![&mut backup];
            mode.apply(&mut subsystems, TimestampMs::new(6_500));
        }

        // The transfer that had already left finishes afterwards. What the service has is written
        // down; where the ciphertext is does not change, because it is nowhere here.
        let manifest_id = sealed.descriptor.encrypted_manifest.object_id;
        assert!(
            service
                .note_object_uploaded(
                    admitted.sequence,
                    archive_id(),
                    BackupGeneration::new(1),
                    manifest_id,
                    TimestampMs::new(7_000),
                )
                .expect("the manifest is acknowledged")
        );
        for row in service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
        {
            assert_eq!(row.local_state, LocalState::Absent);
            assert!(!row.staged_path.exists());
        }
        // The executor that held it says the transfer ended, which is what finishes the cleanup
        // that named it.
        service
            .note_attempt_accepted(admitted.sequence, TimestampMs::new(7_100))
            .expect("the executor reports its upload finished");
        let backup = privacy(&service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(PrivacyMode::reconcile(&subsystems).is_complete());
    }

    // A restart does not raise a removal this host has already done.
    let service = BackupService::open(&state).expect("the service opens again");
    service
        .reconcile(TimestampMs::new(8_000))
        .expect("reconciliation");
    assert!(
        service.obligations().expect("a read").is_empty(),
        "the cleanup is finished and stays finished"
    );
    let backup = privacy(&service);
    let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
    assert!(PrivacyMode::reconcile(&subsystems).is_complete());
}

#[test]
fn a_restart_owes_the_ciphertext_of_a_published_archive_the_fence_had_not_reached() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let staged_paths: Vec<std::path::PathBuf>;
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let admitted = service
            .admit(
                &sealed,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");
        service
            .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
            .expect("the upload is in flight");
        let publication = dispatch_publication(
            &service,
            admitted.sequence,
            BackupGeneration::new(1),
            TimestampMs::new(6_000),
        );
        service
            .note_published(
                publication,
                PrivacyGeneration::INITIAL,
                TimestampMs::new(6_500),
            )
            .expect("the service accepted it");
        staged_paths = service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .into_iter()
            .map(|row| row.staged_path)
            .collect();

        // Privacy mode fences and cancels, and this host stops before it removes anything. The
        // published generation has nothing left in its outbox, so nothing there says its staged
        // copies are still here.
        privacy(&service)
            .fence(PrivacyGeneration::new(1))
            .expect("the fence goes up");
        privacy(&service)
            .cancel_undispatched(PrivacyGeneration::new(1))
            .expect("the undispatched work is taken back");
    }

    // While the fence is recorded, every staged copy is a removal privacy mode asked for. A
    // published archive's ciphertext is as much on this host as a cancelled one's.
    let service = BackupService::open(&state).expect("the service opens again");
    service
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    for path in &staged_paths {
        assert!(path.exists(), "the ciphertext is still on this host");
    }
    assert!(!service.obligations().expect("a read").is_empty());
    {
        let backup = privacy(&service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(!PrivacyMode::reconcile(&subsystems).is_complete());
    }

    let removed = privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert!(removed.bytes > 0);
    assert_eq!(
        removed.records, 0,
        "a published archive keeps its record as a retained artifact, so no row was removed"
    );
    for path in &staged_paths {
        assert!(!path.exists(), "the ciphertext left this host");
    }
    {
        let backup = privacy(&service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(PrivacyMode::reconcile(&subsystems).is_complete());
    }

    // A second pass has nothing to remove and says so, and the record of what left this host stays.
    let again = privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert_eq!(again.bytes, 0);
    assert_eq!(again.records, 0);
    let kept = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("a published archive is shown rather than pretended away");
    assert_eq!(kept.remote, Remote::Published);
}

// ---------------------------------------------------------------------------------------------
// Durable cleanup obligations: what a fence writes down, and what ends one.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_fence_writes_down_every_target_it_implies_and_a_repeat_adds_nothing() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one"), stage(2, "b.cbor", b"two")];
    let sealed = producer.seal(1, &objects);
    environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");

    let fenced = privacy(&environment.service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    assert_eq!(fenced.queues, 1);
    let owed = environment.service().obligations().expect("a read");
    // Three staged copies, one queued entry, one generation's bookkeeping, one staging walk.
    assert_eq!(
        owed.iter()
            .filter(|obligation| obligation.kind == ObligationKind::UnlinkObject)
            .count(),
        3
    );
    assert_eq!(
        owed.iter()
            .filter(|obligation| obligation.kind == ObligationKind::CancelEntry)
            .count(),
        1
    );
    assert_eq!(
        owed.iter()
            .filter(|obligation| obligation.kind == ObligationKind::FinishGeneration)
            .count(),
        1
    );
    assert_eq!(
        owed.iter()
            .filter(|obligation| obligation.kind == ObligationKind::ScanStaging)
            .count(),
        1
    );
    assert!(
        owed.iter()
            .all(|obligation| obligation.privacy_generation == 1)
    );

    // Every obligation names its own target, and each staged copy carries the path to remove.
    for obligation in owed
        .iter()
        .filter(|obligation| obligation.kind == ObligationKind::UnlinkObject)
    {
        assert!(obligation.staged_path.is_some());
        assert!(obligation.object_id.is_some());
        assert_eq!(obligation.archive_id, Some(archive_id()));
    }

    // Asking for the same generation again reads the request back. It does not write a second
    // scope, and it does not recreate cleanup that has already been done.
    let again = privacy(&environment.service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    assert_eq!(again.queues, 1);
    assert_eq!(environment.service().obligations().expect("a read"), owed);
}

#[test]
fn a_repeated_request_after_cleanup_finished_does_not_recreate_it() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    environment
        .service()
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");

    let mut mode = PrivacyMode::new();
    mode.open_generation(TimestampMs::new(6_000));
    {
        let mut backup = privacy(&environment.service);
        let mut subsystems: Vec<&mut dyn PrivacySubsystem> = vec![&mut backup];
        mode.apply(&mut subsystems, TimestampMs::new(6_000));
    }
    assert!(
        environment
            .service()
            .obligations()
            .expect("a read")
            .is_empty()
    );

    // The same request arriving again finds its record applied. Recreating the scope would put
    // back removals whose targets are already gone, which no retry could ever discharge.
    let repeated = privacy(&environment.service)
        .fence(mode.generation())
        .expect("the fence goes up");
    assert_eq!(repeated.queues, 1);
    assert!(
        environment
            .service()
            .obligations()
            .expect("a read")
            .is_empty()
    );
}

#[cfg(unix)]
#[test]
fn a_staged_copy_this_host_cannot_remove_keeps_its_own_obligation_until_it_can() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let service = BackupService::open(&state).expect("a backup service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    let staged: Vec<std::path::PathBuf> = service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .into_iter()
        .map(|row| row.staged_path)
        .collect();
    privacy(&service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    privacy(&service)
        .cancel_undispatched(PrivacyGeneration::new(1))
        .expect("the undispatched work is taken back");

    // The directory that holds the ciphertext is made unwritable, so every unlink fails.
    let directory = staged[0]
        .parent()
        .expect("a staging directory")
        .to_path_buf();
    set_directory_writable(&directory, false);
    let removed = privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert_eq!(removed.bytes, 0);
    let owed = service.obligations().expect("a read");
    let failed: Vec<&_> = owed
        .iter()
        .filter(|obligation| obligation.kind == ObligationKind::UnlinkObject)
        .collect();
    assert_eq!(failed.len(), staged.len());
    for obligation in &failed {
        assert!(obligation.attempt_count >= 1);
        assert!(
            obligation.last_error.is_some(),
            "the reason is recorded beside the obligation, never instead of it"
        );
    }
    assert!(!PrivacyMode::reconcile(&[&privacy(&service) as &dyn PrivacySubsystem]).is_complete());
    assert_eq!(
        service
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(7_000),
            )
            .expect("the release is attempted"),
        FenceRelease::Pending {
            obligations: owed.len() as u64
        }
    );

    // A second attempt while the fault holds finds the same targets, not new ones.
    privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    let again = service.obligations().expect("a read");
    assert_eq!(again.len(), owed.len());
    for obligation in &failed {
        assert!(
            again
                .iter()
                .any(|later| later.id == obligation.id
                    && later.attempt_count > obligation.attempt_count),
            "the same row, tried again"
        );
    }

    // A restart does not recreate them either: the rows are the account, not the process.
    drop(service);
    let service = BackupService::open(&state).expect("the service opens again");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");
    assert_eq!(service.obligations().expect("a read").len(), again.len());

    // Access comes back, and their own success is what ends them.
    set_directory_writable(&directory, true);
    let removed = privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert!(removed.bytes > 0);
    for path in &staged {
        assert!(!path.exists());
    }
    assert!(service.obligations().expect("a read").is_empty());
    assert!(PrivacyMode::reconcile(&[&privacy(&service) as &dyn PrivacySubsystem]).is_complete());
    assert_eq!(
        service
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(8_000),
            )
            .expect("a release"),
        FenceRelease::Released
    );
}

#[cfg(unix)]
#[test]
fn a_store_that_stops_accepting_writes_mid_cleanup_keeps_the_obligation_for_the_file_that_went() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let service = BackupService::open(&state).expect("a backup service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    let staged: Vec<std::path::PathBuf> = service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .into_iter()
        .map(|row| row.staged_path)
        .collect();
    privacy(&service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    privacy(&service)
        .cancel_undispatched(PrivacyGeneration::new(1))
        .expect("the undispatched work is taken back");

    // The first pass gets past the staging walk and fails at the removals, so what is left owed
    // is a removal rather than the walk in front of it.
    let directory = staged[0]
        .parent()
        .expect("a staging directory")
        .to_path_buf();
    set_directory_writable(&directory, false);
    privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    set_directory_writable(&directory, true);
    let owed = service.obligations().expect("a read");
    assert!(
        owed.iter()
            .all(|obligation| obligation.kind != ObligationKind::ScanStaging),
        "the walk is done: {owed:?}"
    );
    assert!(
        owed.iter()
            .any(|obligation| obligation.kind == ObligationKind::UnlinkObject)
    );

    // The removal now happens and the store will not take the discharge. The effect is on the
    // disk; the record of it is not, and the obligation is what survives that gap.
    for path in &staged {
        std::fs::remove_file(path).expect("the file goes before the store is asked");
    }
    service.set_query_only(true).expect("query_only pragma");
    let refused = privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect_err("a store that refuses writes refuses the pass");
    assert!(
        refused.reason().contains("could not be removed"),
        "{refused}"
    );
    let owed = service.obligations().expect("a read");
    assert!(
        owed.iter()
            .any(|obligation| obligation.kind == ObligationKind::UnlinkObject),
        "the removal is still owed although the file has gone: {owed:?}"
    );
    assert!(!PrivacyMode::reconcile(&[&privacy(&service) as &dyn PrivacySubsystem]).is_complete());

    // With write access back, a file that is already gone is exactly what the retry expects.
    service.set_query_only(false).expect("query_only pragma");
    privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    for path in &staged {
        assert!(!path.exists());
    }
    assert!(service.obligations().expect("a read").is_empty());
    assert!(PrivacyMode::reconcile(&[&privacy(&service) as &dyn PrivacySubsystem]).is_complete());
}

/// Section 24: a staged copy's removal is reported only once the directory that named it is
/// flushed. On Windows that flush opens the directory through a handle that may add to it, so while
/// a handle that shares no writing holds the directory, the names go and their flush is refused:
/// every removal stays owed, with its reason beside it, until an attempt whose flush succeeds.
#[cfg(windows)]
#[test]
fn a_removal_whose_directory_cannot_be_flushed_keeps_its_obligation_until_it_can() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let service = BackupService::open(&state).expect("a backup service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted, its staged names flushed");
    let staged: Vec<std::path::PathBuf> = service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .into_iter()
        .map(|row| row.staged_path)
        .collect();
    privacy(&service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    privacy(&service)
        .cancel_undispatched(PrivacyGeneration::new(1))
        .expect("the undispatched work is taken back");

    let directory = staged[0]
        .parent()
        .expect("a staging directory")
        .to_path_buf();
    let held = hold_without_shared_writing(&directory);
    let removed = privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert_eq!(
        removed.bytes, 0,
        "no removal is reported while its flush is refused"
    );
    for path in &staged {
        assert!(
            !path.exists(),
            "the name went; its flush is what was refused"
        );
    }
    let owed = service.obligations().expect("a read");
    let failed: Vec<&_> = owed
        .iter()
        .filter(|obligation| obligation.kind == ObligationKind::UnlinkObject)
        .collect();
    assert_eq!(failed.len(), staged.len(), "{owed:?}");
    for obligation in &failed {
        assert!(obligation.attempt_count >= 1);
        assert!(
            obligation.last_error.is_some(),
            "the reason is recorded beside the obligation, never instead of it"
        );
    }
    assert!(!PrivacyMode::reconcile(&[&privacy(&service) as &dyn PrivacySubsystem]).is_complete());

    // With the directory free again, a name that is already gone is what the retry expects, and
    // the flush it makes is what ends each obligation.
    drop(held);
    privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert!(service.obligations().expect("a read").is_empty());
    assert!(PrivacyMode::reconcile(&[&privacy(&service) as &dyn PrivacySubsystem]).is_complete());
}

/// Section 24: staged ciphertext is flushed into its directory, and each directory up to the
/// staging root into the one above it, before any row names it. On Windows each flush opens its
/// directory through a handle that may add to it, the generation's own for a file's name and the
/// staging root for a directory's, so while either is held by a handle that shares no writing the
/// admission is refused and no row names what was written. The ciphertext left behind is what a
/// crash between the file and the row leaves, which the staging walk exists to remove.
#[cfg(windows)]
#[test]
fn a_staged_write_whose_directory_cannot_be_flushed_is_not_admitted() {
    let environment = Environment::open();
    let service = environment.service();
    let producer = Producer::generate();
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let staging = service.staging_root();
    // Generation 1's objects are staged in a directory named after the archive and the generation,
    // made here so that a handle can hold it before the admission writes into it.
    let own = staging.join(format!("{}-1", archive_id()));
    std::fs::create_dir_all(&own).expect("the generation's staging directory");

    for (generation, held) in [(1, own.as_path()), (2, staging.as_path())] {
        let holding = hold_without_shared_writing(held);
        let refused = service.admit(
            &producer.seal(generation, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        );
        drop(holding);
        assert!(
            refused.is_err(),
            "generation {generation} is admitted while {} cannot be flushed",
            held.display()
        );
        assert!(
            service
                .objects(archive_id(), BackupGeneration::new(generation))
                .expect("a read")
                .is_empty(),
            "no row names what generation {generation} wrote"
        );
    }

    let admitted = service
        .admit(
            &producer.seal(3, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(6_000),
        )
        .expect("with nothing holding its directories, a generation is admitted");
    assert_eq!(
        admitted.staged_objects, 2,
        "one member and the encrypted manifest"
    );
}

#[test]
fn ciphertext_no_row_names_keeps_cleanup_pending_until_the_walk_finds_and_removes_it() {
    let environment = Environment::open();
    let environment = environment;
    let stray = environment
        .service()
        .staging_root()
        .join("11111111-1")
        .join("orphan.krb");
    std::fs::create_dir_all(stray.parent().expect("a directory")).expect("the directory");
    std::fs::write(&stray, b"ciphertext a stop left behind").expect("the stray file");

    privacy(&environment.service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    // Nothing is registered, so nothing but the walk is owed until the walk has run.
    let owed = environment.service().obligations().expect("a read");
    assert_eq!(owed.len(), 1);
    assert_eq!(owed[0].kind, ObligationKind::ScanStaging);

    environment
        .service()
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(6_000))
        .expect("the walk runs");
    assert!(!stray.exists(), "the file the walk found is gone");
    assert!(
        environment
            .service()
            .obligations()
            .expect("a read")
            .is_empty()
    );
    assert!(
        PrivacyMode::reconcile(&[&privacy(&environment.service) as &dyn PrivacySubsystem])
            .is_complete()
    );
}

#[test]
fn a_late_acknowledgement_ends_only_its_own_attempt_and_puts_no_file_back() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one"), stage(2, "b.cbor", b"two")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect("the upload is in flight");
    // One member is acknowledged before the fence goes up.
    environment
        .service()
        .note_object_uploaded(
            admitted.sequence,
            archive_id(),
            BackupGeneration::new(1),
            objects[0].object_id(),
            TimestampMs::new(5_500),
        )
        .expect("the member is acknowledged");

    privacy(&environment.service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    privacy(&environment.service)
        .cancel_undispatched(PrivacyGeneration::new(1))
        .expect("the undispatched work is taken back");
    let removed = privacy(&environment.service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert!(removed.bytes > 0);
    for row in environment
        .service()
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert_eq!(row.local_state, LocalState::Absent);
    }

    // The rest of the upload arrives afterwards. No publication is enqueued, and no object is
    // described as staged here again; the attempt stays where it is until its own executor
    // reports it, which is what ends it and the cleanup that names it.
    acknowledge_every_object(
        environment.service(),
        admitted.sequence,
        BackupGeneration::new(1),
        TimestampMs::new(6_000),
    );
    assert!(
        environment
            .service()
            .outbox()
            .expect("a read")
            .iter()
            .all(|attempt| attempt.step == Step::Upload
                && attempt.status == AttemptStatus::Dispatched)
    );
    assert!(
        !PrivacyMode::reconcile(&[&privacy(&environment.service) as &dyn PrivacySubsystem])
            .is_complete()
    );
    environment
        .service()
        .note_attempt_accepted(admitted.sequence, TimestampMs::new(6_100))
        .expect("the executor reports its upload finished");
    assert!(environment.service().outbox().expect("a read").is_empty());
    for row in environment
        .service()
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert_eq!(
            row.local_state,
            LocalState::Absent,
            "an acknowledgement does not put a file back"
        );
    }
    assert!(
        environment
            .service()
            .obligations()
            .expect("a read")
            .is_empty()
    );
    assert!(
        PrivacyMode::reconcile(&[&privacy(&environment.service) as &dyn PrivacySubsystem])
            .is_complete()
    );
}

#[cfg(unix)]
#[test]
fn a_second_fence_is_not_released_by_the_first_ones_cleanup() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let service = BackupService::open(&state).expect("a backup service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    let staged: Vec<std::path::PathBuf> = service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .into_iter()
        .map(|row| row.staged_path)
        .collect();
    let directory = staged[0]
        .parent()
        .expect("a staging directory")
        .to_path_buf();

    // The first fence leaves work behind, because nothing can be removed.
    privacy(&service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    privacy(&service)
        .cancel_undispatched(PrivacyGeneration::new(1))
        .expect("the undispatched work is taken back");
    set_directory_writable(&directory, false);
    privacy(&service)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("the cleanup pass runs");
    assert!(!service.obligations().expect("a read").is_empty());

    // A second request arrives over the top of it.
    privacy(&service)
        .fence(PrivacyGeneration::new(5))
        .expect("the fence goes up");
    let status = service.privacy_status().expect("a read");
    assert_eq!(status.current_generation, 5);
    assert_eq!(status.unreleased_fence, Some(1), "the older fence stands");

    // Cleanup of the older fence cannot release the newer one, and a release aimed at the older
    // one does not move the generation in force backwards.
    set_directory_writable(&directory, true);
    privacy(&service)
        .remove_retained(PrivacyGeneration::new(5))
        .expect("the cleanup pass runs");
    assert_eq!(
        service
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(6),
                TimestampMs::new(8_000),
            )
            .expect("a release"),
        FenceRelease::Released
    );
    assert_eq!(
        service.fenced_at().expect("a read"),
        Some(5),
        "the newer fence is untouched by the older one's release"
    );
    let status = service.privacy_status().expect("a read");
    assert!(status.enabled);
    assert_eq!(status.current_generation, 6);
    assert!(
        service
            .release_fence(
                PrivacyGeneration::new(5),
                PrivacyGeneration::new(4),
                TimestampMs::new(8_500),
            )
            .is_err(),
        "the generation in force never moves backwards"
    );
}

#[test]
fn direct_sql_cannot_release_a_fence_that_still_has_cleanup_outstanding() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        privacy(&service)
            .fence(PrivacyGeneration::new(1))
            .expect("the fence goes up");
        assert!(!service.obligations().expect("a read").is_empty());
    }

    // The rule lives in the database, not in the calling code. A writer that went round the store
    // still cannot say a fence with cleanup outstanding is released, or delete it instead.
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    let released = connection.execute(
        "UPDATE privacy_fences SET released_at_ms = 1 WHERE privacy_generation = 1",
        [],
    );
    assert!(released.is_err(), "{released:?}");
    let deleted = connection.execute(
        "DELETE FROM privacy_fences WHERE privacy_generation = 1",
        [],
    );
    assert!(deleted.is_err(), "{deleted:?}");

    // Nor by replacing the row, which is a delete and an insert wearing one statement.
    let replaced = connection.execute(
        "INSERT OR REPLACE INTO privacy_fences (privacy_generation, raised_at_ms, released_at_ms)
         VALUES (1, 1, 2)",
        [],
    );
    assert!(replaced.is_err(), "{replaced:?}");

    // Nor by moving the fence away from what it owes, or the cleanup away from its fence.
    let moved = connection.execute(
        "UPDATE privacy_fences SET privacy_generation = 7 WHERE privacy_generation = 1",
        [],
    );
    assert!(moved.is_err(), "{moved:?}");
    let reassigned = connection.execute(
        "UPDATE privacy_obligations SET privacy_generation = 7 WHERE privacy_generation = 1",
        [],
    );
    assert!(reassigned.is_err(), "{reassigned:?}");

    // And a released fence takes no new cleanup: an obligation written against one would be work
    // nothing would ever look at again.
    connection
        .execute("DELETE FROM privacy_obligations", [])
        .expect("the obligations are cleared for this check");
    connection
        .execute(
            "UPDATE privacy_fences SET released_at_ms = 1 WHERE privacy_generation = 1",
            [],
        )
        .expect("the fence releases once nothing is owed");
    let late = connection.execute(
        "INSERT INTO privacy_obligations
             (privacy_generation, kind, target_key, recorded_at_ms, attempt_count)
         VALUES (1, 'scan_staging', 'staging', 1, 0)",
        [],
    );
    assert!(late.is_err(), "{late:?}");

    // An obligation against a generation this host never accepted a request for is refused too.
    let rootless = connection.execute(
        "INSERT INTO privacy_obligations
             (privacy_generation, kind, target_key, recorded_at_ms, attempt_count)
         VALUES (99, 'scan_staging', 'staging', 1, 0)",
        [],
    );
    assert!(rootless.is_err(), "{rootless:?}");
}

#[test]
fn a_discharge_reads_the_kind_of_the_row_it_ends_rather_than_the_caller_s_copy() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let mut store = BackupStore::open(&state).expect("a backup store");
    store
        .accept_privacy_request(1, TimestampMs::new(6_000))
        .expect("the request is accepted");
    let owed = store.obligations().expect("a read");
    assert_eq!(owed.len(), 1);
    assert_eq!(owed[0].kind, ObligationKind::ActivateFence);

    // The caller holds a copy of the row and may change it. Relabelling that copy and handing it
    // to a discharge handler must not end the row it names: the database is the authority, and an
    // activation this host never performed is not a removal it did.
    let mut forged = owed[0].clone();
    forged.kind = ObligationKind::UnlinkObject;
    forged.staged_path = Some(state.join("backup").join("nothing.krb"));
    let refused = store.note_object_unlinked(&forged);
    assert!(refused.is_err(), "{refused:?}");

    forged.kind = ObligationKind::ScanStaging;
    let refused = store.record_staging_scan(&forged, &[], TimestampMs::new(6_500));
    assert!(refused.is_err(), "{refused:?}");

    forged.kind = ObligationKind::FinishGeneration;
    forged.archive_id = Some(archive_id());
    forged.backup_generation = Some(BackupGeneration::new(1));
    let refused = store.finish_generation(&forged);
    assert!(refused.is_err(), "{refused:?}");

    let still_owed = store.obligations().expect("a read");
    assert_eq!(
        still_owed, owed,
        "the activation this host never performed is still owed, unchanged"
    );
}

#[test]
fn direct_sql_cannot_put_an_attempt_back_in_hand_or_unsay_what_a_service_holds() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let admitted = service
            .admit(
                &sealed,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");
        service
            .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(6_500))
            .expect("the upload is in flight");
        service
            .note_object_uploaded(
                admitted.sequence,
                archive_id(),
                BackupGeneration::new(1),
                objects[0].object_id(),
                TimestampMs::new(6_000),
            )
            .expect("the member is acknowledged");
        admitted
    };

    // These rules live in the database, not in the calling code. An attempt that left this host
    // cannot be relabelled as one that never went, nor moved onto other work, nor given a
    // different executor after the fact.
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    for statement in [
        "UPDATE outbox SET status = 'queued' WHERE sequence = ?1",
        "UPDATE outbox SET step = 'publish' WHERE sequence = ?1",
        "UPDATE outbox SET backup_generation = 9 WHERE sequence = ?1",
        "UPDATE outbox SET privacy_generation = 9 WHERE sequence = ?1",
        "UPDATE outbox SET executor = 'somebody else' WHERE sequence = ?1",
        "UPDATE outbox SET sequence = 99 WHERE sequence = ?1",
        "UPDATE outbox SET status = 'terminal', outcome = 'cancelled', settled_at_ms = 1
          WHERE sequence = ?1",
    ] {
        let refused = connection.execute(statement, rusqlite::params![admitted.sequence as i64]);
        assert!(refused.is_err(), "{statement} was permitted: {refused:?}");
    }

    // Nor can an attempt be answered on evidence that is not about it: an upload does not end as
    // accepted while an object of its generation has still to arrive, and a publication does not
    // before this host has written down that a service holds the archive. That holds for a row
    // written from nothing as much as for one already there.
    let unarrived = connection.execute(
        "UPDATE outbox SET status = 'terminal', outcome = 'accepted', settled_at_ms = 1
          WHERE sequence = ?1",
        rusqlite::params![admitted.sequence as i64],
    );
    assert!(unarrived.is_err(), "{unarrived:?}");
    for step in ["upload", "publish"] {
        let written = connection.execute(
            "INSERT OR REPLACE INTO outbox
                 (archive_id, backup_generation, step, privacy_generation, status, outcome,
                  executor, enqueued_at_ms, dispatched_at_ms, settled_at_ms)
             SELECT archive_id, backup_generation, ?1, privacy_generation, 'terminal', 'accepted',
                    'a transport', 1, 1, 1
               FROM outbox WHERE sequence = ?2",
            rusqlite::params![step, admitted.sequence as i64],
        );
        assert!(
            written.is_err(),
            "a {step} was written accepted: {written:?}"
        );
    }

    // Nor by replacing the row, which is a delete and an insert wearing one statement.
    let replaced = connection.execute(
        "INSERT OR REPLACE INTO outbox
             (sequence, archive_id, backup_generation, step, privacy_generation, status, outcome,
              executor, enqueued_at_ms)
         SELECT sequence, archive_id, backup_generation, step, privacy_generation, 'queued', NULL,
                NULL, enqueued_at_ms
           FROM outbox WHERE sequence = ?1",
        rusqlite::params![admitted.sequence as i64],
    );
    assert!(replaced.is_err(), "{replaced:?}");

    // Nor by leaving the identity out and colliding through the index that admits one publication
    // per generation, which is the other unique key a replacement can delete a row through.
    connection
        .execute(
            "INSERT INTO outbox
                 (archive_id, backup_generation, step, privacy_generation, status, outcome,
                  executor, enqueued_at_ms, dispatched_at_ms)
             SELECT archive_id, backup_generation, 'publish', privacy_generation, 'dispatched',
                    NULL, 'a transport', 1, 1
               FROM outbox WHERE sequence = ?1",
            rusqlite::params![admitted.sequence as i64],
        )
        .expect("a publication attempt is recorded");
    // Nor does a publication end as accepted before this host has written down that a service
    // holds the archive, so an answer cannot be recorded without the artifact it is evidence of.
    let unheld = connection.execute(
        "UPDATE outbox SET status = 'terminal', outcome = 'accepted', settled_at_ms = 1
          WHERE step = 'publish'",
        [],
    );
    assert!(unheld.is_err(), "{unheld:?}");
    let through_index = connection.execute(
        "INSERT OR REPLACE INTO outbox
             (archive_id, backup_generation, step, privacy_generation, status, outcome, executor,
              enqueued_at_ms)
         SELECT archive_id, backup_generation, 'publish', privacy_generation, 'queued', NULL, NULL,
                enqueued_at_ms
           FROM outbox WHERE step = 'publish'",
        [],
    );
    assert!(through_index.is_err(), "{through_index:?}");
    let publications: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM outbox WHERE step = 'publish' AND status = 'dispatched'",
            [],
            |row| row.get(0),
        )
        .expect("a read");
    assert_eq!(publications, 1, "the publication that left is still there");

    // An attempt this host is still owed an answer for is not deleted, nor is the cleanup that
    // names it discharged: either would leave a fence able to report a cleanup finished over a
    // transfer nobody had followed.
    let deleted = connection.execute(
        "DELETE FROM outbox WHERE sequence = ?1",
        rusqlite::params![admitted.sequence as i64],
    );
    assert!(deleted.is_err(), "{deleted:?}");

    // Nor can an acknowledgement be withdrawn, nor a removed staged copy be recorded as present
    // again: both are facts this host has already acted on.
    let withdrawn = connection.execute("UPDATE objects SET acknowledged_bytes = 0", []);
    assert!(withdrawn.is_err(), "{withdrawn:?}");
    connection
        .execute("UPDATE objects SET local_state = 'absent'", [])
        .expect("a removal is recorded");
    let returned = connection.execute("UPDATE objects SET local_state = 'present'", []);
    assert!(returned.is_err(), "{returned:?}");

    // Nor by replacing an object row or a generation row, which resets every one of those facts
    // at once.
    let object_replaced = connection.execute(
        "INSERT OR REPLACE INTO objects
             (archive_id, backup_generation, object_id, encrypted_hash, encrypted_len, staged_path,
              local_state, acknowledged_bytes)
         SELECT archive_id, backup_generation, object_id, encrypted_hash, encrypted_len,
                staged_path, 'present', 0
           FROM objects",
        [],
    );
    assert!(object_replaced.is_err(), "{object_replaced:?}");
    connection
        .execute(
            "UPDATE generations SET production = 'cancelled', settled_at_ms = 1, detail = 'x'",
            [],
        )
        .expect("production ends");
    let generation_replaced = connection.execute(
        "INSERT OR REPLACE INTO generations
             (archive_id, backup_generation, production, remote, writer_key_id, privacy_generation,
              descriptor, created_at_ms, settled_at_ms, detail)
         SELECT archive_id, backup_generation, 'producing', 'none', writer_key_id,
                privacy_generation, descriptor, created_at_ms, NULL, NULL
           FROM generations",
        [],
    );
    assert!(generation_replaced.is_err(), "{generation_replaced:?}");

    // And the privacy generation in force never moves backwards.
    let backwards = connection.execute(
        "UPDATE privacy_state SET current_generation = current_generation - 1 WHERE id = 0",
        [],
    );
    assert!(backwards.is_err(), "{backwards:?}");
}

#[test]
fn direct_sql_cannot_end_a_transfer_by_stopping_forgetting_or_discharging_it() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let admitted = {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let admitted = service
            .admit(
                &producer.seal(1, &objects),
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");
        service
            .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
            .expect("the upload is in flight");
        // The fence writes down one resolution for that exact attempt, which is what a cleanup
        // has to discharge before it can report itself finished.
        privacy(&service)
            .fence(PrivacyGeneration::new(1))
            .expect("the fence goes up");
        privacy(&service)
            .cancel_undispatched(PrivacyGeneration::new(1))
            .expect("the undispatched work is taken back");
        privacy(&service)
            .remove_retained(PrivacyGeneration::new(1))
            .expect("the cleanup pass runs");
        assert!(
            service
                .obligations()
                .expect("a read")
                .iter()
                .any(|obligation| obligation.entry_sequence == Some(admitted.sequence)),
            "the attempt that left has its own resolution"
        );
        admitted
    };
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");

    // Nothing of this generation has been acknowledged, so what a service may hold of it is still
    // nothing. An attempt cannot end as stopped from there: the call that ends one that way writes
    // the uncertainty down in the same transaction, and a writer going round the store that did
    // not would leave a generation whose copies nobody accounts for.
    let unwritten = connection.execute(
        "UPDATE outbox SET status = 'terminal', outcome = 'stopped', settled_at_ms = 1
          WHERE archive_id = ?1 AND backup_generation = 1",
        rusqlite::params![archive_id().get().as_bytes().as_slice()],
    );
    assert!(unwritten.is_err(), "{unwritten:?}");

    // Nor from nothing. A stopped attempt written straight into the outbox says the same thing
    // about the same generation, and it is refused on the same evidence.
    let from_nothing = connection.execute(
        "INSERT INTO outbox
             (archive_id, backup_generation, step, privacy_generation, status, outcome, executor,
              enqueued_at_ms, dispatched_at_ms, settled_at_ms)
         SELECT archive_id, backup_generation, 'upload', privacy_generation, 'terminal', 'stopped',
                'a transport', 1, 1, 1
           FROM generations
          WHERE archive_id = ?1 AND backup_generation = 1 AND remote = 'none'",
        rusqlite::params![archive_id().get().as_bytes().as_slice()],
    );
    assert!(from_nothing.is_err(), "{from_nothing:?}");

    // Nor is the attempt forgotten, nor the cleanup that names it discharged. Either would let a
    // fence report a cleanup finished over a transfer nobody had followed.
    let deleted = connection.execute(
        "DELETE FROM outbox WHERE sequence = ?1",
        rusqlite::params![admitted.sequence as i64],
    );
    assert!(deleted.is_err(), "{deleted:?}");
    let discharged = connection.execute(
        "DELETE FROM privacy_obligations WHERE entry_sequence = ?1",
        rusqlite::params![admitted.sequence as i64],
    );
    assert!(discharged.is_err(), "{discharged:?}");

    // Nor is it rewritten into cleanup for something else, which is the same discharge wearing an
    // update, nor written over by an insert carrying its identity.
    let rewritten = connection.execute(
        "UPDATE privacy_obligations SET kind = 'finish_generation', entry_sequence = NULL
          WHERE entry_sequence = ?1",
        rusqlite::params![admitted.sequence as i64],
    );
    assert!(rewritten.is_err(), "{rewritten:?}");
    // Nor is the moment it was written down moved, which is the same row wearing a later date.
    let redated = connection.execute(
        "UPDATE privacy_obligations SET recorded_at_ms = recorded_at_ms + 1
          WHERE entry_sequence = ?1",
        rusqlite::params![admitted.sequence as i64],
    );
    assert!(redated.is_err(), "{redated:?}");

    // Nor is it written over by an insert carrying its identity. The target below is one nothing
    // owes, so its own identity is the only thing this statement collides on.
    let written_over = connection.execute(
        "INSERT OR REPLACE INTO privacy_obligations
             (id, privacy_generation, kind, target_key, archive_id, backup_generation,
              recorded_at_ms, attempt_count)
         SELECT id, privacy_generation, 'finish_generation',
                'generation:' || hex(archive_id) || ':' || (backup_generation + 1),
                archive_id, backup_generation + 1, recorded_at_ms, attempt_count
           FROM privacy_obligations WHERE entry_sequence = ?1",
        rusqlite::params![admitted.sequence as i64],
    );
    assert!(written_over.is_err(), "{written_over:?}");

    // Nor by leaving the identity out and colliding through the key that admits one obligation per
    // target, which is the other unique key a replacement can delete a row through. The delete
    // inside such a statement is the one refused above, wearing an insert: it takes the resolution
    // this host owes for an attempt still in flight, and it does it without ever running a delete
    // the rules can see.
    let through_the_target = connection.execute(
        "INSERT OR REPLACE INTO privacy_obligations
             (privacy_generation, kind, target_key, archive_id, backup_generation, object_id,
              staged_path, entry_sequence, recorded_at_ms, attempt_count)
         SELECT privacy_generation, kind, target_key, archive_id, backup_generation, object_id,
                staged_path, entry_sequence, recorded_at_ms, 0
           FROM privacy_obligations WHERE entry_sequence = ?1",
        rusqlite::params![admitted.sequence as i64],
    );
    assert!(through_the_target.is_err(), "{through_the_target:?}");
    let still_owed: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM privacy_obligations WHERE entry_sequence = ?1",
            rusqlite::params![admitted.sequence as i64],
            |row| row.get(0),
        )
        .expect("a read");
    assert_eq!(
        still_owed, 1,
        "the resolution for that attempt is still owed"
    );
    drop(connection);

    // The call that ends it writes both facts, so it is not refused, and the cleanup it named goes
    // with it.
    let service = BackupService::open(&state).expect("the service opens again");
    service
        .reconcile(TimestampMs::new(6_000))
        .expect("reconciliation");
    service
        .note_attempt_stopped(admitted.sequence, TimestampMs::new(6_500))
        .expect("the transport stopped");
    let record = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.remote, Remote::Unknown);
    assert!(
        service
            .obligations()
            .expect("a read")
            .iter()
            .all(|obligation| obligation.entry_sequence != Some(admitted.sequence))
    );
}

/// Every statement the backup store can execute goes through the one check that refuses a
/// replacement, and this is what keeps that true.
///
/// Two tables have a unique key besides their primary key: the index that admits one live
/// publication per generation, and the key that admits one cleanup obligation per target. A
/// replacement deletes a row through either without the statement ever naming a delete, so the
/// class is closed once rather than one table at a time.
///
/// The check itself is `Statement::checked`, which `sql!` calls in a constant, so a statement that
/// held a `REPLACE` conflict clause would fail the build, and one made anywhere else is refused
/// the same way. An escape, a join of two halves or a comment between the words changes the
/// spelling and not the statement; a statement built while the program runs is not a constant and
/// cannot be made into one at all.
///
/// Reaching the database needs a handle to it, and one file holds every handle the module has:
/// the connection and the transaction are private to it, and what it hands out takes a checked
/// statement and nothing else. That is what this reads. Every other file of the module is searched
/// for a database handle by name, and one found there fails this test whatever it is used for. The
/// directory is walked rather than listed, so a file added to the module is read the day it
/// arrives.
#[test]
fn nothing_but_the_boundary_of_the_backup_store_holds_a_handle_to_the_database() {
    let module = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/backup");
    let boundary = module.join("statements.rs");
    let sources = rust_sources(&module);
    assert!(
        sources.iter().any(|(path, _)| path == &boundary),
        "the boundary is where this expects it: {}",
        boundary.display()
    );
    assert!(
        sources.len() >= 3,
        "the backup module's own source is there to be read: {}",
        module.display()
    );
    for (path, source) in sources {
        if path == boundary {
            continue;
        }
        // The handles a statement can be given to, and the calls that would give it one. The
        // handles are what this rests on: the names below are a second net, not the whole list of
        // ways a call could be spelled.
        for named in [
            "Connection",
            "Transaction",
            "Savepoint",
            "Batch",
            "execute(",
            "execute_batch(",
            "query_row(",
            "query_one(",
            "query_and_then(",
            "query_row_and_then(",
            "prepare(",
            "prepare_cached(",
            "prepare_with_flags(",
            "pragma_query(",
            "pragma_update(",
        ] {
            assert!(
                !source.contains(named),
                "{} reaches the database itself, round the boundary that reads a statement \
                 first: {named}",
                path.display()
            );
        }
    }
}

/// Every Rust source in one directory and the directories under it, read whole.
fn rust_sources(directory: &std::path::Path) -> Vec<(std::path::PathBuf, String)> {
    let mut sources = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).expect("a directory of the module") {
            let path = entry.expect("an entry of the module").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let source = std::fs::read_to_string(&path).expect("a source of the module");
                sources.push((path, source));
            }
        }
    }
    sources
}

/// KR-REQ-24.26: the directory a backup's ciphertext is staged in is owner-only under the mask a
/// login starts with, which is the one a daemon that no service definition started has.
#[cfg(unix)]
#[test]
fn the_staging_directory_of_a_backup_store_is_owner_only_under_a_login_mask() {
    use std::os::unix::fs::PermissionsExt as _;

    let _login = kr_ipc::testing::LoginUmask::hold();
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    drop(BackupStore::open(&state).expect("a backup store"));

    let staging = state.join("backup");
    let mode = std::fs::metadata(&staging)
        .expect("the staging directory")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700, "{}", staging.display());
}

/// KR-REQ-24.26: a staging directory that an earlier release made with the umask's mode, inside a
/// state directory that was always owner-only, is used as it is: the store opens over it.
#[cfg(unix)]
#[test]
fn a_backup_store_opens_over_a_staging_directory_an_earlier_release_left_open() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    let staging = state.join("backup");
    std::fs::create_dir_all(&staging).expect("the staging directory");
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).expect("opened");

    drop(BackupStore::open(&state).expect("the store opens over the directory"));
}

/// KR-REQ-24.26: the directory a generation's ciphertext is staged in is owner-only under the mask
/// a login starts with, as the staging directory above it is.
#[cfg(unix)]
#[test]
fn the_directory_of_a_staged_generation_is_owner_only_under_a_login_mask() {
    use std::os::unix::fs::PermissionsExt as _;

    let _login = kr_ipc::testing::LoginUmask::hold();
    let environment = Environment::open();
    let service = environment.service();
    let lease = service.begin_production().expect("a lease");
    let staged = lease
        .stage(
            archive_id(),
            BackupGeneration::new(1),
            object_id(1),
            b"ciphertext",
        )
        .expect("an object is staged");

    let generation = staged.path.parent().expect("the generation's directory");
    let mode = std::fs::metadata(generation)
        .expect("the generation's directory")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700, "{}", generation.display());
}

/// A store whose schema is not the one this build writes is refused, whatever its version says.
///
/// The rules a store enforces are part of its schema. A database written when one of them was
/// weaker cannot be vouched for, so opening it is refused rather than held to the weaker rule, and
/// nothing about that depends on somebody having moved the version number when the rule changed.
#[test]
fn a_store_whose_rules_are_not_this_builds_rules_is_refused() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    drop(BackupStore::open(&state).expect("a backup store"));
    BackupStore::open(&state).expect("the same store opens again");

    // The rule that refuses an insert carrying an obligation's target is weakened to the one that
    // refuses only its identity, which is what an older build of this store enforced.
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .execute_batch(
            "DROP TRIGGER an_obligation_is_never_replaced;
             CREATE TRIGGER an_obligation_is_never_replaced
             BEFORE INSERT ON privacy_obligations
             WHEN EXISTS (SELECT 1 FROM privacy_obligations WHERE id = NEW.id)
             BEGIN
                 SELECT RAISE(ABORT, 'cleanup this host already owes is never written over');
             END;",
        )
        .expect("the weaker rule is written");
    drop(connection);

    let message = match BackupStore::open(&state) {
        Ok(_) => panic!("a store holding the weaker rule was opened"),
        Err(refusal) => refusal.to_string(),
    };
    assert!(
        message.contains("an_obligation_is_never_replaced"),
        "the refusal says which rule is not this build's: {message}"
    );
}

/// A rule added to a store is not this build's rule either, even under a name that looks internal.
///
/// SQLite keeps its own objects under names that begin `sqlite_`, and a store is compared without
/// them. `sqlite_` is a name and not a pattern: a trigger called `sqliteXdelete` is an ordinary
/// trigger that SQLite will run, and one that deletes rows behind an insert is exactly what this
/// store is built to refuse.
#[test]
fn a_rule_this_build_never_wrote_is_refused_whatever_it_is_called() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    drop(BackupStore::open(&state).expect("a backup store"));

    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .execute_batch(
            "CREATE TRIGGER sqliteXdelete AFTER INSERT ON writers
             BEGIN
                 DELETE FROM writers WHERE rowid <> NEW.rowid;
             END;",
        )
        .expect("the added rule is written");
    drop(connection);

    let message = match BackupStore::open(&state) {
        Ok(_) => panic!("a store holding a rule this build never wrote was opened"),
        Err(refusal) => refusal.to_string(),
    };
    assert!(
        message.contains("sqliteXdelete"),
        "the refusal says what this build does not define: {message}"
    );
}

/// A store whose creation stopped half way is refused rather than finished over.
///
/// The version is the last thing written, so a database that holds objects and records no version
/// is one whose creation did not finish, or one another build left behind. Writing this build's
/// schema over it would leave whatever it already holds in place and claim this build's rules for
/// it.
#[test]
fn a_store_whose_creation_did_not_finish_is_refused() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("a database to open");
    connection
        .execute_batch(
            "CREATE TABLE privacy_obligations (
                 id                 INTEGER PRIMARY KEY AUTOINCREMENT,
                 privacy_generation INTEGER NOT NULL,
                 kind               TEXT NOT NULL,
                 target_key         TEXT NOT NULL,
                 recorded_at_ms     INTEGER NOT NULL
             );",
        )
        .expect("the half-written store");
    drop(connection);

    let message = match BackupStore::open(&state) {
        Ok(_) => panic!("a store whose creation did not finish was opened"),
        Err(refusal) => refusal.to_string(),
    };
    assert!(
        message.contains("no schema version"),
        "the refusal says what it found: {message}"
    );
}

#[test]
fn a_generation_that_moved_stops_the_publication_and_the_dispatch_of_older_work() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let environment = Environment::at(&state);
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let admitted = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    assert_eq!(admitted.privacy_generation, 0);
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
        .expect("its upload leaves while the generation still holds");
    // A second generation, still queued, so there is a claim left to make afterwards.
    let queued = environment
        .service()
        .admit(
            &producer.seal(7, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_200),
        )
        .expect("a second generation is admitted");

    // The privacy generation in force moves on while this work is under way, as it does when a
    // fence goes up and comes down again. Everything below reads that durable value inside the
    // transaction it is about to change state in, so none of it can act on the 0 it read earlier.
    rusqlite::Connection::open(state.join("backup.sqlite"))
        .expect("the backup store")
        .execute(
            "UPDATE privacy_state SET current_generation = 4 WHERE id = 0",
            [],
        )
        .expect("the generation in force moves on");

    // The dispatch claim. It is refused, so that work never leaves this host at all.
    let refusal = environment
        .service()
        .note_dispatched(queued.sequence, EXECUTOR, TimestampMs::new(6_500))
        .expect_err("a claim on work admitted under a generation this host has moved past");
    assert!(
        refusal
            .to_string()
            .contains("admitted under privacy generation 0, and this host is at 4"),
        "{refusal}"
    );

    // The publication enqueue. Every object is acknowledged, which would ordinarily enqueue the
    // descriptor; here it enqueues nothing and production is prohibited with the reason.
    let manifest_id = sealed.descriptor.encrypted_manifest.object_id;
    for object_id in [objects[0].object_id(), manifest_id] {
        environment
            .service()
            .note_object_uploaded(
                admitted.sequence,
                archive_id(),
                BackupGeneration::new(1),
                object_id,
                TimestampMs::new(7_000),
            )
            .expect("the object is acknowledged");
    }
    assert!(
        environment
            .service()
            .attempts()
            .expect("a read")
            .iter()
            .all(|attempt| attempt.step != Step::Publish),
        "no publication for work the generation in force has moved past"
    );
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.production, Production::Cancelled);
    assert!(
        record
            .detail
            .as_deref()
            .expect("a reason")
            .contains("this host is at 4")
    );
    assert_eq!(
        record.remote,
        Remote::Objects,
        "what the service holds is recorded whatever production may do"
    );

    // Admission. A caller has no generation to offer, so the only one that can be stamped is the
    // one the store is at.
    let second = environment
        .service()
        .admit(
            &producer.seal(2, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(8_000),
        )
        .expect("fresh work is admitted");
    assert_eq!(second.privacy_generation, 4);
    let fresh = environment
        .service()
        .outbox()
        .expect("a read")
        .into_iter()
        .find(|attempt| attempt.sequence == second.sequence)
        .expect("the fresh attempt");
    assert_eq!(fresh.privacy_generation, 4);
    assert_eq!(fresh.backup_generation, BackupGeneration::new(2));
}

#[test]
fn an_acknowledgement_ends_no_transfer_and_a_finished_one_ends_only_itself() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let first = environment
        .service()
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(
            first.sequence,
            "the first transport",
            TimestampMs::new(5_100),
        )
        .expect("the first upload is in flight");

    // A restart resumes it as a second attempt, and that one goes out too. Two executors are now
    // sending the same objects, and neither one's end is established.
    environment
        .service()
        .reconcile(TimestampMs::new(5_200))
        .expect("reconciliation");
    let second = environment
        .service()
        .outbox()
        .expect("a read")
        .into_iter()
        .find(|attempt| attempt.status == AttemptStatus::Queued)
        .expect("the resumed attempt");
    environment
        .service()
        .note_dispatched(
            second.sequence,
            "the second transport",
            TimestampMs::new(5_300),
        )
        .expect("the second upload is in flight");

    environment
        .service()
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(6_000))
        .expect("the fence is raised");
    environment
        .service()
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(6_100))
        .expect("the staged ciphertext goes");

    // The first transport delivers every acknowledgement. Every object of the generation is now at
    // the service, and that ends nothing at all: both transfers are still out there.
    let manifest_id = sealed.descriptor.encrypted_manifest.object_id;
    for object_id in [objects[0].object_id(), manifest_id] {
        environment
            .service()
            .note_object_uploaded(
                first.sequence,
                archive_id(),
                BackupGeneration::new(1),
                object_id,
                TimestampMs::new(7_000),
            )
            .expect("the object is acknowledged");
    }
    assert_eq!(
        environment.service().outbox().expect("a read").len(),
        2,
        "a complete set of objects is not the end of any transfer"
    );

    // The first transport says *its* transfer finished. That is evidence about that one attempt
    // and about no other: the second transport may still be pushing bytes, and a cleanup reported
    // complete over it would be a claim this host cannot make.
    environment
        .service()
        .note_attempt_accepted(first.sequence, TimestampMs::new(7_100))
        .expect("the first transport reports it finished");
    let open = environment.service().outbox().expect("a read");
    assert_eq!(open.len(), 1, "the second transfer is still out there");
    assert_eq!(open[0].sequence, second.sequence);
    assert_eq!(open[0].executor.as_deref(), Some("the second transport"));

    // And the second transport now acknowledges one object of its own while the rest of its
    // transfer runs. The generation has nothing outstanding, which says nothing about this
    // executor: its attempt keeps its place and its obligation.
    environment
        .service()
        .note_object_uploaded(
            second.sequence,
            archive_id(),
            BackupGeneration::new(1),
            objects[0].object_id(),
            TimestampMs::new(7_200),
        )
        .expect("the object is acknowledged");
    let open = environment.service().outbox().expect("a read");
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].sequence, second.sequence);
    assert_eq!(open[0].status, AttemptStatus::Dispatched);
    let owed = environment.service().obligations().expect("a read");
    assert!(
        owed.iter().any(|obligation| {
            obligation.kind == ObligationKind::ResolveUpload
                && obligation.entry_sequence == Some(second.sequence)
        }),
        "the second attempt keeps its own obligation: {owed:?}"
    );
    {
        let backup = privacy(&environment.service);
        let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
        assert!(!PrivacyMode::reconcile(&subsystems).is_complete());
    }
    assert!(matches!(
        environment
            .service()
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(7_500),
            )
            .expect("the release is attempted"),
        FenceRelease::Pending { .. }
    ));

    // Only that exact transfer's own end settles it.
    environment
        .service()
        .note_attempt_stopped(second.sequence, TimestampMs::new(8_000))
        .expect("the second transport stopped");
    assert!(environment.service().outbox().expect("a read").is_empty());
    assert!(
        environment
            .service()
            .obligations()
            .expect("a read")
            .is_empty()
    );
}

#[test]
fn a_generation_whose_last_attempt_stopped_is_given_another_one() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let admitted = environment
        .service()
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
        .expect("the upload is in flight");

    // The transport stops and no answer arrives. That ends the attempt and nothing else: what a
    // service may hold is written down, and production of the generation is not over.
    environment
        .service()
        .note_attempt_stopped(admitted.sequence, TimestampMs::new(6_000))
        .expect("the transport stopped");
    assert!(environment.service().outbox().expect("a read").is_empty());
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.production, Production::Producing);
    assert_eq!(record.remote, Remote::Unknown);

    // Nothing is carrying it now, so reconciliation gives it something that will. Work this host
    // took on does not sit there waiting for a privacy fence to clear it away.
    let outcome = environment
        .service()
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    assert_eq!(
        outcome.resumed,
        vec![(archive_id(), BackupGeneration::new(1))]
    );
    assert!(outcome.unanswered.is_empty(), "nothing is still out there");
    let open = environment.service().outbox().expect("a read");
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].status, AttemptStatus::Queued);
    assert_eq!(open[0].step, Step::Upload, "its objects have not arrived");
    assert_ne!(open[0].sequence, admitted.sequence);

    // And a second reconciliation adds nothing, because this host already holds one.
    environment
        .service()
        .reconcile(TimestampMs::new(7_500))
        .expect("reconciliation");
    assert_eq!(environment.service().outbox().expect("a read").len(), 1);
}

#[test]
fn a_publication_this_host_cannot_account_for_ends_production_rather_than_being_retried() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let admitted = environment
        .service()
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
        .expect("the upload is in flight");
    let first = dispatch_publication(
        environment.service(),
        admitted.sequence,
        BackupGeneration::new(1),
        TimestampMs::new(5_200),
    );

    // The publication stops with no answer. Whether a service holds that descriptor is not
    // something this host can establish, so production of the generation is over: nothing sends a
    // second descriptor on the strength of not knowing.
    environment
        .service()
        .note_attempt_stopped(first, TimestampMs::new(6_000))
        .expect("the transport stopped");
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.production, Production::Cancelled);
    assert_eq!(record.remote, Remote::Unknown);
    let outcome = environment
        .service()
        .reconcile(TimestampMs::new(6_100))
        .expect("reconciliation");
    assert!(
        outcome.resumed.is_empty(),
        "an unknown publication outcome is not retried: {outcome:?}"
    );
    assert!(
        environment.service().outbox().expect("a read").is_empty(),
        "no replacement descriptor is enqueued"
    );
    assert!(
        privacy(environment.service())
            .exported()
            .expect("a list")
            .iter()
            .any(|artifact| artifact.kind == "backup archive, outcome unknown"),
        "a copy this host cannot account for is shown rather than pretended away"
    );

    // The answer to that attempt arrives afterwards. It is about that one attempt: what a service
    // holds is written down, the attempt keeps the outcome it was given, and no descriptor of this
    // host's becomes current.
    assert_eq!(
        environment
            .service()
            .note_published(first, PrivacyGeneration::INITIAL, TimestampMs::new(7_000))
            .expect("a late answer about the attempt that stopped"),
        Publication::RetainedArtifact {
            privacy_generation: 0
        }
    );
    let stopped = environment
        .service()
        .attempts()
        .expect("a read")
        .into_iter()
        .find(|attempt| attempt.sequence == first)
        .expect("the attempt that stopped");
    assert_eq!(
        stopped.outcome,
        Some(AttemptOutcome::Stopped),
        "an attempt that ended keeps how it ended"
    );
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.remote, Remote::Published);
    assert_eq!(record.production, Production::Cancelled);
    assert!(environment.service().outbox().expect("a read").is_empty());
}

#[test]
fn a_finished_publication_takes_back_the_work_this_host_had_not_yet_sent() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let admitted = environment
        .service()
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
        .expect("the upload is in flight");

    // A restart puts a second upload attempt in this host's hands while the first is still out
    // there, and the first one then delivers everything and finishes.
    environment
        .service()
        .reconcile(TimestampMs::new(5_200))
        .expect("reconciliation");
    let queued = environment
        .service()
        .outbox()
        .expect("a read")
        .into_iter()
        .find(|attempt| attempt.status == AttemptStatus::Queued)
        .expect("the resumed upload");
    let publication = dispatch_publication(
        environment.service(),
        admitted.sequence,
        BackupGeneration::new(1),
        TimestampMs::new(5_300),
    );

    // The descriptor is accepted, so production is over. The upload this host never handed over is
    // work it will never do: it is taken back rather than left queued behind a gate that refuses
    // it from here on.
    assert_eq!(
        environment
            .service()
            .note_published(
                publication,
                PrivacyGeneration::INITIAL,
                TimestampMs::new(7_000)
            )
            .expect("the service accepted it"),
        Publication::Recorded
    );
    assert!(environment.service().outbox().expect("a read").is_empty());
    let taken_back = environment
        .service()
        .attempts()
        .expect("a read")
        .into_iter()
        .find(|attempt| attempt.sequence == queued.sequence)
        .expect("the resumed upload");
    assert_eq!(taken_back.status, AttemptStatus::Terminal);
    assert_eq!(taken_back.outcome, Some(AttemptOutcome::Cancelled));
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.production, Production::Complete);
    assert_eq!(record.remote, Remote::Published);
}

#[test]
fn an_answer_that_arrives_while_this_host_is_stopped_is_finished_at_the_next_reconciliation() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let publication;
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation a service opens unready without");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let admitted = service
            .admit(
                &sealed,
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");
        service
            .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
            .expect("the upload is in flight");
        publication = dispatch_publication(
            &service,
            admitted.sequence,
            BackupGeneration::new(1),
            TimestampMs::new(5_200),
        );
    }

    // The answer arrives before this process has read back what the last one left, so the service
    // is unready and withholds completion. The artifact is recorded all the same.
    let service = BackupService::open(&state).expect("the service opens again");
    assert_eq!(
        service
            .note_published(
                publication,
                PrivacyGeneration::INITIAL,
                TimestampMs::new(6_000)
            )
            .expect("an answer while this host is stopped"),
        Publication::RetainedArtifact {
            privacy_generation: 0
        }
    );
    let record = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.remote, Remote::Published);
    assert_ne!(record.production, Production::Complete);

    // Nothing delivers that answer again, so reconciliation finishes the production it belongs to
    // rather than leaving a generation producing with nothing to carry it.
    let outcome = service
        .reconcile(TimestampMs::new(6_500))
        .expect("reconciliation");
    assert_eq!(
        outcome.completed,
        vec![(archive_id(), BackupGeneration::new(1))]
    );
    assert!(outcome.resumed.is_empty());
    assert!(service.outbox().expect("a read").is_empty());
    let record = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.production, Production::Complete);

    // And a second reconciliation changes nothing.
    let outcome = service
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    assert!(outcome.is_empty(), "{outcome:?}");
}

#[test]
fn a_host_that_could_not_stop_finishes_no_production_at_reconciliation_either() {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    let service = BackupService::open(&state).expect("a backup service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");
    let producer = Producer::generate();
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let admitted = service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    service
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
        .expect("the upload is in flight");
    let publication = dispatch_publication(
        &service,
        admitted.sequence,
        BackupGeneration::new(1),
        TimestampMs::new(5_200),
    );

    // Privacy mode asks this host to stop and the store will not take the request, so the step is
    // owed and production is withheld from here on.
    service.set_query_only(true).expect("query_only pragma");
    service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(6_000))
        .expect_err("a store that will not write says so");
    service.set_query_only(false).expect("query_only pragma");
    assert!(service.unready().is_some());

    // The answer arrives. It is recorded as a retained artifact, and this host completes no
    // production of its own while it is still withholding.
    assert_eq!(
        service
            .note_published(
                publication,
                PrivacyGeneration::INITIAL,
                TimestampMs::new(6_500)
            )
            .expect("an answer while this host is stopped"),
        Publication::RetainedArtifact {
            privacy_generation: 0
        }
    );

    // Reconciliation is no exception. It reads the store back and still finishes nothing, because
    // the step this host could not take is still owed.
    let outcome = service
        .reconcile(TimestampMs::new(7_000))
        .expect("reconciliation");
    assert!(
        outcome.completed.is_empty(),
        "a host that could not stop finishes nothing: {outcome:?}"
    );
    let record = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_ne!(record.production, Production::Complete);
    assert_eq!(record.remote, Remote::Published);
    assert!(service.unready().is_some());

    // The step succeeds at the next attempt. The fence is what it was asked for, so production of
    // that generation is over for good rather than completed, and what a service holds of it stays
    // written down as the retained artifact it is.
    service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(7_500))
        .expect("the fence goes up");
    assert!(service.unready().is_none(), "the step it owed is taken");
    let outcome = service
        .reconcile(TimestampMs::new(8_000))
        .expect("reconciliation");
    assert!(outcome.completed.is_empty());
    let record = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(record.production, Production::Cancelled);
    assert_eq!(record.remote, Remote::Published);
}

#[test]
fn an_answer_is_refused_for_work_of_a_kind_or_a_state_it_cannot_be_about() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    let admitted = environment
        .service()
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");

    // Nothing has left this host yet, so no service can be answering for any of it.
    let never_sent = environment
        .service()
        .note_published(
            admitted.sequence,
            PrivacyGeneration::INITIAL,
            TimestampMs::new(5_100),
        )
        .expect_err("a queued attempt has no answer");
    assert!(never_sent.to_string().contains("objects and not its"));
    let not_out = environment
        .service()
        .note_attempt_accepted(admitted.sequence, TimestampMs::new(5_100))
        .expect_err("a queued attempt has no answer");
    assert!(not_out.to_string().contains("left this host"));

    environment
        .service()
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_200))
        .expect("the upload is in flight");
    let publication = dispatch_publication(
        environment.service(),
        admitted.sequence,
        BackupGeneration::new(1),
        TimestampMs::new(5_300),
    );

    // A publication is answered through the call that records what a service holds, and never
    // through the one that only ends an upload: an acceptance recorded without the artifact would
    // end the attempt and leave nothing saying the archive is at a service.
    let wrong_call = environment
        .service()
        .note_attempt_accepted(publication, TimestampMs::new(5_400))
        .expect_err("a publication is not accepted here");
    assert!(wrong_call.to_string().contains("what a service holds"));
    let record = environment
        .service()
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation");
    assert_eq!(
        record.remote,
        Remote::Objects,
        "nothing was recorded by the refused call"
    );
    assert_eq!(
        environment
            .service()
            .attempts()
            .expect("a read")
            .into_iter()
            .find(|attempt| attempt.sequence == publication)
            .expect("the publication")
            .status,
        AttemptStatus::Dispatched
    );

    // And an upload is not answered through the publication call either.
    let wrong_step = environment
        .service()
        .note_published(
            admitted.sequence,
            PrivacyGeneration::INITIAL,
            TimestampMs::new(5_500),
        )
        .expect_err("an upload attempt carries no descriptor");
    assert!(wrong_step.to_string().contains("objects and not its"));

    // A repeated acceptance of the same upload is the same answer again, and changes nothing.
    environment
        .service()
        .note_attempt_accepted(admitted.sequence, TimestampMs::new(5_600))
        .expect("the same answer again");
    let attempts = environment.service().attempts().expect("a read");
    let upload = attempts
        .iter()
        .find(|attempt| attempt.sequence == admitted.sequence)
        .expect("the upload");
    assert_eq!(upload.outcome, Some(AttemptOutcome::Accepted));
    assert_eq!(upload.status, AttemptStatus::Terminal);
}

#[test]
fn one_cancellation_answers_every_fence_that_wrote_it_down() {
    let environment = Environment::open();
    let producer = Producer::generate();
    environment
        .service()
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    environment
        .service()
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");

    // Two fences over the same queued attempt, before either cancellation runs. Each writes its
    // own cancellation down, because each is owed one.
    for generation in [1, 3] {
        environment
            .service()
            .raise_fence(PrivacyGeneration::new(generation), TimestampMs::new(6_000))
            .expect("the fence is raised");
    }
    let cancellations = environment
        .service()
        .obligations()
        .expect("a read")
        .into_iter()
        .filter(|obligation| obligation.kind == ObligationKind::CancelEntry)
        .count();
    assert_eq!(cancellations, 2, "one per fence");

    // The attempt is taken back once, and that one cancellation is the answer to both. A handler
    // that ended only the row it was looking at would leave the other owed for ever, and the
    // bookkeeping of every generation would wait on it.
    environment
        .service()
        .cancel_undispatched_work(PrivacyGeneration::new(3), TimestampMs::new(6_500))
        .expect("the cancellation runs");
    environment
        .service()
        .run_cleanup(PrivacyGeneration::new(3), TimestampMs::new(6_600))
        .expect("the cleanup runs");
    assert!(
        environment
            .service()
            .obligations()
            .expect("a read")
            .is_empty(),
        "nothing is owed under either fence"
    );
    for (fence, resumed) in [(1, 2), (3, 4)] {
        assert_eq!(
            environment
                .service()
                .release_fence(
                    PrivacyGeneration::new(fence),
                    PrivacyGeneration::new(resumed),
                    TimestampMs::new(7_000),
                )
                .expect("a release"),
            FenceRelease::Released
        );
    }
}

/// Makes a staging directory refuse or allow the removal of what is in it.
///
/// Unix only, and so are the two checks that need it: there is no portable way to deny a directory
/// write, so they are compiled out where there is none rather than failing there.
#[cfg(unix)]
fn set_directory_writable(directory: &std::path::Path, writable: bool) {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = if writable { 0o700 } else { 0o500 };
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode))
        .expect("the staging directory's permissions");
}

/// Holds a directory open through a handle that shares no writing with any other.
///
/// Windows only. A name can still be created or removed in the directory while it is held, since
/// that opens the name rather than the directory, but nothing can open the directory itself with a
/// right to add to it, which is what a flush of it has to do there.
#[cfg(windows)]
fn hold_without_shared_writing(directory: &std::path::Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt as _;

    /// The right to list a directory, which is all the handle holds.
    const FILE_LIST_DIRECTORY: u32 = 0x0001;
    /// Reading is shared with other handles.
    const FILE_SHARE_READ: u32 = 0x0001;
    /// Deleting is shared; writing is not.
    const FILE_SHARE_DELETE: u32 = 0x0004;
    /// What lets a program open a directory at all.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(directory)
        .expect("the directory is held")
}

// ---------------------------------------------------------------------------------------------
// Uploads in progress: what lets an upload go on at its next part after a restart.
// ---------------------------------------------------------------------------------------------

/// A state directory on the internal disk, which goes with the test.
fn state_directory() -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::tempdir().expect("a disposable directory on the internal disk");
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).expect("the state directory");
    (root, state)
}

/// A store on the internal disk holding one generation whose upload attempt has left this host.
///
/// Returns the member that is uploading and that attempt's sequence. The service that wrote it is
/// gone, so a test reads and writes the store itself.
fn a_store_with_an_upload_in_flight(state: &std::path::Path) -> (BackupObjectId, u64) {
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let service = BackupService::open(state).expect("a backup service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation a service opens unready without");
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let admitted = service
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    service
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
        .expect("the upload is in flight");
    (objects[0].object_id(), admitted.sequence)
}

#[test]
fn an_upload_in_progress_is_kept_across_a_restart_until_its_object_is_held() {
    let (_root, state) = state_directory();
    let (member, upload) = a_store_with_an_upload_in_flight(&state);
    let first = BackupGeneration::new(1);
    {
        let mut store = BackupStore::open(&state).expect("the backup store");
        store
            .record_upload(upload, archive_id(), first, member, "upload-one")
            .expect("the upload the service created is recorded");
        store
            .note_parts_acknowledged(archive_id(), first, member, "upload-one", 2)
            .expect("two parts are acknowledged");
        // A late answer names fewer parts than are already written down, and changes nothing.
        store
            .note_parts_acknowledged(archive_id(), first, member, "upload-one", 1)
            .expect("a late answer is taken and changes nothing");
        // An answer about an upload this host did not record is not about this one.
        let other = store.note_parts_acknowledged(archive_id(), first, member, "upload-two", 3);
        assert!(
            matches!(other, Err(ControllerError::InvalidArgument(_))),
            "{other:?}"
        );
        // One upload of an object at a time.
        let second = store.record_upload(upload, archive_id(), first, member, "upload-two");
        assert!(second.is_err(), "{second:?}");
        // And only an upload attempt of that generation that left this host records one.
        let elsewhere = store.record_upload(
            upload,
            archive_id(),
            BackupGeneration::new(2),
            member,
            "upload-three",
        );
        assert!(
            matches!(elsewhere, Err(ControllerError::InvalidArgument(_))),
            "{elsewhere:?}"
        );
    }

    // A restart finds it where it was.
    let mut store = BackupStore::open(&state).expect("the store opens again");
    let kept = UploadRecord {
        archive_id: archive_id(),
        backup_generation: first,
        object_id: member,
        upload_id: "upload-one".to_owned(),
        parts_acknowledged: 2,
    };
    assert_eq!(
        store.upload(archive_id(), first, member).expect("a read"),
        Some(kept.clone())
    );
    assert_eq!(store.uploads().expect("a read"), vec![kept]);

    // Forgetting names the upload: another identity forgets nothing.
    assert!(
        !store
            .forget_upload(archive_id(), first, member, "upload-two")
            .expect("a write")
    );
    assert!(
        store
            .upload(archive_id(), first, member)
            .expect("a read")
            .is_some()
    );

    // The object arriving ends its upload in the same write, and an object a service holds takes
    // no upload again.
    store
        .note_object_uploaded(upload, archive_id(), first, member, TimestampMs::new(6_000))
        .expect("the member is acknowledged");
    assert_eq!(
        store.upload(archive_id(), first, member).expect("a read"),
        None
    );
    let again = store.record_upload(upload, archive_id(), first, member, "upload-four");
    assert!(again.is_err(), "{again:?}");
}

#[test]
fn direct_sql_cannot_replace_an_upload_or_unsay_what_the_service_acknowledged() {
    let (_root, state) = state_directory();
    let (member, upload) = a_store_with_an_upload_in_flight(&state);
    {
        let mut store = BackupStore::open(&state).expect("the backup store");
        store
            .record_upload(
                upload,
                archive_id(),
                BackupGeneration::new(1),
                member,
                "upload-one",
            )
            .expect("the upload is recorded");
        store
            .note_parts_acknowledged(
                archive_id(),
                BackupGeneration::new(1),
                member,
                "upload-one",
                2,
            )
            .expect("two parts are acknowledged");
    }

    // These rules live in the database. An upload keeps its object and the identity the service
    // gave it, what the service acknowledged of it is never unsaid, a second upload of the same
    // object is written neither beside it nor over it, and an upload is of an object this host
    // staged.
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .expect("foreign keys, as the store opens its own connection");
    for statement in [
        "UPDATE uploads SET parts_acknowledged = 1",
        "UPDATE uploads SET upload_id = 'upload-two'",
        "UPDATE uploads SET backup_generation = 2",
        "UPDATE uploads SET object_id = X'000102030405060708090a0b0c0d0e0f'",
        "INSERT INTO uploads
             (archive_id, backup_generation, object_id, upload_id, parts_acknowledged)
         SELECT archive_id, backup_generation, object_id, 'upload-two', 0 FROM uploads",
        "INSERT OR REPLACE INTO uploads
             (archive_id, backup_generation, object_id, upload_id, parts_acknowledged)
         SELECT archive_id, backup_generation, object_id, 'upload-two', 0 FROM uploads",
        "INSERT INTO uploads
             (archive_id, backup_generation, object_id, upload_id, parts_acknowledged)
         SELECT archive_id, backup_generation, X'000102030405060708090a0b0c0d0e0f',
                'upload-three', 0
           FROM uploads",
    ] {
        let refused = connection.execute(statement, []);
        assert!(refused.is_err(), "{statement} was permitted: {refused:?}");
    }
    let member_bytes = member.get().as_bytes().to_vec();
    // An identity is text the service gave, never an empty one.
    let blank = connection.execute(
        "INSERT INTO uploads
             (archive_id, backup_generation, object_id, upload_id, parts_acknowledged)
         SELECT archive_id, backup_generation, object_id, '', 0 FROM objects
          WHERE object_id <> ?1",
        rusqlite::params![member_bytes],
    );
    assert!(blank.is_err(), "an upload without an identity: {blank:?}");

    // An object a service holds takes no upload.
    connection
        .execute("DELETE FROM uploads", [])
        .expect("forgetting an upload is how one ends");
    connection
        .execute(
            "UPDATE objects SET acknowledged_bytes = encrypted_len WHERE object_id = ?1",
            rusqlite::params![member_bytes],
        )
        .expect("the member is held");
    let held = connection.execute(
        "INSERT INTO uploads
             (archive_id, backup_generation, object_id, upload_id, parts_acknowledged)
         SELECT archive_id, backup_generation, object_id, 'upload-five', 0 FROM objects
          WHERE object_id = ?1",
        rusqlite::params![member_bytes],
    );
    assert!(
        held.is_err(),
        "an upload of an object a service holds: {held:?}"
    );
}

/// How many objects of the upload table a database holds: the table and its rules.
fn upload_objects(connection: &rusqlite::Connection) -> i64 {
    connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
              WHERE tbl_name = 'uploads' AND name NOT GLOB 'sqlite_*'",
            [],
            |row| row.get(0),
        )
        .expect("the schema")
}

/// How many objects of the release table a database holds: the table and its rules.
fn release_objects(connection: &rusqlite::Connection) -> i64 {
    connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
              WHERE tbl_name = 'releases' AND name NOT GLOB 'sqlite_*'",
            [],
            |row| row.get(0),
        )
        .expect("the schema")
}

fn schema_version(connection: &rusqlite::Connection) -> i64 {
    connection
        .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
        .expect("the version")
}

/// Writes a store back to the schema the build before the producer wrote: this build's schema
/// without the upload and release tables and their rules, the setup record and the source
/// fingerprints, at version 6.
fn as_version_6(state: &std::path::Path) {
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .execute_batch(
            "DROP TRIGGER an_upload_is_never_replaced;
             DROP TRIGGER an_object_a_service_holds_takes_no_upload;
             DROP TRIGGER an_upload_keeps_what_it_is;
             DROP TRIGGER an_acknowledged_part_is_never_withdrawn;
             DROP TABLE uploads;
             DROP TRIGGER a_deletion_is_asked_for_once;
             DROP TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted;
             DROP TRIGGER an_object_another_generation_names_is_not_deleted;
             DROP TRIGGER a_deletion_asked_for_keeps_what_it_is;
             DROP TRIGGER a_deletion_asked_for_is_never_taken_back;
             DROP TRIGGER an_object_this_host_asked_to_delete_is_named_no_more;
             DROP TABLE releases;
             DROP TRIGGER a_setup_is_never_deleted;
             DROP TRIGGER a_setup_of_one_archive_keeps_what_it_recorded;
             DROP TRIGGER the_count_of_one_archive_never_goes_down;
             DROP TRIGGER a_replacement_starts_its_count_at_nothing;
             DROP TABLE host_backup;
             DROP TRIGGER what_a_generation_was_made_from_is_not_rewritten;
             DROP TABLE generation_sources;
             UPDATE schema_version SET version = 6;",
        )
        .expect("the store is written back to version 6");
    assert_eq!(upload_objects(&connection), 0);
    assert_eq!(release_objects(&connection), 0);
    assert_eq!(schema_version(&connection), 6);
}

/// A store the previous build wrote is brought to this build's schema once, by the step that adds
/// the upload and release tables, and keeps everything it had recorded.
#[test]
fn a_version_6_store_is_brought_to_this_builds_schema_once_and_keeps_what_it_recorded() {
    let (_root, state) = state_directory();
    let (member, upload) = a_store_with_an_upload_in_flight(&state);
    let first = BackupGeneration::new(1);
    let (generations, attempts, objects) = {
        let store = BackupStore::open(&state).expect("the backup store");
        (
            store.generations().expect("a read"),
            store.attempts().expect("a read"),
            store.objects(archive_id(), first).expect("a read"),
        )
    };
    as_version_6(&state);

    let mut store = BackupStore::open(&state).expect("a version-6 store opens, brought forward");
    assert_eq!(store.generations().expect("a read"), generations);
    assert_eq!(store.attempts().expect("a read"), attempts);
    assert_eq!(store.objects(archive_id(), first).expect("a read"), objects);
    assert!(store.uploads().expect("a read").is_empty());
    store
        .record_upload(upload, archive_id(), first, member, "upload-one")
        .expect("the upload table takes an upload");
    drop(store);

    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    assert_eq!(schema_version(&connection), SCHEMA_VERSION);
    assert_eq!(
        upload_objects(&connection),
        5,
        "the table and its four rules"
    );
    assert_eq!(
        release_objects(&connection),
        6,
        "the table and its five rules"
    );
    drop(connection);

    // Once: the next open finds this build's store and takes it as it is.
    let store = BackupStore::open(&state).expect("the store opens again");
    assert_eq!(store.uploads().expect("a read").len(), 1);
}

/// A store at version 6 that holds something this build does not define is refused as any other
/// store is, and the step that would have brought it forward leaves it exactly as it was.
#[test]
fn a_version_6_store_holding_a_rule_this_build_never_wrote_is_refused_and_left_at_version_6() {
    let (_root, state) = state_directory();
    a_store_with_an_upload_in_flight(&state);
    as_version_6(&state);
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .execute_batch(
            "CREATE TRIGGER sqliteXforget AFTER INSERT ON writers
             BEGIN
                 DELETE FROM outbox WHERE status = 'terminal';
             END;",
        )
        .expect("the added rule is written");
    drop(connection);

    let message = match BackupStore::open(&state) {
        Ok(_) => panic!("a version-6 store holding a rule this build never wrote was opened"),
        Err(refusal) => refusal.to_string(),
    };
    assert!(
        message.contains("sqliteXforget"),
        "the refusal says what this build does not define: {message}"
    );
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    assert_eq!(schema_version(&connection), 6);
    assert_eq!(upload_objects(&connection), 0);
    assert_eq!(release_objects(&connection), 0);
}

/// Writes a store back to the schema the build before the producer wrote with uploads and
/// releases: this build's schema without the setup record, the source fingerprints and the wider
/// rule for which generation's objects are deleted, at version 7.
fn as_version_7(state: &std::path::Path) {
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .execute_batch(
            "DROP TRIGGER a_setup_is_never_deleted;
             DROP TRIGGER a_setup_of_one_archive_keeps_what_it_recorded;
             DROP TRIGGER the_count_of_one_archive_never_goes_down;
             DROP TRIGGER a_replacement_starts_its_count_at_nothing;
             DROP TABLE host_backup;
             DROP TRIGGER what_a_generation_was_made_from_is_not_rewritten;
             DROP TABLE generation_sources;
             DROP TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted;
             CREATE TRIGGER only_an_object_of_an_unknown_generation_is_deleted
             BEFORE INSERT ON releases
             WHEN NOT EXISTS (SELECT 1 FROM generations
                               WHERE archive_id = NEW.archive_id
                                 AND backup_generation = NEW.backup_generation
                                 AND production = 'cancelled'
                                 AND remote = 'unknown')
             BEGIN
                 SELECT RAISE(ABORT, 'only an object of a generation whose production ended with \
                                      its outcome unknown is deleted');
             END;
             UPDATE schema_version SET version = 7;",
        )
        .expect("the store is written back to version 7");
    assert_eq!(schema_version(&connection), 7);
}

/// A store at version 7 is brought to this build's schema once, by the step that adds the setup
/// record and the source fingerprints and widens the rule for which objects are deleted, and it
/// keeps everything it had recorded.
#[test]
fn a_version_7_store_is_brought_to_this_builds_schema_once_and_keeps_what_it_recorded() {
    let (_root, state) = state_directory();
    let (member, upload) = a_store_with_an_upload_in_flight(&state);
    let first = BackupGeneration::new(1);
    let (generations, attempts, objects, uploads) = {
        let mut store = BackupStore::open(&state).expect("the backup store");
        store
            .record_upload(upload, archive_id(), first, member, "upload-one")
            .expect("an upload is recorded");
        (
            store.generations().expect("a read"),
            store.attempts().expect("a read"),
            store.objects(archive_id(), first).expect("a read"),
            store.uploads().expect("a read"),
        )
    };
    assert_eq!(uploads.len(), 1, "an upload was in flight");
    as_version_7(&state);

    let store = BackupStore::open(&state).expect("a version-7 store opens, brought forward");
    assert_eq!(store.generations().expect("a read"), generations);
    assert_eq!(store.attempts().expect("a read"), attempts);
    assert_eq!(store.objects(archive_id(), first).expect("a read"), objects);
    assert!(
        store.setup().expect("a read").is_none(),
        "no setup was made"
    );
    assert_eq!(store.uploads().expect("a read"), uploads);
    drop(store);

    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    assert_eq!(schema_version(&connection), SCHEMA_VERSION);
    assert_eq!(
        release_objects(&connection),
        6,
        "the table and its five rules"
    );
    drop(connection);

    // Once: the next open finds this build's store and takes it as it is.
    BackupStore::open(&state).expect("the store opens again");
}

/// A store at version 7 that holds something this build does not define is refused as any other
/// store is, and the step that would have brought it forward leaves it exactly as it was.
#[test]
fn a_version_7_store_holding_a_rule_this_build_never_wrote_is_refused_and_left_at_version_7() {
    let (_root, state) = state_directory();
    a_store_with_an_upload_in_flight(&state);
    as_version_7(&state);
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .execute_batch(
            "CREATE TRIGGER sqliteXforget AFTER INSERT ON writers
             BEGIN
                 DELETE FROM outbox WHERE status = 'terminal';
             END;",
        )
        .expect("the added rule is written");
    drop(connection);

    let message = match BackupStore::open(&state) {
        Ok(_) => panic!("a version-7 store holding a rule this build never wrote was opened"),
        Err(refusal) => refusal.to_string(),
    };
    assert!(
        message.contains("sqliteXforget"),
        "the refusal says what this build does not define: {message}"
    );
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    assert_eq!(schema_version(&connection), 7);
    let tables: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'host_backup'",
            [],
            |row| row.get(0),
        )
        .expect("the schema");
    assert_eq!(tables, 0, "the step left nothing behind");
}

/// Every table, index and trigger one backup store holds, each with the statement that made it.
fn schema_text(connection: &rusqlite::Connection) -> Vec<(String, String)> {
    let mut statement = connection
        .prepare(
            "SELECT type || ' ' || name, COALESCE(sql, '') FROM sqlite_master
              WHERE name NOT GLOB 'sqlite_*' ORDER BY type, name",
        )
        .expect("the schema is read");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("the schema is read")
        .map(|row| row.expect("a row of the schema"))
        .collect()
}

/// Writes a store forward to the schema the build after this one writes: this build's with the
/// rule for which generation's objects are deleted widened, at version 9.
fn as_version_9(state: &std::path::Path) {
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .execute_batch(&format!(
            "DROP TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted;
             {VERSION_9_RELEASE_RULE}
             UPDATE schema_version SET version = 9;"
        ))
        .expect("the store is written forward to version 9");
    assert_eq!(schema_version(&connection), READS_THROUGH_SCHEMA_VERSION);
}

/// A store at version 9, which a later build writes, is opened as it is found: what it holds is
/// read, a row this build writes goes in beside it, and neither its version nor its schema moves.
/// Version 9 is this build's schema with the one rule widened and nothing else.
#[test]
fn a_version_9_store_is_opened_as_it_is_found_and_its_version_and_schema_are_left_alone() {
    let (_root, state) = state_directory();
    let (member, upload) = a_store_with_an_upload_in_flight(&state);
    let first = BackupGeneration::new(1);
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    let schema_of_version_8 = schema_text(&connection);
    drop(connection);
    let (generations, attempts, objects) = {
        let store = BackupStore::open(&state).expect("the backup store");
        (
            store.generations().expect("a read"),
            store.attempts().expect("a read"),
            store.objects(archive_id(), first).expect("a read"),
        )
    };
    as_version_9(&state);
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    let schema_of_version_9 = schema_text(&connection);
    drop(connection);
    let changed: Vec<&str> = schema_of_version_9
        .iter()
        .filter(|entry| !schema_of_version_8.contains(entry))
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        changed,
        ["trigger only_an_object_of_a_generation_no_publication_can_name_is_deleted"],
        "version 9 is version 8 with one rule replaced and nothing else"
    );
    assert_eq!(schema_of_version_9.len(), schema_of_version_8.len());

    let opened = BackupStore::open(&state);
    assert!(
        opened.is_ok(),
        "a version-9 store is opened as it is found: {:?}",
        opened.err()
    );
    let mut store = opened.expect("opened");
    assert_eq!(store.generations().expect("a read"), generations);
    assert_eq!(store.attempts().expect("a read"), attempts);
    assert_eq!(store.objects(archive_id(), first).expect("a read"), objects);
    store
        .record_upload(upload, archive_id(), first, member, "upload-one")
        .expect("a row this build writes is recorded in it");
    drop(store);

    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    assert_eq!(
        schema_version(&connection),
        READS_THROUGH_SCHEMA_VERSION,
        "this build wrote no version"
    );
    assert_eq!(
        schema_text(&connection),
        schema_of_version_9,
        "and migrated nothing"
    );
    drop(connection);
    let store = BackupStore::open(&state).expect("it opens again");
    assert_eq!(
        store.uploads().expect("a read").len(),
        1,
        "what was written"
    );
}

/// A store that records version 9 and holds any other schema is refused, and so is one above 9,
/// each by the first object that is not version 9's, and the store is left exactly as it was
/// found: a number says which build wrote a store, and what it enforces is read from the schema.
#[test]
fn a_store_recording_9_with_another_schema_or_a_version_above_9_is_refused_and_left_as_found() {
    // What each refused store is made of, from a store at version 9.
    let cases: [(&str, &str, &str); 6] = [
        (
            "version 8's rule under a 9",
            "DROP TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted;
             CREATE TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted
             BEFORE INSERT ON releases
             WHEN NOT EXISTS (SELECT 1 FROM generations
                               WHERE archive_id = NEW.archive_id
                                 AND backup_generation = NEW.backup_generation
                                 AND ((production = 'cancelled' AND remote = 'unknown')
                                      OR (production IN ('complete', 'cancelled')
                                          AND remote = 'published')))
             BEGIN
                 SELECT RAISE(ABORT, 'only an object of a generation whose production ended with \
                                      its outcome unknown, or of a published generation whose \
                                      production is over, is deleted');
             END;",
            "only_an_object_of_a_generation_no_publication_can_name_is_deleted",
        ),
        (
            "a rule widened past version 9's",
            "DROP TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted;
             CREATE TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted
             BEFORE INSERT ON releases
             WHEN NOT EXISTS (SELECT 1 FROM generations
                               WHERE archive_id = NEW.archive_id
                                 AND backup_generation = NEW.backup_generation
                                 AND remote IN ('unknown', 'objects', 'published'))
             BEGIN
                 SELECT RAISE(ABORT, 'only an object of a generation whose production ended with \
                                      its outcome unknown or with ciphertext at a service and no \
                                      descriptor published, or of a published generation whose \
                                      production is over, is deleted');
             END;",
            "only_an_object_of_a_generation_no_publication_can_name_is_deleted",
        ),
        (
            "a table version 9 does not define",
            "CREATE TABLE elsewhere (note TEXT);",
            "elsewhere",
        ),
        (
            "a rule version 9 defines, missing",
            "DROP TRIGGER a_deletion_asked_for_is_never_taken_back;",
            "a_deletion_asked_for_is_never_taken_back",
        ),
        (
            "a trigger that deletes",
            "CREATE TRIGGER sqliteXforget AFTER INSERT ON writers
             BEGIN
                 DELETE FROM outbox WHERE status = 'terminal';
             END;",
            "sqliteXforget",
        ),
        (
            "a version above the one it reads",
            "UPDATE schema_version SET version = 10;",
            "schema version 10",
        ),
    ];
    for (what, change, named) in cases {
        let (_root, state) = state_directory();
        a_store_with_an_upload_in_flight(&state);
        as_version_9(&state);
        rusqlite::Connection::open(state.join("backup.sqlite"))
            .expect("the backup store")
            .execute_batch(change)
            .expect("the change is made");
        let found = std::fs::read(state.join("backup.sqlite")).expect("the store's file");

        let opened = BackupStore::open(&state);
        assert!(opened.is_err(), "{what}: the store was opened");
        let message = opened.expect_err("a refusal").to_string();
        assert!(
            message.contains(named),
            "{what}: the refusal names what is wrong: {message}"
        );
        assert_eq!(
            std::fs::read(state.join("backup.sqlite")).expect("the store's file"),
            found,
            "{what}: the refused store is left byte for byte as it was found"
        );
    }
    // The refusal of a version above 9 says what this build writes and reads.
    let (_root, state) = state_directory();
    a_store_with_an_upload_in_flight(&state);
    as_version_9(&state);
    rusqlite::Connection::open(state.join("backup.sqlite"))
        .expect("the backup store")
        .execute_batch("UPDATE schema_version SET version = 10;")
        .expect("the version moves");
    let message = BackupStore::open(&state).expect_err("refused").to_string();
    assert!(
        message.contains("writes 8") && message.contains("reads 9"),
        "{message}"
    );
}

/// What one backup store leaves on disk: its main file, its write-ahead log if there is one, and
/// whether the index that goes with the log is there.
#[derive(Debug, PartialEq, Eq)]
struct StoreFiles {
    main: Vec<u8>,
    log: Option<Vec<u8>>,
    index_is_there: bool,
}

fn store_files(state: &std::path::Path) -> StoreFiles {
    let main = state.join("backup.sqlite");
    let beside = |suffix: &str| {
        let mut name = main.clone().into_os_string();
        name.push(suffix);
        std::path::PathBuf::from(name)
    };
    let log = match std::fs::read(beside("-wal")) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("the store's log could not be read: {error}"),
    };
    StoreFiles {
        main: std::fs::read(&main).expect("the store's file"),
        log,
        index_is_there: beside("-shm").exists(),
    }
}

/// Where two files first differ, for a message that does not print them.
fn where_bytes_differ(after: &[u8], before: &[u8]) -> String {
    match after.iter().zip(before).position(|(a, b)| a != b) {
        Some(at) => format!(
            "the first byte that differs is {at} (now {}, before {})",
            after[at], before[at]
        ),
        None => format!(
            "it is {} bytes long now and was {} bytes before",
            after.len(),
            before.len()
        ),
    }
}

/// How the files of a store are left when a build refuses to open it.
#[derive(Clone, Copy, Debug)]
enum Journal {
    /// The store is in rollback-journal mode, as a store no build of this product wrote is.
    Rollback,
    /// The store is in write-ahead mode and its last holder closed it: no log and no index are
    /// beside it, as every store of this build is left by a clean stop.
    CleanStop,
    /// The writer committed its last change to the write-ahead log and went away before anything
    /// was copied from the log into the main file, as a writer does that is stopped abruptly.
    AbruptExit,
    /// The log of a writer that stopped abruptly, without the index that went with it, as when
    /// the files are copied and the index is not.
    LogWithoutIndex,
}

/// Makes the change in a store that is in the state `journal` names, and leaves the files as the
/// writer that made it left them.
fn change_a_store_leaving_it(state: &std::path::Path, journal: Journal, change: &str) {
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    match journal {
        Journal::Rollback => {
            let mode: String = connection
                .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
                .expect("the store leaves write-ahead mode");
            assert_eq!(mode, "delete");
        }
        // The store is in write-ahead mode already, and the last connection to close it copies
        // the log into the file and removes the log and the index.
        Journal::CleanStop => {}
        Journal::AbruptExit | Journal::LogWithoutIndex => {
            // The writer never copies the log into the main file, neither as it works nor as it
            // goes away.
            connection
                .set_db_config(
                    rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                    true,
                )
                .expect("the writer does not checkpoint as it closes");
            connection
                .pragma_update(None, "wal_autocheckpoint", 0)
                .expect("the writer does not checkpoint as it works");
        }
    }
    connection
        .execute_batch(change)
        .expect("the change is made");
    drop(connection);
    if matches!(journal, Journal::LogWithoutIndex) {
        let mut index = state.join("backup.sqlite").into_os_string();
        index.push("-shm");
        std::fs::remove_file(&index).expect("the index is taken away from the log");
    }
    let files = store_files(state);
    match journal {
        Journal::Rollback => {
            // Bytes 18 and 19 of the file are 1 for rollback-journal mode and 2 for write-ahead.
            assert_eq!(
                files.main[18..20],
                [1, 1],
                "the store is in rollback-journal mode"
            );
            assert!(
                files.log.is_none() && !files.index_is_there,
                "no log is kept"
            );
        }
        Journal::CleanStop => {
            assert_eq!(
                files.main[18..20],
                [2, 2],
                "the store is in write-ahead mode"
            );
            assert!(
                files.log.is_none() && !files.index_is_there,
                "a clean stop leaves neither a log nor an index: {files:?}"
            );
        }
        Journal::AbruptExit | Journal::LogWithoutIndex => {
            assert_eq!(
                files.main[18..20],
                [2, 2],
                "the store is in write-ahead mode"
            );
            assert!(
                files.log.as_ref().is_some_and(|log| !log.is_empty()),
                "the change is committed to the log and not yet in the main file"
            );
            assert_eq!(
                files.index_is_there,
                matches!(journal, Journal::AbruptExit),
                "the writer left its index behind, unless it was taken away"
            );
        }
    }
}

/// A store a build refuses keeps its main file and its log byte for byte, and its log and index
/// files present or absent as they were found, in each state its files may be in: rollback-journal
/// mode, write-ahead mode after a clean stop, a log of a writer that stopped abruptly with its
/// index, and that log without it. Opening one for refusal must neither switch its mode, nor copy
/// its log into its file, nor make a log or an index where there was none. A hot rollback
/// journal is the one thing outside this: SQLite plays it back into the file on the first read,
/// before any build can read the version, and no case holds it.
fn a_refused_store_keeps_its_files(journal: Journal) {
    // What each refused store is made of: the version it starts at, the change that makes it
    // one this build refuses, and what the refusal names.
    let cases: [(&str, i64, &str, &str); 3] = [
        (
            "a store at 7 that holds a rule this build never wrote",
            7,
            "CREATE TRIGGER sqliteXforget AFTER INSERT ON writers
             BEGIN
                 DELETE FROM outbox WHERE status = 'terminal';
             END;",
            "sqliteXforget",
        ),
        (
            "a store at 9 that holds a table version 9 does not define",
            9,
            "CREATE TABLE elsewhere (note TEXT);",
            "elsewhere",
        ),
        (
            "a store at 10",
            9,
            "UPDATE schema_version SET version = 10;",
            "schema version 10",
        ),
    ];
    for (what, version, change, named) in cases {
        let (_root, state) = state_directory();
        a_store_with_an_upload_in_flight(&state);
        match version {
            7 => as_version_7(&state),
            _ => as_version_9(&state),
        }
        change_a_store_leaving_it(&state, journal, change);
        let found = store_files(&state);

        let opened = BackupStore::open(&state);
        assert!(opened.is_err(), "{what}, {journal:?}: the store was opened");
        let message = opened.expect_err("a refusal").to_string();
        assert!(
            message.contains(named),
            "{what}, {journal:?}: the refusal names what is wrong: {message}"
        );
        let left = store_files(&state);
        assert!(
            left.main == found.main,
            "{what}, {journal:?}: the main file is left byte for byte as it was found: {}",
            where_bytes_differ(&left.main, &found.main)
        );
        assert!(
            left.log == found.log,
            "{what}, {journal:?}: the log is left byte for byte as it was found: {}",
            match (&left.log, &found.log) {
                (Some(after), Some(before)) => where_bytes_differ(after, before),
                (after, before) => format!(
                    "the log is there afterwards: {}, and was before: {}",
                    after.is_some(),
                    before.is_some()
                ),
            }
        );
        assert_eq!(
            left.index_is_there, found.index_is_there,
            "{what}, {journal:?}: the refusal makes no index and takes none away"
        );
    }
}

/// A refused store that is in rollback-journal mode stays in it, byte for byte.
#[test]
fn a_refused_store_in_rollback_journal_mode_is_left_byte_for_byte_as_it_was_found() {
    a_refused_store_keeps_its_files(Journal::Rollback);
}

/// A refused store whose last committed pages are in the log of a writer that stopped abruptly
/// keeps them there, and its main file is not changed.
#[test]
fn a_refused_store_with_committed_pages_in_the_log_of_a_writer_that_stopped_is_left_as_found() {
    a_refused_store_keeps_its_files(Journal::AbruptExit);
}

/// A refused store that a clean stop left in write-ahead mode has no log and no index beside it,
/// and refusing it makes none: the first read opens the log, and a refused store is not left with
/// the files that read made.
#[test]
fn a_refused_store_a_clean_stop_left_in_write_ahead_mode_is_left_with_no_log_and_no_index() {
    a_refused_store_keeps_its_files(Journal::CleanStop);
}

/// A refused store with the committed pages of a writer that stopped abruptly, in a log that has
/// no index beside it, keeps the log byte for byte and gains no index: the index SQLite reads a
/// log through is kept in memory for the refusal.
#[test]
fn a_refused_store_with_a_log_and_no_index_is_left_with_no_index() {
    a_refused_store_keeps_its_files(Journal::LogWithoutIndex);
}

/// A store this build accepts is opened as every store is, however its files were found. One
/// found with a log and no index is read without an index file; it is then let go of and opened
/// again, so that other connections reach it while it is open, and what its log held is in its
/// file once it is closed.
#[test]
fn an_accepted_store_with_a_log_and_no_index_is_opened_and_closed_as_every_store_is() {
    let (_root, state) = state_directory();
    a_store_with_an_upload_in_flight(&state);
    change_a_store_leaving_it(&state, Journal::LogWithoutIndex, "PRAGMA user_version = 5;");

    let store = BackupStore::open(&state).expect("a store at this build's version is accepted");
    // Another connection reaches the open store at once: it is not held exclusively.
    let other =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("a second connection");
    other
        .busy_timeout(std::time::Duration::ZERO)
        .expect("a second connection that does not wait");
    let version: i64 = other
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("a second connection reads the open store");
    assert_eq!(version, 5, "what the log held is read");
    drop(other);
    store.generations().expect("a read");
    drop(store);
    let closed = store_files(&state);
    assert!(
        closed.log.is_none() && !closed.index_is_there,
        "the closed store's log was copied into its file and removed: {closed:?}"
    );
    assert_eq!(
        closed.main[60..64],
        5u32.to_be_bytes(),
        "what the log held is in the file"
    );
}

/// A store this build accepts is put in write-ahead mode once it is read, and it is closed as
/// every store of this build is: its log is copied into the main file and removed.
#[test]
fn an_accepted_store_in_rollback_journal_mode_goes_to_write_ahead_mode_and_is_closed_checkpointed()
{
    let (_root, state) = state_directory();
    a_store_with_an_upload_in_flight(&state);
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    let mode: String = connection
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .expect("the store leaves write-ahead mode");
    assert_eq!(mode, "delete");
    drop(connection);
    assert_eq!(store_files(&state).main[18..20], [1, 1]);

    let store = BackupStore::open(&state).expect("a store at this build's version is accepted");
    let held = store_files(&state);
    assert_eq!(
        held.main[18..20],
        [2, 2],
        "an accepted store is in write-ahead mode"
    );
    // A read opens the log, which is the file a close that does not checkpoint leaves behind.
    store.generations().expect("a read");
    assert!(
        store_files(&state).log.is_some(),
        "the open store reads through a log"
    );
    drop(store);
    let closed = store_files(&state);
    assert!(
        closed.log.is_none() && !closed.index_is_there,
        "the closed store's log was copied into its file and removed: {closed:?}"
    );
}

/// One object of a backup store's schema and the SHA-256 of the statement that made it, in the
/// form the pin below is written in.
fn pinned_form(schema: &[(String, String)]) -> Vec<(String, String)> {
    schema
        .iter()
        .map(|(object, statement)| {
            let digest = kr_cbor::sha256(statement.as_bytes());
            let hex = digest.iter().map(|byte| format!("{byte:02x}")).collect();
            (object.clone(), hex)
        })
        .collect()
}

/// The schema of a backup store at version 9, object by object and in the order a store lists
/// them, each with the SHA-256 of the exact statement a store holds for it.
///
/// This is the text the build that writes version 9 must make a new store hold, character for
/// character: a store that records 9 is opened only when its schema is exactly this, and SQLite
/// keeps a trigger's body as it was written, so the same rule in other spacing, a comment or
/// another message is another schema and is refused. A change to anything here is a change to
/// version 9, which the builds that read it ahead refuse, and takes version 10 instead.
const VERSION_9_SCHEMA: &[(&str, &str)] = &[
    (
        "index one_publication_per_generation",
        "7786eaf51c9c50f8643a277f88e201a46c79079c6d3f3ace5a487e685d61053b",
    ),
    (
        "table generation_sources",
        "0b80d275dfdff07abe49a288f93e29dc9225f6a0d5c78b4c84c907896fed6fe3",
    ),
    (
        "table generations",
        "19ed28d39ad835086a0dcd496f19ed270ef21a74e5200d1e7e3b81431701490a",
    ),
    (
        "table host_backup",
        "ab8ff36d43f82ae23c9c9a0ccd1d56f959a8420c717f79f29b9581c673b2a495",
    ),
    (
        "table objects",
        "ed6f987660f9749c095bba57b10fbe07d389c46e2129d8e1d11d5018adab3a55",
    ),
    (
        "table outbox",
        "df7f649cefce9989a576157c0bbec8273a1155046e7a0f4f2df9c1db59725862",
    ),
    (
        "table privacy_fences",
        "44ab854c0b470f806cb684761c3d85d1b45b468496266a51cea7fe9a33bcaad8",
    ),
    (
        "table privacy_obligations",
        "1e02bc105c6c321322295860594ee1524886eddde44786e2b060ac136395ddae",
    ),
    (
        "table privacy_requests",
        "58efbab3c852166da1c4a9f8c2dd4cf205f42b79ddc4718075a8209ac24185b3",
    ),
    (
        "table privacy_state",
        "a76f9f9592f154873a438e4b5372308da5887523483cfa367c71d5b461983485",
    ),
    (
        "table releases",
        "b688a13790f71fedce6be13b472e3a45ac9368d8c38fbecf931667755578faf9",
    ),
    (
        "table schema_version",
        "af5fdeeb7fc90d39ee8ae43ff26fe45eba29b8525579d2112a2c4161555c26b5",
    ),
    (
        "table uploads",
        "ef0a2409751d9f2e393ba2238ac0b45ba75dbcd497b0672589d287169d406837",
    ),
    (
        "table writers",
        "05cfb353004895a735bd00b773d3436015329ce2accc41b50d938cc1437f2d9e",
    ),
    (
        "trigger a_deletion_asked_for_is_never_taken_back",
        "472a17e66f0f5b9bf183e94a83e37fd39f7068e158e4f37749bf72ff35f5aac3",
    ),
    (
        "trigger a_deletion_asked_for_keeps_what_it_is",
        "38be1743e151744bc75162b149ac74da99dbed63678fc613774438e9fcca0b80",
    ),
    (
        "trigger a_deletion_is_asked_for_once",
        "1275935df8e51de8d1d77ef9e9b2498e965f173e40106aea60228c4a3975faec",
    ),
    (
        "trigger a_fence_is_not_replaced_while_it_is_owed",
        "52f40d29ebbf33afa237695ef24947189415b3942b470e88ec0a77ec326b24d4",
    ),
    (
        "trigger a_fence_keeps_its_obligations",
        "f4d9fb8159178a7290fefc778c92dcebb69ea5d32bc323dd4700775afe877b80",
    ),
    (
        "trigger a_fence_keeps_the_generation_it_was_raised_at",
        "2555bfc0f2f43bb57248b4b914b1da92d17ec9dc276e33d04432fdcf8f31f32e",
    ),
    (
        "trigger a_fence_with_obligations_is_not_deleted",
        "21218ceb33e7f2840ecd05a3727149c8c450bb080a676944dc0140bd4dfc3c1d",
    ),
    (
        "trigger a_finished_attempt_keeps_its_outcome",
        "e6c8362c34cc5b4de3586d5fb07765aa0bc0fc7bbcd2c7b560a1786a30e74df2",
    ),
    (
        "trigger a_generation_is_never_replaced",
        "45dc6399c10cd9df43bbe1166117375404c2ddfc9cb0abbeebc6ec3edc4e071d",
    ),
    (
        "trigger a_generation_keeps_the_archive_it_is_of",
        "48396b78d8bc83aaa65d333b9810b2afa610840267ae52c8d16ab9cbd24d8048",
    ),
    (
        "trigger a_generation_keeps_what_it_was_admitted_under",
        "20997a5e5ca170402162251c2862671f17905678799105d2b8dd2de6c5f60d95",
    ),
    (
        "trigger a_publication_ends_as_accepted_only_once_it_is_held",
        "bed568129d44b6cab6d8ed8b0701991c5dda25c643602699f845c4c65fa8ad87",
    ),
    (
        "trigger a_publication_is_written_accepted_only_once_it_is_held",
        "3c253212441edb79282cfc585c0b55c86069b3f9b290dcadaf72da1cb41da6e1",
    ),
    (
        "trigger a_released_fence_takes_no_obligation",
        "01b429811d120dd26d151ffbbf2e59d25d05a0dc1be854fcd206fcc58013623d",
    ),
    (
        "trigger a_removed_staged_copy_never_returns",
        "0d6ce14206d88dee0377f9f38fdc07a92ff224930941edecff9432c01d1efb8e",
    ),
    (
        "trigger a_replacement_starts_its_count_at_nothing",
        "9d875c1a631921500152f80ee709fe9522a592460e1278b4b22b63fe94b37af8",
    ),
    (
        "trigger a_setup_is_never_deleted",
        "3b919956363c1e58f14e1adcdf9885763e8d942b5b97d079cdd036603cafdfc0",
    ),
    (
        "trigger a_setup_of_one_archive_keeps_what_it_recorded",
        "9aa0b7a33a7c63441d3e8dd53aae79d7a518a0b79d415554c7a0bda4f0e1dbfd",
    ),
    (
        "trigger an_acknowledged_part_is_never_withdrawn",
        "07bd56bd735e6ba676b4b3a5f814ea8eef7785942c81f6693f59e3359f0d2589",
    ),
    (
        "trigger an_acknowledgement_is_never_withdrawn",
        "8f2eb5b26cd7f32a16e2190d2eba2fdc3422f1e4e96f9be32faa160a42b1f2c1",
    ),
    (
        "trigger an_attempt_ends_as_stopped_only_once_that_is_written_down",
        "0a4583e2d349eedf017bd0f06e0e246fa8ed2d747fc1fbda383a2042b960ad3a",
    ),
    (
        "trigger an_attempt_ends_as_what_it_was",
        "1f41279e53ef98549fa12aa87f14f40b5ecf4d6750ca8a2dabb22079304466db",
    ),
    (
        "trigger an_attempt_is_never_replaced",
        "57e4eb207166ef22fec69fd12db2e9218f42094eeee148c9bd4951fe4ab5a29d",
    ),
    (
        "trigger an_attempt_is_written_stopped_only_once_that_is_written_down",
        "5068ac5cf25b50179d92a9c3db3ebc175f41a7ac7d4fed00c02051bb63c16f6f",
    ),
    (
        "trigger an_attempt_keeps_the_executor_it_left_with",
        "09a1cd1c83ad9c665b21aa05a5af027cfe6e7a58562c0dacc8764c5e4f3c0383",
    ),
    (
        "trigger an_attempt_keeps_what_it_is",
        "364cecaa0b25192641ba1928956171f12dcc43af2dc265511c109fb6f52ca5e1",
    ),
    (
        "trigger an_attempt_never_goes_back_in_hand",
        "c78a7c053e40d97a1286f25dbcad96680ce780cfaaadd498c080f4fff7e554b6",
    ),
    (
        "trigger an_attempt_still_owed_an_answer_is_not_deleted",
        "da4522f8837b2023bf65224318101fd3a40242f3cd5027f5b4aa97c700eac83c",
    ),
    (
        "trigger an_object_a_service_holds_takes_no_upload",
        "62471c6686431fd2e689f4c026f7c2900ab3d93eb512ae3ef16bbea13f4c0150",
    ),
    (
        "trigger an_object_another_generation_names_is_not_deleted",
        "ce792cf5543d8017708eb842558a2b0040715bad5bb0ba1287d21c916fb4da83",
    ),
    (
        "trigger an_object_is_never_replaced",
        "ec5359d10de92bf0d822bcf57ae49414037954ff8175e82835e2d5294d8f68d5",
    ),
    (
        "trigger an_object_keeps_what_it_is",
        "7983d76228e586fed9b04aae96addad7faab780cd1bb7ec71b18363386da91e1",
    ),
    (
        "trigger an_object_this_host_asked_to_delete_is_named_no_more",
        "4a25606f8c0427109aefa7826ddd9eb7797e4ed67848992702d93803fd43757e",
    ),
    (
        "trigger an_obligation_is_never_replaced",
        "6e56874dbafa7299ae89fd4a37b043d1d4435a4d95ff5431d6d7e3288f06405b",
    ),
    (
        "trigger an_obligation_keeps_the_fence_it_was_written_under",
        "5ccf47523f7e9b9785d1662c2546accc974d4fa7064ac822c1657ebfc1fc246d",
    ),
    (
        "trigger an_obligation_keeps_what_it_is_owed_for",
        "52758528f08e49f104120a13a3a223e329f9008117fc50ede3bf1e64c06c2f6d",
    ),
    (
        "trigger an_upload_ends_as_accepted_only_once_its_objects_are_held",
        "ea48851ccfefa69b37c878d18abdb67e8e8a948cf1170e182085c81a30a4cfd2",
    ),
    (
        "trigger an_upload_is_never_replaced",
        "c7176086e7e77fca1a5605a0fb4facaed6f9219eda83779b22278449dab82d6f",
    ),
    (
        "trigger an_upload_is_written_accepted_only_once_its_objects_are_held",
        "6678336f9417e06cc27c2e93e5aea3595c527ed298d49f3aaea4c520c615175f",
    ),
    (
        "trigger an_upload_keeps_what_it_is",
        "3c024471933147b2d59c452bc866aedda251561b49a13872c51bf8eb49d63dbf",
    ),
    (
        "trigger cleanup_naming_an_open_attempt_is_not_deleted",
        "6e56b5e5bd0172e4eba60cf76a595310d104f8cbac9c2e1a04b411abe8587498",
    ),
    (
        "trigger only_an_object_of_a_generation_no_publication_can_name_is_deleted",
        "20b83f94e176daaa91f66d2d6852becf63063351262678b3b28257adb290c454",
    ),
    (
        "trigger production_never_resumes",
        "be85b1057ecf2d6f9e6499030f8aa32e7d8ef4610523f2a62d402cd299b89683",
    ),
    (
        "trigger remote_evidence_is_never_withdrawn",
        "702f6a7b6104ace3d86f202d66a25e1337bfed57fdabe573fa8b4ef2fbe53a8e",
    ),
    (
        "trigger the_count_of_one_archive_never_goes_down",
        "d981ecc100f3e0fc9449d799d3755fa0cca873497e35848d7130bc99f0fa5daa",
    ),
    (
        "trigger the_privacy_generation_never_moves_backwards",
        "269aa765fe554bb3a7ba42de9958c2eb2a43c3f78a22ee1f01669f159877933d",
    ),
    (
        "trigger what_a_generation_was_made_from_is_not_rewritten",
        "96a7e9e3e5697ed8e8e728964944879a4b5378f485fe883dd9f277afee5bf430",
    ),
];

/// KR-REQ-24.29: what the reader accepts as a store at version 9 is pinned, so the build that
/// writes version 9 cannot write a schema this reader refuses. The schema the reader derives and
/// the schema a store at 9 holds on disk are both the pin.
#[test]
fn the_schema_of_version_9_is_the_pin_the_build_that_writes_it_is_held_to() {
    let pin: Vec<(String, String)> = VERSION_9_SCHEMA
        .iter()
        .map(|(object, digest)| ((*object).to_owned(), (*digest).to_owned()))
        .collect();
    let derived = pinned_form(&definition_of_version_9().expect("version 9's schema"));
    assert_eq!(
        derived, pin,
        "the schema the reader accepts at version 9 is not the pinned one; the pin as it is now:\n{derived:#?}"
    );

    let (_root, state) = state_directory();
    a_store_with_an_upload_in_flight(&state);
    as_version_9(&state);
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    let held = pinned_form(&schema_text(&connection));
    assert_eq!(
        held, pin,
        "a store that holds version 9 is not the pinned schema"
    );
}

/// The pin, in the form `pinned_form` makes.
fn the_pin() -> Vec<(String, String)> {
    VERSION_9_SCHEMA
        .iter()
        .map(|(object, digest)| ((*object).to_owned(), (*digest).to_owned()))
        .collect()
}

/// The rule for which generation's objects are deleted as a store at version 8 holds it.
const VERSION_8_RELEASE_RULE: &str = "
                 CREATE TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted
                 BEFORE INSERT ON releases
                 WHEN NOT EXISTS (SELECT 1 FROM generations
                                   WHERE archive_id = NEW.archive_id
                                     AND backup_generation = NEW.backup_generation
                                     AND ((production = 'cancelled' AND remote = 'unknown')
                                          OR (production IN ('complete', 'cancelled')
                                              AND remote = 'published')))
                 BEGIN
                     SELECT RAISE(ABORT, 'only an object of a generation whose production ended \
                                          with its outcome unknown, or of a published generation \
                                          whose production is over, is deleted');
                 END;";

/// Writes a store back to the schema the build before the one that writes version 9 wrote: this
/// build's with the rule for which generation's objects are deleted as version 8 has it, at
/// version 8.
fn as_version_8(state: &std::path::Path) {
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .execute_batch(&format!(
            "DROP TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted;
             {VERSION_8_RELEASE_RULE}
             UPDATE schema_version SET version = 8;"
        ))
        .expect("the store is written back to version 8");
    assert_eq!(schema_version(&connection), 8);
    assert_ne!(
        pinned_form(&schema_text(&connection)),
        the_pin(),
        "a store at version 8 is not the pinned schema"
    );
}

/// KR-REQ-24.29: the build that writes version 9 makes a new store hold exactly the pinned schema,
/// object by object, and records 9. The pin is compared with what the store holds on disk, not
/// with the text the build derives from its own definition, which starts from the same text.
#[test]
#[ignore = "runs once this build writes version 9"]
fn a_new_store_the_build_writes_is_the_pinned_schema_at_version_9() {
    let (_root, state) = state_directory();
    drop(BackupStore::open(&state).expect("a new store"));
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    assert_eq!(schema_version(&connection), 9);
    assert_eq!(SCHEMA_VERSION, 9);
    assert_eq!(
        pinned_form(&schema_text(&connection)),
        the_pin(),
        "a new store is not the pinned schema"
    );
}

/// KR-REQ-24.29: a store the previous build wrote, at version 8, 7 or 6, is brought forward to
/// exactly the pinned schema at version 9, once, and keeps what it recorded.
#[test]
#[ignore = "runs once this build writes version 9"]
fn a_store_of_an_earlier_version_is_brought_to_the_pinned_schema_at_version_9_and_keeps_what_it_recorded()
 {
    for (version, written_back) in [
        (8, as_version_8 as fn(&std::path::Path)),
        (7, as_version_7),
        (6, as_version_6),
    ] {
        let (_root, state) = state_directory();
        let (member, upload) = a_store_with_an_upload_in_flight(&state);
        let first = BackupGeneration::new(1);
        let (generations, attempts, objects) = {
            let store = BackupStore::open(&state).expect("the backup store");
            (
                store.generations().expect("a read"),
                store.attempts().expect("a read"),
                store.objects(archive_id(), first).expect("a read"),
            )
        };
        written_back(&state);

        let opened = BackupStore::open(&state);
        assert!(
            opened.is_ok(),
            "a version-{version} store is brought forward: {:?}",
            opened.as_ref().err()
        );
        let mut store = opened.expect("opened");
        assert_eq!(store.generations().expect("a read"), generations);
        assert_eq!(store.attempts().expect("a read"), attempts);
        assert_eq!(store.objects(archive_id(), first).expect("a read"), objects);
        store
            .record_upload(upload, archive_id(), first, member, "upload-one")
            .expect("the brought-forward store takes a row");
        drop(store);

        let connection =
            rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
        assert_eq!(schema_version(&connection), 9, "from version {version}");
        assert_eq!(
            pinned_form(&schema_text(&connection)),
            the_pin(),
            "a store brought forward from version {version} is not the pinned schema"
        );
        drop(connection);

        // Once: the next open finds this build's store and takes it as it is.
        BackupStore::open(&state).expect("the store opens again");
    }
}

/// A store at version 8 that holds something this build does not define is refused as any other
/// store is, and the step that would have brought it forward leaves it exactly as it was.
#[test]
#[ignore = "runs once this build writes version 9"]
fn a_version_8_store_holding_a_rule_this_build_never_wrote_is_refused_and_left_at_version_8() {
    let (_root, state) = state_directory();
    a_store_with_an_upload_in_flight(&state);
    as_version_8(&state);
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .execute_batch(
            "CREATE TRIGGER sqliteXforget AFTER INSERT ON writers
             BEGIN
                 DELETE FROM outbox WHERE status = 'terminal';
             END;",
        )
        .expect("the added rule is written");
    let held = schema_text(&connection);
    drop(connection);

    let message = match BackupStore::open(&state) {
        Ok(_) => panic!("a version-8 store holding a rule this build never wrote was opened"),
        Err(refusal) => refusal.to_string(),
    };
    assert!(
        message.contains("sqliteXforget"),
        "the refusal says what this build does not define: {message}"
    );
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    assert_eq!(schema_version(&connection), 8);
    assert_eq!(
        schema_text(&connection),
        held,
        "the step left the store as it found it"
    );
}

/// A store at version 8 that `change` altered, what opening it said, and the schema `change` gave it.
struct ChangedVersion8 {
    _root: tempfile::TempDir,
    state: std::path::PathBuf,
    held: Vec<(String, String)>,
    refusal: Option<String>,
}

/// Makes a store at version 8, changes it with `change`, and opens it.
fn a_version_8_store_changed_by(change: &str) -> ChangedVersion8 {
    let (root, state) = state_directory();
    a_store_with_an_upload_in_flight(&state);
    as_version_8(&state);
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    connection
        .execute_batch(change)
        .expect("the version-8 store is changed");
    let held = schema_text(&connection);
    drop(connection);
    let refusal = BackupStore::open(&state)
        .err()
        .map(|refusal| refusal.to_string());
    ChangedVersion8 {
        _root: root,
        state,
        held,
        refusal,
    }
}

/// The store `changed` made is at version 8 with the schema `change` gave it, as it was found.
fn the_step_left_the_changed_store_as_it_found_it(changed: &ChangedVersion8) {
    let connection =
        rusqlite::Connection::open(changed.state.join("backup.sqlite")).expect("the backup store");
    assert_eq!(schema_version(&connection), 8);
    assert_eq!(
        schema_text(&connection),
        changed.held,
        "the step left the store as it found it"
    );
}

/// A store at version 8 that has no rule for which generation's objects are deleted is refused and
/// left: the step that replaces that rule does not write one over a store that never had it.
#[test]
#[ignore = "runs once this build writes version 9"]
fn a_version_8_store_without_the_rule_for_which_objects_are_deleted_is_refused_and_left_at_version_8()
 {
    let changed = a_version_8_store_changed_by(
        "DROP TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted;",
    );
    assert!(
        changed.refusal.is_some(),
        "a version-8 store without its deletion rule was opened"
    );
    assert!(
        changed.refusal.as_deref().is_some_and(|message| message
            .contains("only_an_object_of_a_generation_no_publication_can_name_is_deleted")),
        "the refusal names the rule that is missing: {:?}",
        changed.refusal
    );
    the_step_left_the_changed_store_as_it_found_it(&changed);
}

/// A store at version 8 whose rule of that name admits more than version 8's is refused and left:
/// the step that replaces the rule does not write the rule of version 9 over one it did not read.
#[test]
#[ignore = "runs once this build writes version 9"]
fn a_version_8_store_whose_rule_for_which_objects_are_deleted_is_another_text_is_refused_and_left_at_version_8()
 {
    let changed = a_version_8_store_changed_by(
        "DROP TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted;
         CREATE TRIGGER only_an_object_of_a_generation_no_publication_can_name_is_deleted
         BEFORE INSERT ON releases
         WHEN NOT EXISTS (SELECT 1 FROM generations
                           WHERE archive_id = NEW.archive_id
                             AND backup_generation = NEW.backup_generation)
         BEGIN
             SELECT RAISE(ABORT, 'a generation this host admitted is deleted');
         END;",
    );
    assert!(
        changed.refusal.is_some(),
        "a version-8 store whose deletion rule is another text was opened"
    );
    assert!(
        changed.refusal.as_deref().is_some_and(|message| message
            .contains("only_an_object_of_a_generation_no_publication_can_name_is_deleted")),
        "the refusal names the rule that is not version 8's: {:?}",
        changed.refusal
    );
    the_step_left_the_changed_store_as_it_found_it(&changed);
}

/// KR-REQ-24.29: a store holds what a deletion of one object's ciphertext may be asked of by its
/// generation's state. Version 8 admits a generation whose outcome is unknown and one that is
/// published; version 9 admits one more, a generation whose production was cancelled with
/// ciphertext at a service and no descriptor published, and no other.
#[test]
fn version_9_admits_a_deletion_of_a_cancelled_objects_generation_and_version_8_does_not() {
    // (production, remote, version 8 admits, version 9 admits)
    let states: [(&str, &str, bool, bool); 9] = [
        ("cancelled", "objects", false, true),
        ("producing", "objects", false, false),
        ("complete", "objects", false, false),
        ("cancelled", "none", false, false),
        ("cancelled", "unknown", true, true),
        ("cancelled", "published", true, true),
        ("complete", "published", true, true),
        ("producing", "published", false, false),
        ("producing", "unknown", false, false),
    ];
    for version in [8, 9] {
        let host = Host::open();
        let connection =
            rusqlite::Connection::open(host.state.join("backup.sqlite")).expect("the backup store");
        for (index, (production, remote, _, _)) in states.iter().enumerate() {
            let generation = index as u64 + 1;
            host.admit(generation, &[64]);
            connection
                .execute(
                    "UPDATE generations SET production = ?2, remote = ?3
                      WHERE backup_generation = ?1",
                    rusqlite::params![generation as i64, production, remote],
                )
                .expect("the generation is in the state");
        }
        drop(connection);
        if version == 9 {
            as_version_9(&host.state);
        }
        let connection =
            rusqlite::Connection::open(host.state.join("backup.sqlite")).expect("the backup store");
        for (index, (production, remote, at_8, at_9)) in states.iter().enumerate() {
            let generation = index as u64 + 1;
            let asked = connection.execute(
                "INSERT INTO releases (archive_id, backup_generation, object_id, asked_at_ms)
                 VALUES (?1, ?2, ?3, 1)",
                rusqlite::params![
                    archive_id().get().as_bytes().as_slice(),
                    generation as i64,
                    member_of(generation, 0).get().as_bytes().as_slice(),
                ],
            );
            let expected = if version == 8 { *at_8 } else { *at_9 };
            assert_eq!(
                asked.is_ok(),
                expected,
                "version {version}, production {production}, remote {remote}: {asked:?}"
            );
            if let Err(refusal) = asked {
                assert!(
                    refusal
                        .to_string()
                        .contains("only an object of a generation"),
                    "the rule is what refused it: {refusal}"
                );
            }
        }
    }
}

/// A host whose store is at version 9 and holds two generations whose production was cancelled
/// after the service acknowledged their ciphertext, and a deletion of every object of the first
/// that was asked before the host last stopped.
fn a_host_that_asked_a_deletion_of_a_cancelled_objects_generation() -> Host {
    let host = Host::open();
    host.set_up();
    host.admit(1, &[64]);
    host.admit(2, &[64]);
    // Production of both was cancelled after the service acknowledged their ciphertext.
    rusqlite::Connection::open(host.state.join("backup.sqlite"))
        .expect("the backup store")
        .execute_batch(
            "UPDATE outbox SET status = 'terminal', outcome = 'cancelled', settled_at_ms = 5200;
             UPDATE generations SET production = 'cancelled', remote = 'objects';",
        )
        .expect("both generations are cancelled with ciphertext at the service");
    as_version_9(&host.state);
    // The host asked the service to delete every object of generation 1.
    let asked = rusqlite::Connection::open(host.state.join("backup.sqlite"))
        .expect("the backup store")
        .execute(
            "INSERT INTO releases (archive_id, backup_generation, object_id, asked_at_ms)
             SELECT archive_id, backup_generation, object_id, 50000 FROM objects
              WHERE backup_generation = 1",
            [],
        )
        .expect("version 9's rule admits it");
    assert_eq!(asked, 2, "a member and the manifest");
    host
}

/// KR-REQ-24.29: a deletion asked of a generation whose production was cancelled with ciphertext
/// at a service and no descriptor published is sent by the next pass after a restart, once, and
/// the generation nobody asked for is left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_asked_of_a_cancelled_objects_generation_is_sent_after_a_restart_once() {
    let mut host = a_host_that_asked_a_deletion_of_a_cancelled_objects_generation();
    let (mut uploader, _) = host.restart(60_000).await;
    passes(&mut uploader, 61_000).await;
    assert_eq!(deletions(&host), 2, "the member and the manifest");
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert!(object.released_at_ms.is_some(), "the service answered");
    }
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(2))
        .expect("a read")
    {
        assert!(object.deletion_asked_at_ms.is_none(), "nobody asked for it");
    }
    passes(&mut uploader, 62_000).await;
    assert_eq!(deletions(&host), 2, "nothing is sent twice");
}

/// The listing's copy of one generation.
fn listed_copy(host: &Host, generation: u64) -> kr_worker::privacy::Exported {
    privacy(&host.service)
        .exported()
        .expect("a list")
        .into_iter()
        .find(|copy| {
            copy.reference
                .ends_with(&format!("generation {generation}"))
        })
        .expect("the generation is listed")
}

/// KR-REQ-24.29, a data-loss claim: the person's deletion of a generation whose production was
/// cancelled with ciphertext at a service and no descriptor published is accepted and carried to
/// the service, and one whose production is not over is refused with nothing written and nothing
/// sent. The control is the first half: the same store accepts the cancelled one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_deletes_a_cancelled_objects_generation_and_not_one_still_producing() {
    let mut host = Host::open();
    host.set_up();
    host.admit(1, &[64]);
    host.admit(2, &[64]);
    rusqlite::Connection::open(host.state.join("backup.sqlite"))
        .expect("the backup store")
        .execute_batch(
            "UPDATE outbox SET status = 'terminal', outcome = 'cancelled', settled_at_ms = 5200
              WHERE backup_generation = 1;
             UPDATE generations SET production = 'cancelled', remote = 'objects'
              WHERE backup_generation = 1;
             UPDATE generations SET remote = 'objects' WHERE backup_generation = 2;",
        )
        .expect("generation 1 is cancelled and generation 2 still produces, both with ciphertext");
    as_version_9(&host.state);
    let (mut uploader, _) = host.restart(60_000).await;

    let cancelled = listed_copy(&host, 1);
    assert!(cancelled.deletable, "{cancelled:?}");
    assert_eq!(
        cancelled.kind,
        "backup object ciphertext, no archive was published from it"
    );
    let producing = listed_copy(&host, 2);
    assert!(!producing.deletable, "{producing:?}");
    assert!(
        producing
            .kind
            .ends_with("this host cannot ask for its removal"),
        "{producing:?}"
    );

    // The one whose production is not over is refused, and nothing of it is written or sent.
    match host.service.ask_deletion(
        archive_id(),
        BackupGeneration::new(2),
        TimestampMs::new(61_000),
        &|write| write(),
    ) {
        Err(ControllerError::Refused { detail, .. }) => assert!(
            detail.contains("its production is not over"),
            "the reason is the generation's state: {detail}"
        ),
        other => panic!("a generation still producing was asked: {other:?}"),
    }
    assert!(
        host.service
            .objects(archive_id(), BackupGeneration::new(2))
            .expect("a read")
            .iter()
            .all(|object| object.deletion_asked_at_ms.is_none()),
        "nothing was written down for generation 2"
    );
    passes(&mut uploader, 61_500).await;
    assert_eq!(deletions(&host), 0, "nothing was sent");

    // The control: the cancelled one is accepted, carried to the service and listed as deleted.
    let unconfirmed = host
        .service
        .ask_deletion(
            archive_id(),
            BackupGeneration::new(1),
            TimestampMs::new(62_000),
            &|write| write(),
        )
        .expect("the person's deletion is accepted");
    assert_eq!(unconfirmed, 2, "the member and the manifest");
    passes(&mut uploader, 62_500).await;
    assert_eq!(deletions(&host), 2);
    assert!(
        host.service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .iter()
            .all(|object| object.released_at_ms.is_some()),
        "the service answered for every object"
    );
    assert_eq!(
        host.service
            .objects(archive_id(), BackupGeneration::new(2))
            .expect("a read")
            .len(),
        2,
        "generation 2 is untouched"
    );
}

/// KR-REQ-24.29, a data-loss claim: a generation whose publication left this host is not deleted
/// as one no publication can name, even when a late acknowledgement of an object has turned what
/// the store says a service holds from "unknown" back to "ciphertext only". The descriptor that
/// left may still land and name those objects. The control is a generation of the same store whose
/// production was cancelled before any publication left: it is accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_generation_whose_publication_left_is_not_deleted_as_one_no_publication_can_name() {
    let mut host = Host::open();
    host.set_up();
    let upload = host.admit(1, &[64]);
    host.service
        .note_dispatched(upload, EXECUTOR, TimestampMs::new(6_000))
        .expect("the upload leaves");
    let objects = host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read");
    for object in &objects {
        host.service
            .note_object_uploaded(
                upload,
                archive_id(),
                BackupGeneration::new(1),
                object.object_id,
                TimestampMs::new(6_100),
            )
            .expect("the object is held");
    }
    host.service
        .note_attempt_accepted(upload, TimestampMs::new(6_200))
        .expect("the upload is over");
    let publication = host
        .service
        .outbox()
        .expect("a read")
        .into_iter()
        .find(|attempt| attempt.step == Step::Publish)
        .expect("the publication is enqueued")
        .sequence;
    host.service
        .note_dispatched(publication, EXECUTOR, TimestampMs::new(6_300))
        .expect("the descriptor leaves this host");
    host.service
        .note_attempt_stopped(publication, TimestampMs::new(6_400))
        .expect("the publication was never answered");
    assert_eq!(host.generation(1).remote, Remote::Unknown);
    // A late acknowledgement of an object, after the publication left and stopped.
    host.service
        .note_object_uploaded(
            upload,
            archive_id(),
            BackupGeneration::new(1),
            objects[0].object_id,
            TimestampMs::new(6_500),
        )
        .expect("the repeated acknowledgement is recorded");
    let record = host.generation(1);
    assert_eq!(record.production, Production::Cancelled);
    assert_eq!(
        record.remote,
        Remote::Objects,
        "the store now says only ciphertext is held"
    );

    // The control: a generation cancelled with ciphertext before any publication left.
    host.admit(2, &[64]);
    rusqlite::Connection::open(host.state.join("backup.sqlite"))
        .expect("the backup store")
        .execute_batch(
            "UPDATE outbox SET status = 'terminal', outcome = 'cancelled', settled_at_ms = 6600
              WHERE backup_generation = 2;
             UPDATE generations SET production = 'cancelled', remote = 'objects'
              WHERE backup_generation = 2;",
        )
        .expect("generation 2 is cancelled with ciphertext at the service");
    as_version_9(&host.state);
    host.restart(60_000).await;

    match host.service.ask_deletion(
        archive_id(),
        BackupGeneration::new(1),
        TimestampMs::new(61_000),
        &|write| write(),
    ) {
        Err(ControllerError::Refused { detail, .. }) => assert!(
            detail.contains("a publication of that generation left this host"),
            "the reason is that a descriptor left: {detail}"
        ),
        other => panic!("a generation whose publication left was asked: {other:?}"),
    }
    assert!(!listed_copy(&host, 1).deletable);
    assert!(
        host.service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .iter()
            .all(|object| object.deletion_asked_at_ms.is_none()),
        "nothing was written down for generation 1"
    );
    host.service
        .ask_deletion(
            archive_id(),
            BackupGeneration::new(2),
            TimestampMs::new(62_000),
            &|write| write(),
        )
        .expect("the control is accepted");
}

/// KR-REQ-24.29, a data-loss claim: over a store at version 8, which is what this build writes, a
/// generation holding ciphertext at a service and no published descriptor is listed as one this
/// host cannot delete, whether its production was cancelled or is still going, and a person's
/// deletion of it is refused with nothing written and nothing sent. Version 8's rule refuses the
/// write of a deletion of such a generation, so the list must not offer one.
///
/// Remove this case when this build writes version 9: the generation is then deletable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_generation_holding_only_ciphertext_in_a_version_8_store_is_not_deletable_and_its_deletion_is_refused()
 {
    let mut host = Host::open();
    host.set_up();
    host.admit(1, &[64]);
    host.admit(2, &[64]);
    rusqlite::Connection::open(host.state.join("backup.sqlite"))
        .expect("the backup store")
        .execute_batch(
            "UPDATE outbox SET status = 'terminal', outcome = 'cancelled', settled_at_ms = 5200
              WHERE backup_generation = 1;
             UPDATE generations SET production = 'cancelled', remote = 'objects'
              WHERE backup_generation = 1;
             UPDATE generations SET remote = 'objects' WHERE backup_generation = 2;",
        )
        .expect("generation 1 is cancelled and generation 2 still produces, both with ciphertext");
    let (mut uploader, _) = host.restart(60_000).await;

    for generation in [1, 2] {
        let copy = listed_copy(&host, generation);
        assert!(!copy.deletable, "{copy:?}");
        assert!(
            copy.kind.ends_with("this host cannot ask for its removal"),
            "{copy:?}"
        );
        match host.service.ask_deletion(
            archive_id(),
            BackupGeneration::new(generation),
            TimestampMs::new(61_000),
            &|write| write(),
        ) {
            Err(ControllerError::Refused { detail, .. }) => assert!(
                detail.contains("cannot delete it"),
                "generation {generation} is refused because this version cannot delete it: {detail}"
            ),
            other => panic!("generation {generation} was asked: {other:?}"),
        }
        assert!(
            host.service
                .objects(archive_id(), BackupGeneration::new(generation))
                .expect("a read")
                .iter()
                .all(|object| object.deletion_asked_at_ms.is_none()),
            "nothing was written down for generation {generation}"
        );
    }
    passes(&mut uploader, 61_500).await;
    assert_eq!(deletions(&host), 0, "nothing was sent");
}

/// A deletion is written down before it is asked for, once, and the store decides it from its own
/// state: only for an object of a generation whose outcome is unknown, once a newer generation of
/// its archive is published, while privacy mode holds no fence, and only when no other generation
/// this host records names the object, whatever that generation's state. Its answer is written
/// once, nothing changes or takes either back, no generation admitted afterwards names that
/// object, and a restart reads both back.
#[test]
fn a_deletion_is_asked_for_once_only_for_what_no_other_generation_names_and_never_unsaid() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    let writer = producer.writer.key_id();
    // Two generations, each naming an object of its own and the same encrypted manifest.
    let first = [stage(1, "a.cbor", b"one")];
    let second = [stage(2, "b.cbor", b"two")];
    let (one, two) = {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation");
        service
            .enrol_writer(writer, archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let mut admitted = Vec::new();
        for (generation, objects) in [(1, &first), (2, &second)] {
            let attempt = service
                .admit(
                    &producer.seal(generation, objects),
                    objects,
                    writer,
                    TimestampMs::new(5_000 + generation),
                )
                .expect("the generation is admitted")
                .sequence;
            service
                .note_dispatched(attempt, EXECUTOR, TimestampMs::new(5_100))
                .expect("its upload leaves");
            admitted.push(attempt);
        }
        (admitted[0], admitted[1])
    };
    let (generation_one, generation_two) = (BackupGeneration::new(1), BackupGeneration::new(2));
    let (own, shared) = (object_id(1), object_id(0xf0));
    {
        let mut store = BackupStore::open(&state).expect("the backup store");
        // A generation still producing has nothing deleted.
        let producing =
            store.note_deletion_asked(archive_id(), generation_one, own, TimestampMs::new(6_000));
        assert!(
            matches!(producing, Err(ControllerError::InvalidArgument(_))),
            "{producing:?}"
        );
        // Nor one whose outcome is unknown while no newer generation is published: its
        // publication may still land.
        store
            .note_attempt_stopped(one, TimestampMs::new(6_100))
            .expect("its upload stops");
        store
            .cancel_production(
                archive_id(),
                generation_one,
                "given up",
                TimestampMs::new(6_100),
            )
            .expect("its production ends");
        let unpassed =
            store.note_deletion_asked(archive_id(), generation_one, own, TimestampMs::new(6_200));
        assert!(
            matches!(unpassed, Err(ControllerError::InvalidArgument(_))),
            "{unpassed:?}"
        );
        let unasked = store.note_object_released(
            archive_id(),
            generation_one,
            own,
            true,
            TimestampMs::new(6_300),
        );
        assert!(
            matches!(unasked, Err(ControllerError::InvalidArgument(_))),
            "an answer to a deletion never asked for: {unasked:?}"
        );
    }

    // A newer generation is published, naming objects of its own only: the manifest the first two
    // share stays theirs alone.
    {
        let service = BackupService::open(&state).expect("the service opens again");
        service
            .reconcile(TimestampMs::new(6_400))
            .expect("the startup reconciliation");
        let third = [stage(3, "c.cbor", b"three")];
        let upload = service
            .admit(
                &producer.seal_with_manifest(3, &third, object_id(0xf3)),
                &third,
                writer,
                TimestampMs::new(6_500),
            )
            .expect("the generation is admitted")
            .sequence;
        service
            .note_dispatched(upload, EXECUTOR, TimestampMs::new(6_600))
            .expect("its upload leaves");
        let publication = dispatch_publication(
            &service,
            upload,
            BackupGeneration::new(3),
            TimestampMs::new(6_700),
        );
        service
            .note_published(
                publication,
                PrivacyGeneration::new(0),
                TimestampMs::new(6_800),
            )
            .expect("the service holds it");
    }

    let mut store = BackupStore::open(&state).expect("the backup store");
    // An object only the unknown generation names may be deleted now; the manifest the second
    // generation, still producing, names too may not.
    store
        .note_deletion_asked(archive_id(), generation_one, own, TimestampMs::new(7_000))
        .expect("an object only it names may be deleted");
    let named = store.note_deletion_asked(
        archive_id(),
        generation_one,
        shared,
        TimestampMs::new(7_000),
    );
    assert!(
        matches!(named, Err(ControllerError::Refused { .. })),
        "{named:?}"
    );

    // Asked for once: asking again after an unanswered request writes nothing new, and the answer
    // is written once.
    store
        .note_deletion_asked(archive_id(), generation_one, own, TimestampMs::new(8_000))
        .expect("asked again");
    store
        .note_object_released(
            archive_id(),
            generation_one,
            own,
            true,
            TimestampMs::new(9_000),
        )
        .expect("the answer is written down");
    store
        .note_object_released(
            archive_id(),
            generation_one,
            own,
            true,
            TimestampMs::new(10_000),
        )
        .expect("the same answer again changes nothing");

    // A generation whose upload stopped with its outcome unknown goes on producing, and has
    // nothing deleted while it does, even with a newer generation published and an object of its
    // own.
    store
        .note_attempt_stopped(two, TimestampMs::new(11_000))
        .expect("its upload stops");
    assert_eq!(
        store
            .generation(archive_id(), generation_two)
            .expect("a read")
            .map(|record| (record.production, record.remote)),
        Some((Production::Producing, Remote::Unknown))
    );
    let still_producing = store.note_deletion_asked(
        archive_id(),
        generation_two,
        object_id(2),
        TimestampMs::new(11_050),
    );
    assert!(
        matches!(still_producing, Err(ControllerError::InvalidArgument(_))),
        "{still_producing:?}"
    );

    // Nor is the manifest deleted once the second generation ends with its outcome unknown too:
    // that outcome may still be a publication the service holds, naming the manifest.
    store
        .cancel_production(
            archive_id(),
            generation_two,
            "given up",
            TimestampMs::new(11_000),
        )
        .expect("its production ends");
    let still_named = store.note_deletion_asked(
        archive_id(),
        generation_one,
        shared,
        TimestampMs::new(12_000),
    );
    assert!(
        matches!(still_named, Err(ControllerError::Refused { .. })),
        "{still_named:?}"
    );

    let deletions =
        |store: &BackupStore| -> Vec<(BackupObjectId, Option<TimestampMs>, Option<TimestampMs>)> {
            store
                .objects(archive_id(), generation_one)
                .expect("a read")
                .into_iter()
                .map(|object| {
                    (
                        object.object_id,
                        object.deletion_asked_at_ms,
                        object.released_at_ms,
                    )
                })
                .collect()
        };
    let expected = vec![
        (
            own,
            Some(TimestampMs::new(7_000)),
            Some(TimestampMs::new(9_000)),
        ),
        (shared, None, None),
    ];
    assert_eq!(deletions(&store), expected);
    drop(store);

    // No generation admitted afterwards names an object this host asked to delete, and while
    // privacy mode holds a fence nothing is asked for.
    {
        let service = BackupService::open(&state).expect("the service opens again");
        service
            .reconcile(TimestampMs::new(13_000))
            .expect("the startup reconciliation");
        let again = [stage(1, "a.cbor", b"one again")];
        let reused = service.admit(
            &producer.seal(4, &again),
            &again,
            writer,
            TimestampMs::new(13_000),
        );
        assert!(
            matches!(reused, Err(ControllerError::InvalidArgument(_))),
            "{reused:?}"
        );
        assert!(
            service
                .generation(archive_id(), BackupGeneration::new(4))
                .expect("a read")
                .is_none()
        );
        // Accepted and not yet raised: this host is at the same privacy generation, and privacy
        // mode already holds.
        service
            .accept_privacy_request(PrivacyGeneration::new(1), TimestampMs::new(14_000))
            .expect("privacy mode is asked for");
    }
    let mut store = BackupStore::open(&state).expect("the backup store");
    let fenced = store.note_deletion_asked(
        archive_id(),
        generation_two,
        object_id(2),
        TimestampMs::new(15_000),
    );
    assert!(
        matches!(fenced, Err(ControllerError::Refused { .. })),
        "{fenced:?}"
    );
    // Nor is a deletion written down before privacy mode sent again under it.
    let resent =
        store.note_deletion_asked(archive_id(), generation_one, own, TimestampMs::new(15_000));
    assert!(
        matches!(resent, Err(ControllerError::Refused { .. })),
        "{resent:?}"
    );
    drop(store);

    // Nothing that writes to the database changes or takes back a deletion, or names its object.
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    for statement in [
        "UPDATE releases SET asked_at_ms = 1",
        "UPDATE releases SET released_at_ms = 1",
        "UPDATE releases SET released_at_ms = NULL",
        "DELETE FROM releases",
        "INSERT INTO releases (archive_id, backup_generation, object_id, asked_at_ms)
         SELECT archive_id, backup_generation, object_id, 1 FROM releases",
        "INSERT INTO objects (archive_id, backup_generation, object_id, encrypted_hash,
                              encrypted_len, staged_path, local_state)
         SELECT archive_id, 2, object_id, encrypted_hash, encrypted_len, 'x', 'present'
           FROM objects WHERE object_id = X'01010101010101010101010101010101'",
    ] {
        assert!(connection.execute_batch(statement).is_err(), "{statement}");
    }
    drop(connection);

    // A restart reads both back.
    let store = BackupStore::open(&state).expect("the store opens again");
    assert_eq!(deletions(&store), expected);
}

// ---------------------------------------------------------------------------------------------
// The uploader: the outbox carried to managed storage and the backup manifest.
// ---------------------------------------------------------------------------------------------

/// One part, as the storage service cuts every object.
const PART: usize = 8 * 1024 * 1024;

/// A plaintext whose ciphertext is two parts.
const TWO_PARTS: usize = PART + 4096;

/// A plaintext whose ciphertext is three parts.
const THREE_PARTS: usize = 2 * PART + 4096;

/// How long after it was signed a request can still be admitted: two freshness windows.
const ADMISSIBLE_MS: u64 = 2 * kr_protocol::service::SERVICE_REQUEST_FRESHNESS_MS;

/// A request that reached the scripted service.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    Status,
    Create(BackupObjectId),
    Part(String, u32),
    Complete(String),
    Abort(String),
    Publish(BackupGeneration),
    Fetch(BackupGeneration),
    Delete(BackupObjectId),
}

/// The requests a fault can be scripted for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Create,
    Part,
    Complete,
    Abort,
    Publish,
    Fetch,
    Delete,
}

/// What the scripted service does with one request it was told to fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// It never arrives, and the caller hears nothing back.
    Dropped,
    /// It is carried out, and its answer never reaches the caller.
    Lost,
    /// It is refused as not permitted, and nothing is done.
    Forbidden,
    /// It arrives and is never answered, and nothing is done: the caller waits for as long as it
    /// is willing to.
    Hang,
    /// A publication or a deletion on its way that has not reached the service: the caller waits
    /// for as long as it is willing to, and the request arrives only when the test delivers it.
    Delayed,
}

/// Where one upload the scripted service created has got to.
#[derive(Clone, Debug)]
enum Held {
    Open,
    Completed(UploadCompleted),
    Abandoned,
}

#[derive(Debug)]
struct ScriptedUpload {
    archive_id: ArchiveId,
    backup_generation: BackupGeneration,
    object_id: BackupObjectId,
    table: PartTable,
    hash: Digest256,
    declared: u64,
    parts: BTreeMap<u32, Vec<u8>>,
    held: Held,
}

#[derive(Debug, Default)]
struct Scripted {
    backup_off: bool,
    deleted: BTreeSet<ArchiveId>,
    uploads: BTreeMap<String, ScriptedUpload>,
    stored: BTreeMap<(ArchiveId, BackupObjectId), Vec<u8>>,
    /// Objects deleted, whose names are free again.
    tombstoned: BTreeSet<(ArchiveId, BackupObjectId)>,
    times_stored: BTreeMap<(ArchiveId, BackupObjectId), u32>,
    times_written: BTreeMap<(String, u32), u32>,
    published: BTreeMap<(ArchiveId, BackupGeneration), BackupGenerationPublication>,
    /// Publications on their way that have not reached the service.
    in_flight: Vec<BackupGenerationPublication>,
    /// Deletions on their way that have not reached the service.
    deletions_in_flight: Vec<(ArchiveId, BackupObjectId)>,
    asked: Vec<Asked>,
    faults: Vec<(Kind, usize, Fault)>,
    sent: BTreeMap<Kind, usize>,
    created: u64,
    /// The daily snapshots the account records, when a test changes them from the default.
    daily_snapshots: Option<u32>,
}

/// What the scripted service runs when a part reaches it, before it takes the part.
type PartHook = Box<dyn FnMut(u32) + Send>;

/// What the scripted service runs when any request reaches it, before it takes the request.
type AskedHook = Box<dyn FnMut(&Asked) + Send>;

/// Managed storage and the backup manifest, answering as the service does, held in memory.
///
/// An object's identity stays live while an upload of it is open or it is stored. A part sent
/// again is answered as the part the service holds, a completion asked for again with the result
/// it gave, and a publication sent again as a duplicate; a publication is held to its writer's
/// signature, and a deleted collection takes neither an upload nor a publication. A collection
/// takes no generation at or below the newest it has held, whatever order publications arrive in,
/// and a fetch of the newest is answered with the highest generation it holds. A deletion makes a
/// stored object a tombstone and frees its name; one of an object it holds none of is answered as
/// the storage client answers the service's `NOT_FOUND`.
struct Web {
    writer: AuthorisationKey,
    writer_key_id: KeyId,
    state: Mutex<Scripted>,
    on_part: Mutex<Option<PartHook>>,
    on_asked: Mutex<Option<AskedHook>>,
}

impl std::fmt::Debug for Web {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Web").finish_non_exhaustive()
    }
}

fn refused(code: ErrorCode, message: &str) -> ClientError {
    ClientError::Refused {
        error: ProtocolError::new(code, message),
        retry_after_seconds: None,
        action: UserAction::Nothing,
        service_code: None,
        alternatives: Default::default(),
    }
}

fn unanswered() -> ClientError {
    ClientError::Host(ProtocolError::new(
        ErrorCode::OutcomeUnknown,
        "the answer did not arrive",
    ))
}

fn not_scripted() -> ClientError {
    refused(ErrorCode::UnsupportedCapability, "not scripted")
}

fn account() -> StoragePrincipal {
    StoragePrincipal::Account("account-one".to_owned())
}

fn collection(archive: ArchiveId) -> CollectionSummary {
    CollectionSummary {
        archive_id: archive,
        checkpoint_generation: 1,
        generations: Vec::new(),
        bytes: 0,
        allowance_bytes: None,
    }
}

/// What a caller hears about a request the scripted service was told to fail, or else its answer.
fn answered<T>(
    fault: Option<Fault>,
    take: impl FnOnce() -> kr_client::Result<T>,
) -> kr_client::Result<T> {
    match fault {
        Some(Fault::Dropped) => Err(unanswered()),
        Some(Fault::Forbidden) => Err(refused(
            ErrorCode::PermissionDenied,
            "not permitted this time",
        )),
        Some(Fault::Lost) => {
            let _ = take();
            Err(unanswered())
        }
        // A request told to hang or to be delayed never gets here: it waits first.
        Some(Fault::Hang | Fault::Delayed) | None => take(),
    }
}

impl Web {
    fn new(writer: AuthorisationKey, writer_key_id: KeyId) -> Self {
        Self {
            writer,
            writer_key_id,
            state: Mutex::default(),
            on_part: Mutex::new(None),
            on_asked: Mutex::new(None),
        }
    }

    fn scripted(&self) -> std::sync::MutexGuard<'_, Scripted> {
        self.state.lock().expect("the scripted service")
    }

    /// Fails the `nth` request of one kind, counting from one, the way `fault` says.
    fn fail(&self, kind: Kind, nth: usize, fault: Fault) {
        self.scripted().faults.push((kind, nth, fault));
    }

    fn when_a_part_arrives(&self, hook: impl FnMut(u32) + Send + 'static) {
        *self.on_part.lock().expect("the hook") = Some(Box::new(hook));
    }

    /// Runs `hook` as each request reaches the service, before the service takes it.
    fn when_asked(&self, hook: impl FnMut(&Asked) + Send + 'static) {
        *self.on_asked.lock().expect("the hook") = Some(Box::new(hook));
    }

    fn turn_backup_off(&self) {
        self.scripted().backup_off = true;
    }

    /// The account console deletes an archive's collection.
    fn delete_collection(&self, archive: ArchiveId) {
        self.scripted().deleted.insert(archive);
    }

    /// Every open upload's lifetime runs out, which frees the identity of the object it carried.
    fn expire_uploads(&self) {
        for upload in self.scripted().uploads.values_mut() {
            if matches!(upload.held, Held::Open) {
                upload.held = Held::Abandoned;
            }
        }
    }

    fn asked(&self) -> Vec<Asked> {
        self.scripted().asked.clone()
    }

    fn count(&self, which: impl Fn(&Asked) -> bool) -> usize {
        self.scripted()
            .asked
            .iter()
            .filter(|asked| which(asked))
            .count()
    }

    /// The part numbers that reached the service under one upload, in the order they arrived.
    fn parts_of(&self, upload: &str) -> Vec<u32> {
        self.scripted()
            .asked
            .iter()
            .filter_map(|asked| match asked {
                Asked::Part(id, number) if id == upload => Some(*number),
                _ => None,
            })
            .collect()
    }

    fn stored_bytes(&self, object: BackupObjectId) -> Option<Vec<u8>> {
        self.scripted().stored.get(&(archive_id(), object)).cloned()
    }

    fn stored_objects(&self) -> usize {
        self.scripted().stored.len()
    }

    /// Makes the service hold a publication it was never sent, as a generation another copy of
    /// this host's state published would be.
    fn hold(&self, publication: BackupGenerationPublication) {
        let descriptor = &publication.payload.descriptor;
        self.scripted().published.insert(
            (descriptor.archive_id, descriptor.backup_generation),
            publication,
        );
    }

    fn publication(&self, generation: u64) -> Option<BackupGenerationPublication> {
        self.scripted()
            .published
            .get(&(archive_id(), BackupGeneration::new(generation)))
            .cloned()
    }

    /// Asserts that the service stored every object once and wrote every part once.
    fn stored_once(&self) {
        let state = self.scripted();
        assert!(
            state.times_stored.values().all(|times| *times == 1),
            "objects stored: {:?}",
            state.times_stored
        );
        assert!(
            state.times_written.values().all(|times| *times == 1),
            "parts written: {:?}",
            state.times_written
        );
    }

    /// Asserts that nothing but a read reached the service twice.
    fn nothing_asked_twice(&self) {
        let asked = self.asked();
        let mut seen = BTreeSet::new();
        for request in asked
            .iter()
            .filter(|request| !matches!(request, Asked::Status | Asked::Fetch(_)))
        {
            assert!(
                seen.insert(format!("{request:?}")),
                "{request:?} reached the service twice: {asked:?}"
            );
        }
        self.stored_once();
    }

    /// Counts one request of `kind`, notes it unless it has not arrived, and returns the fault
    /// scripted for it.
    fn arriving(&self, kind: Kind, asked: Asked) -> Option<Fault> {
        if let Some(hook) = self.on_asked.lock().expect("the hook").as_mut() {
            hook(&asked);
        }
        let mut state = self.scripted();
        let scripted = &mut *state;
        let sent = scripted.sent.entry(kind).or_default();
        *sent += 1;
        let nth = *sent;
        let fault = scripted
            .faults
            .iter()
            .position(|(which, at, _)| *which == kind && *at == nth)
            .map(|index| scripted.faults.remove(index).2);
        if !matches!(fault, Some(Fault::Dropped | Fault::Delayed)) {
            scripted.asked.push(asked);
        }
        fault
    }

    /// The publications on their way reach the service now, in the order they were sent, and
    /// each is answered as the service answers it then.
    fn deliver_late(&self) -> Vec<kr_client::Result<ArchiveAnswer<Published>>> {
        let late = std::mem::take(&mut self.scripted().in_flight);
        late.iter()
            .map(|publication| {
                self.scripted().asked.push(Asked::Publish(
                    publication.payload.descriptor.backup_generation,
                ));
                self.take_publication(publication)
            })
            .collect()
    }

    /// The deletions on their way reach the service now, in the order they were sent, and each is
    /// answered as the service answers it then: by the object's name.
    fn deliver_late_deletions(&self) -> Vec<kr_client::Result<ObjectDeleted>> {
        let late = std::mem::take(&mut self.scripted().deletions_in_flight);
        late.iter()
            .map(|(archive, object)| {
                self.scripted().asked.push(Asked::Delete(*object));
                self.take_deletion(*archive, *object)
            })
            .collect()
    }

    /// The publication a fetch of the archive's newest generation is answered with.
    fn newest(&self) -> Option<BackupGenerationPublication> {
        self.find_generation(archive_id(), None)
            .expect("a fetch")
            .map(|fetched| fetched.publication)
    }

    fn take_create(&self, upload: &NewUpload) -> kr_client::Result<ArchiveAnswer<UploadCreated>> {
        let mut state = self.scripted();
        let scripted = &mut *state;
        if scripted.deleted.contains(&upload.archive_id) {
            return Ok(ArchiveAnswer::CollectionDeleted);
        }
        if scripted.backup_off {
            return Err(refused(
                ErrorCode::PermissionDenied,
                "backup storage is off for this account",
            ));
        }
        let identity = (upload.archive_id, upload.object_id);
        let live = scripted.stored.contains_key(&identity)
            || scripted.uploads.values().any(|held| {
                (held.archive_id, held.object_id) == identity
                    && !matches!(held.held, Held::Abandoned)
            });
        if live {
            return Err(refused(
                ErrorCode::PermissionDenied,
                "that object of that archive is already being uploaded or already stored",
            ));
        }
        let Some(table) = PartTable::for_total(upload.total_bytes) else {
            return Err(refused(
                ErrorCode::InvalidArgument,
                "no part table cuts that total",
            ));
        };
        scripted.created += 1;
        let upload_id = format!("upload-{}", scripted.created);
        scripted.uploads.insert(
            upload_id.clone(),
            ScriptedUpload {
                archive_id: upload.archive_id,
                backup_generation: upload.backup_generation,
                object_id: upload.object_id,
                table,
                hash: upload.encrypted_object_hash,
                declared: upload.declared_max_bytes,
                parts: BTreeMap::new(),
                held: Held::Open,
            },
        );
        Ok(ArchiveAnswer::Done(UploadCreated {
            upload_id: UploadId::new(upload_id).expect("an upload identity"),
            table,
            reserved_bytes: upload.declared_max_bytes,
            expires_at: "2026-09-25T18:00:00.000Z".to_owned(),
            principal: account(),
        }))
    }

    fn take_part(
        &self,
        upload_id: &UploadId,
        number: u32,
        bytes: &[u8],
    ) -> kr_client::Result<ArchiveAnswer<PartStored>> {
        let mut state = self.scripted();
        let scripted = &mut *state;
        let Some(upload) = scripted.uploads.get_mut(upload_id.as_str()) else {
            return Ok(ArchiveAnswer::UploadGone);
        };
        match upload.held {
            Held::Abandoned => return Ok(ArchiveAnswer::UploadGone),
            Held::Completed(_) => {
                return Err(refused(
                    ErrorCode::PermissionDenied,
                    "that upload is stored and takes no part",
                ));
            }
            Held::Open => {}
        }
        let Some(range) = upload.table.part(number) else {
            return Err(refused(
                ErrorCode::InvalidArgument,
                "that upload has no such part",
            ));
        };
        if bytes.len() as u64 != range.end - range.start {
            return Err(refused(
                ErrorCode::InvalidArgument,
                "a part is the length its table gives it",
            ));
        }
        let duplicate = match upload.parts.get(&number) {
            Some(held) if held.as_slice() == bytes => true,
            Some(_) => {
                return Err(refused(
                    ErrorCode::PermissionDenied,
                    "that part was declared twice two ways",
                ));
            }
            None => {
                upload.parts.insert(number, bytes.to_vec());
                *scripted
                    .times_written
                    .entry((upload_id.as_str().to_owned(), number))
                    .or_default() += 1;
                false
            }
        };
        Ok(ArchiveAnswer::Done(PartStored {
            duplicate,
            parts_stored: u32::try_from(upload.parts.len()).expect("a count"),
            bytes_stored: upload.parts.values().map(|part| part.len() as u64).sum(),
        }))
    }

    fn take_completion(
        &self,
        upload_id: &UploadId,
        table: &PartTable,
    ) -> kr_client::Result<ArchiveAnswer<UploadCompleted>> {
        let mut state = self.scripted();
        let scripted = &mut *state;
        let Some(upload) = scripted.uploads.get_mut(upload_id.as_str()) else {
            return Ok(ArchiveAnswer::UploadGone);
        };
        if scripted.deleted.contains(&upload.archive_id) {
            return Ok(ArchiveAnswer::CollectionDeleted);
        }
        match &upload.held {
            Held::Abandoned => return Ok(ArchiveAnswer::UploadGone),
            Held::Completed(completed) => {
                return Ok(ArchiveAnswer::Done(UploadCompleted {
                    duplicate: true,
                    ..completed.clone()
                }));
            }
            Held::Open => {}
        }
        if *table != upload.table {
            return Err(refused(
                ErrorCode::InvalidArgument,
                "that is not the upload's part table",
            ));
        }
        let mut whole = Vec::new();
        for number in 1..=upload.table.part_count() {
            let Some(part) = upload.parts.get(&number) else {
                return Err(refused(
                    ErrorCode::InvalidArgument,
                    "not every part of the upload is here",
                ));
            };
            whole.extend_from_slice(part);
        }
        if Digest256::from_bytes(kr_cbor::sha256(&whole)) != upload.hash {
            return Err(refused(
                ErrorCode::InvalidArgument,
                "the object is not the hash its upload declared",
            ));
        }
        let completed = UploadCompleted {
            duplicate: false,
            archive_id: upload.archive_id,
            backup_generation: upload.backup_generation,
            object: StoredObject {
                object_id: upload.object_id,
                encrypted_object_hash: upload.hash,
                encrypted_len: whole.len() as u64,
            },
            committed_bytes: whole.len() as u64,
            stored_at: "2026-09-25T17:00:00.000Z".to_owned(),
        };
        upload.held = Held::Completed(completed.clone());
        let identity = (upload.archive_id, upload.object_id);
        scripted.stored.insert(identity, whole);
        *scripted.times_stored.entry(identity).or_default() += 1;
        Ok(ArchiveAnswer::Done(completed))
    }

    fn take_deletion(
        &self,
        archive_id: ArchiveId,
        object_id: BackupObjectId,
    ) -> kr_client::Result<ObjectDeleted> {
        let mut state = self.scripted();
        let identity = (archive_id, object_id);
        let already = if state.stored.remove(&identity).is_some() {
            state.tombstoned.insert(identity);
            false
        } else if state.tombstoned.contains(&identity) {
            true
        } else {
            return Err(ClientError::Refused {
                error: ProtocolError::new(
                    ErrorCode::UnknownSession,
                    "the service holds no stored object under that identity",
                ),
                retry_after_seconds: None,
                action: UserAction::Nothing,
                service_code: None,
                alternatives: Default::default(),
            });
        };
        Ok(ObjectDeleted {
            already,
            deleted_at: "2026-09-25T17:00:00.000Z".to_owned(),
            purge_after: "2026-10-02T17:00:00.000Z".to_owned(),
            retained_bytes: 0,
            retention: RetentionPolicy {
                daily_snapshots: 30,
                tombstone_days: 7,
                provider_recovery_days: 30,
            },
        })
    }

    fn take_abandonment(
        &self,
        upload_id: &UploadId,
    ) -> kr_client::Result<ArchiveAnswer<UploadAborted>> {
        let mut state = self.scripted();
        let Some(upload) = state.uploads.get_mut(upload_id.as_str()) else {
            return Ok(ArchiveAnswer::UploadGone);
        };
        if matches!(upload.held, Held::Completed(_)) {
            return Err(refused(
                ErrorCode::PermissionDenied,
                "that upload is stored; delete the object instead",
            ));
        }
        upload.held = Held::Abandoned;
        Ok(ArchiveAnswer::Done(UploadAborted {
            cleaned: true,
            released_bytes: Some(upload.declared),
        }))
    }

    fn take_publication(
        &self,
        publication: &BackupGenerationPublication,
    ) -> kr_client::Result<ArchiveAnswer<Published>> {
        let transcript = kr_crypto::sign::SigningTranscript::from_canonical_bytes(
            kr_protocol::archive::BACKUP_PUBLICATION_DOMAIN,
            publication
                .payload
                .signing_input()
                .expect("a publication input"),
        )
        .expect("a transcript");
        if publication.payload.writer_key_id != self.writer_key_id
            || kr_crypto::sign::verify(&self.writer, &transcript, &publication.signature).is_err()
        {
            return Err(refused(
                ErrorCode::PermissionDenied,
                "that record was not signed by the key that carried it",
            ));
        }
        let descriptor = &publication.payload.descriptor;
        let mut state = self.scripted();
        let scripted = &mut *state;
        if scripted.deleted.contains(&descriptor.archive_id) {
            return Ok(ArchiveAnswer::CollectionDeleted);
        }
        let key = (descriptor.archive_id, descriptor.backup_generation);
        let duplicate = match scripted.published.get(&key) {
            Some(held) if held == publication => true,
            Some(_) => {
                return Err(refused(
                    ErrorCode::PermissionDenied,
                    "that generation is published with other content",
                ));
            }
            None => {
                // The collection's checkpoint: the newest generation it has ever held. Nothing
                // here drops a publication, so the newest one held is that checkpoint.
                let checkpoint = scripted
                    .published
                    .keys()
                    .filter(|(archive, _)| *archive == descriptor.archive_id)
                    .map(|(_, generation)| *generation)
                    .max();
                if checkpoint.is_some_and(|newest| descriptor.backup_generation <= newest) {
                    return Err(refused(
                        ErrorCode::PermissionDenied,
                        "This collection has published that generation or a later one.",
                    ));
                }
                scripted.published.insert(key, publication.clone());
                false
            }
        };
        Ok(ArchiveAnswer::Done(Published {
            duplicate,
            generation: GenerationSummary {
                backup_generation: descriptor.backup_generation,
                encrypted_manifest_hash: descriptor.encrypted_manifest.encrypted_object_hash,
                descriptor_bytes: 0,
                recipients: u32::try_from(descriptor.manifest_key_wraps.len()).expect("a count"),
                published_at: "2026-09-25T17:00:00.000Z".to_owned(),
            },
            collection: collection(descriptor.archive_id),
            dropped: Vec::new(),
        }))
    }

    fn find_generation(
        &self,
        archive: ArchiveId,
        generation: Option<BackupGeneration>,
    ) -> kr_client::Result<Option<FetchedGeneration>> {
        let state = self.scripted();
        let found = match generation {
            Some(generation) => state.published.get(&(archive, generation)).cloned(),
            None => state
                .published
                .iter()
                .rev()
                .find(|((held, _), _)| *held == archive)
                .map(|(_, held)| held.clone()),
        };
        Ok(found.map(|publication| FetchedGeneration {
            publication,
            published_at: "2026-09-25T17:00:00.000Z".to_owned(),
            collection: collection(archive),
            current_writer: WriterSummary {
                writer_key_id: self.writer_key_id,
                writer_revision: 1,
                enrolled_at: "2026-09-25T16:00:00.000Z".to_owned(),
            },
        }))
    }
}

impl StorageService for Web {
    fn status(&self) -> ServiceFuture<'_, StorageStatus> {
        Box::pin(async move {
            let backup = {
                let mut state = self.scripted();
                state.asked.push(Asked::Status);
                if state.backup_off {
                    BackupState::Off
                } else {
                    BackupState::On
                }
            };
            let nothing = StorageUsage {
                objects: 0,
                bytes: 0,
            };
            Ok(StorageStatus {
                principal: account(),
                backup,
                retention_revision: 1,
                retention: RetentionPolicy {
                    daily_snapshots: self.scripted().daily_snapshots.unwrap_or(30),
                    tombstone_days: 30,
                    provider_recovery_days: 7,
                },
                stored: nothing,
                tombstoned: nothing,
                next_purge: None,
                uploading: nothing,
                reserved_bytes: 0,
                allowance_bytes: None,
                limits: StorageLimits {
                    part_size_bytes: PART as u64,
                    max_object_bytes: 1024 * 1024 * 1024,
                    max_parts: 128,
                    max_read_bytes: PART as u64,
                    upload_lifetime_seconds: 3_600,
                    outstanding_uploads: 16,
                },
            })
        })
    }

    fn set_retention<'a>(
        &'a self,
        _change: &'a RetentionChange,
    ) -> ServiceFuture<'a, RetentionAnswer> {
        Box::pin(async { Err(not_scripted()) })
    }

    fn create_upload<'a>(
        &'a self,
        upload: &'a NewUpload,
    ) -> ServiceFuture<'a, ArchiveAnswer<UploadCreated>> {
        Box::pin(async move {
            let fault = self.arriving(Kind::Create, Asked::Create(upload.object_id));
            answered(fault, || self.take_create(upload))
        })
    }

    fn upload_part<'a>(
        &'a self,
        upload_id: &'a UploadId,
        part: UploadPart<'a>,
    ) -> ServiceFuture<'a, ArchiveAnswer<PartStored>> {
        Box::pin(async move {
            if let Some(hook) = self.on_part.lock().expect("the hook").as_mut() {
                hook(part.number);
            }
            let fault = self.arriving(
                Kind::Part,
                Asked::Part(upload_id.as_str().to_owned(), part.number),
            );
            answered(fault, || self.take_part(upload_id, part.number, part.bytes))
        })
    }

    fn complete_upload<'a>(
        &'a self,
        upload_id: &'a UploadId,
        table: &'a PartTable,
    ) -> ServiceFuture<'a, ArchiveAnswer<UploadCompleted>> {
        Box::pin(async move {
            let fault = self.arriving(
                Kind::Complete,
                Asked::Complete(upload_id.as_str().to_owned()),
            );
            answered(fault, || self.take_completion(upload_id, table))
        })
    }

    fn abort_upload<'a>(
        &'a self,
        upload_id: &'a UploadId,
    ) -> ServiceFuture<'a, ArchiveAnswer<UploadAborted>> {
        Box::pin(async move {
            let fault = self.arriving(Kind::Abort, Asked::Abort(upload_id.as_str().to_owned()));
            answered(fault, || self.take_abandonment(upload_id))
        })
    }

    fn read_object(
        &self,
        _archive_id: ArchiveId,
        _object_id: BackupObjectId,
        _offset: u64,
        _length: u64,
    ) -> ServiceFuture<'_, ObjectRange> {
        Box::pin(async { Err(not_scripted()) })
    }

    fn delete_object(
        &self,
        archive_id: ArchiveId,
        object_id: BackupObjectId,
    ) -> ServiceFuture<'_, ObjectDeleted> {
        Box::pin(async move {
            let fault = self.arriving(Kind::Delete, Asked::Delete(object_id));
            if fault == Some(Fault::Delayed) {
                self.scripted()
                    .deletions_in_flight
                    .push((archive_id, object_id));
                std::future::pending::<()>().await;
            }
            answered(fault, || self.take_deletion(archive_id, object_id))
        })
    }
}

impl BackupManifestService for Web {
    fn enrol<'a>(&'a self, _record: &'a BackupWriterRecord) -> ServiceFuture<'a, Enrolled> {
        Box::pin(async { Err(not_scripted()) })
    }

    fn publish<'a>(
        &'a self,
        publication: &'a BackupGenerationPublication,
    ) -> ServiceFuture<'a, ArchiveAnswer<Published>> {
        Box::pin(async move {
            let fault = self.arriving(
                Kind::Publish,
                Asked::Publish(publication.payload.descriptor.backup_generation),
            );
            if fault == Some(Fault::Delayed) {
                self.scripted().in_flight.push(publication.clone());
            }
            if matches!(fault, Some(Fault::Hang | Fault::Delayed)) {
                std::future::pending::<()>().await;
            }
            answered(fault, || self.take_publication(publication))
        })
    }

    fn fetch<'a>(
        &'a self,
        archive_id: ArchiveId,
        generation: Option<BackupGeneration>,
        _checkpoint: Option<&'a GenerationCheckpoint>,
    ) -> ServiceFuture<'a, Option<FetchedGeneration>> {
        Box::pin(async move {
            let fault = self.arriving(Kind::Fetch, Asked::Fetch(generation.unwrap_or_default()));
            answered(fault, || self.find_generation(archive_id, generation))
        })
    }
}

/// Seals one generation with an encrypted manifest object of its own, as a producer names each.
fn seal_generation(
    producer: &Producer,
    generation: u64,
    objects: &[StagedObject],
) -> SealedArchive {
    let mut recipients = ArchiveRecipients::new(CollectionKind::Owned);
    assert!(recipients.add(*producer.device.public()));
    seal_archive(
        &producer.writer,
        &producer.sender,
        &recipients,
        &ArchivePlan {
            archive_id: archive_id(),
            backup_generation: BackupGeneration::new(generation),
            owner_device_id: owner_device(),
            manifest_object_id: object_id(
                0xe0 + u8::try_from(generation).expect("a small generation"),
            ),
            created_at_ms: TimestampMs::new(1_700_000_000_000),
        },
        objects,
    )
    .expect("a sealed archive")
}

/// The object identifier of one generation's member, by its place in the generation.
fn member_of(generation: u64, index: usize) -> BackupObjectId {
    object_id(u8::try_from(generation * 16 + index as u64).expect("a small generation"))
}

/// One host's backup service on the internal disk, the scripted service it uploads to, and the
/// writer that publishes what it produces.
struct Host {
    service: Arc<BackupService>,
    web: Arc<Web>,
    producer: Producer,
    state: std::path::PathBuf,
    _root: tempfile::TempDir,
}

impl Host {
    /// A host that has reconciled its store and enrolled its writer, as a daemon's is.
    fn open() -> Self {
        let (root, state) = state_directory();
        let service = Arc::new(BackupService::open(&state).expect("a backup service"));
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation");
        let producer = Producer::generate();
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let web = Arc::new(Web::new(
            *producer.writer.public(),
            producer.writer.key_id(),
        ));
        Self {
            service,
            web,
            producer,
            state,
            _root: root,
        }
    }

    /// Admits one generation whose members are plaintexts of these sizes, and returns the attempt
    /// that will upload it.
    fn admit(&self, generation: u64, sizes: &[usize]) -> u64 {
        self.try_admit(generation, sizes)
            .expect("the generation is admitted")
            .sequence
    }

    /// Admits one generation whose members are these objects, named here, of these plaintext sizes.
    fn admit_objects(&self, generation: u64, members: &[(BackupObjectId, usize)]) -> u64 {
        self.try_admit_objects(generation, members)
            .expect("the generation is admitted")
            .sequence
    }

    fn try_admit(&self, generation: u64, sizes: &[usize]) -> Result<Admitted, ControllerError> {
        let members: Vec<(BackupObjectId, usize)> = sizes
            .iter()
            .enumerate()
            .map(|(index, size)| (member_of(generation, index), *size))
            .collect();
        self.try_admit_objects(generation, &members)
    }

    fn try_admit_objects(
        &self,
        generation: u64,
        members: &[(BackupObjectId, usize)],
    ) -> Result<Admitted, ControllerError> {
        let objects: Vec<StagedObject> = members
            .iter()
            .enumerate()
            .map(|(index, (member, size))| {
                stage_object(
                    &ObjectSource {
                        object_id: *member,
                        filename: &format!("member-{index}.cbor"),
                        plaintext: &vec![0x5a; *size],
                    },
                    KeyRotation::INITIAL,
                )
                .expect("a staged object")
            })
            .collect();
        let sealed = seal_generation(&self.producer, generation, &objects);
        self.service.admit(
            &sealed,
            &objects,
            self.producer.writer.key_id(),
            TimestampMs::new(5_000 + generation),
        )
    }

    fn uploader(&self, now: u64) -> Uploader {
        self.uploader_asked_to_wait(now, Arc::new(Quiet::new(Arc::new(RealTimer))))
    }

    /// An uploader whose service may ask it to be left alone, as `quiet` records.
    fn uploader_asked_to_wait(&self, now: u64, quiet: Arc<Quiet>) -> Uploader {
        let storage: Arc<dyn StorageService> = self.web.clone();
        let manifest: Arc<dyn BackupManifestService> = self.web.clone();
        Uploader::new(
            Arc::clone(&self.service),
            storage,
            manifest,
            self.producer.writer.clone(),
            quiet,
            TimestampMs::new(now),
        )
    }

    /// Stops this host and starts it again as a daemon does: the store is opened again from disk,
    /// whatever an earlier uploader held in memory is gone, publications that were on their way are
    /// settled, and then the store is reconciled.
    async fn restart(&mut self, now: u64) -> (Uploader, Vec<Stepped>) {
        self.service = Arc::new(BackupService::open(&self.state).expect("the store opens again"));
        let mut uploader = self.uploader(now);
        let settled = uploader
            .settle(TimestampMs::new(now))
            .await
            .expect("publications that were on their way are settled");
        self.service
            .reconcile(TimestampMs::new(now))
            .expect("the startup reconciliation");
        (uploader, settled)
    }

    fn generation(&self, generation: u64) -> GenerationRecord {
        self.service
            .generation(archive_id(), BackupGeneration::new(generation))
            .expect("a read")
            .expect("the generation")
    }

    fn outcome(&self, sequence: u64) -> Option<AttemptOutcome> {
        self.service
            .attempts()
            .expect("a read")
            .into_iter()
            .find(|attempt| attempt.sequence == sequence)
            .expect("the attempt")
            .outcome
    }
}

/// Runs passes at one instant until a pass moves nothing on, and returns every step they took.
async fn passes(uploader: &mut Uploader, now: u64) -> Vec<Stepped> {
    let mut steps = Vec::new();
    for _ in 0..8 {
        let report = uploader.pass(TimestampMs::new(now)).await.expect("a pass");
        let moved = report
            .steps
            .iter()
            .any(|step| !matches!(step, Stepped::Waiting { .. }));
        steps.extend(report.steps);
        if !moved {
            break;
        }
    }
    steps
}

/// Steps one at a time until a step of the kind `until` names, and returns the steps taken.
async fn steps_until(uploader: &mut Uploader, now: u64, until: &str) -> Vec<Stepped> {
    let mut steps = Vec::new();
    loop {
        let step = uploader
            .step(TimestampMs::new(now))
            .await
            .expect("a step")
            .unwrap_or_else(|| panic!("the uploader ran out of steps before one {until}"));
        let reached = kind_of(&step) == until;
        steps.push(step);
        if reached {
            return steps;
        }
    }
}

fn kind_of(step: &Stepped) -> &'static str {
    match step {
        Stepped::Dispatched { .. } => "dispatched",
        Stepped::Created { .. } => "created",
        Stepped::Sent { .. } => "sent",
        Stepped::Stored { .. } => "stored",
        Stepped::Accepted { .. } => "accepted",
        Stepped::Published { .. } => "published",
        Stepped::Settled { .. } => "settled",
        Stepped::Abandoned { .. } => "abandoned",
        Stepped::Forgotten { .. } => "forgotten",
        Stepped::Unabandoned { .. } => "unabandoned",
        Stepped::Stopped { .. } => "stopped",
        Stepped::Unknown { .. } => "unknown",
        Stepped::Released { .. } => "released",
        Stepped::CollectionDeleted { .. } => "collection deleted",
        Stepped::Waiting { .. } => "waiting",
    }
}

fn kinds(steps: &[Stepped]) -> Vec<&'static str> {
    steps.iter().map(kind_of).collect()
}

/// The uploader's work runs on whatever thread a daemon's runtime gives it.
fn on_any_thread<T: Send>(work: T) -> T {
    work
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_generation_admitted_is_uploaded_part_by_part_and_published_once() {
    let host = Host::open();
    let upload = host.admit(1, &[TWO_PARTS, 64]);
    let mut uploader = host.uploader(10_000);
    let report = on_any_thread(uploader.pass(TimestampMs::new(10_000)))
        .await
        .expect("a pass");
    assert_eq!(report.idle, None);
    assert_eq!(
        kinds(&report.steps),
        [
            "dispatched",
            "created",
            "sent",
            "stored",
            "created",
            "sent",
            "stored",
            "created",
            "sent",
            "stored",
            "accepted",
            "dispatched",
            "published",
        ]
    );
    assert_eq!(
        report.steps[2],
        Stepped::Sent {
            sequence: upload,
            object_id: member_of(1, 0),
            parts: 2,
        },
        "the first member goes in two parts"
    );
    assert_eq!(
        report.describe().last().map(String::as_str),
        Some("backup attempt 2 published its generation")
    );

    // The service holds exactly the ciphertext this host staged, each object once and each part
    // once, and the publication it holds is the writer's, over the descriptor the generation was
    // sealed with, at the instant it was admitted.
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert!(object.is_acknowledged());
        assert_eq!(
            host.web.stored_bytes(object.object_id),
            Some(std::fs::read(&object.staged_path).expect("the staged ciphertext"))
        );
    }
    assert_eq!(host.web.stored_objects(), 3);
    assert_eq!(host.web.parts_of("upload-1"), [1, 2]);
    host.web.nothing_asked_twice();
    let record = host.generation(1);
    let publication = host
        .web
        .publication(1)
        .expect("the generation is published");
    assert_eq!(
        Some(publication.payload.descriptor),
        record
            .descriptor
            .as_deref()
            .map(|bytes| ArchiveDescriptor::from_canonical_bytes(bytes).expect("a descriptor"))
    );
    assert_eq!(publication.payload.published_at_ms, record.created_at_ms);

    // And the store says so: the generation is complete and published, every attempt was carried
    // by this uploader and accepted, and no upload is left in progress.
    assert_eq!(record.production, Production::Complete);
    assert_eq!(record.remote, Remote::Published);
    for attempt in host.service.attempts().expect("a read") {
        assert_eq!(attempt.executor.as_deref(), Some(UPLOADER));
        assert_eq!(attempt.outcome, Some(AttemptOutcome::Accepted));
    }

    // A pass with nothing to do asks the service nothing.
    let asked = host.web.asked().len();
    let idle = uploader
        .pass(TimestampMs::new(11_000))
        .await
        .expect("a pass");
    assert!(idle.steps.is_empty());
    assert_eq!(host.web.asked().len(), asked);
}

/// KR-REQ-20.07: an upload stopped part way goes on with the ciphertext already made. A process
/// can stop after any step. A restart settles what was on its way, reconciles, and goes on: every
/// generation finishes once, no request that was answered is sent again, and what the service
/// holds at the end is the ciphertext that was admitted, byte for byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_after_any_step_and_a_restart_finish_the_generation_once_with_nothing_sent_twice() {
    let uninterrupted = {
        let host = Host::open();
        host.admit(1, &[TWO_PARTS]);
        let mut uploader = host.uploader(10_000);
        let mut steps = Vec::new();
        while let Some(step) = uploader
            .step(TimestampMs::new(10_000))
            .await
            .expect("a step")
        {
            steps.push(step);
        }
        kinds(&steps)
    };
    assert_eq!(
        uninterrupted,
        [
            "dispatched",
            "created",
            "sent",
            "stored",
            "created",
            "sent",
            "stored",
            "accepted",
            "dispatched",
            "published",
        ]
    );

    for stopped_after in 0..uninterrupted.len() {
        let mut host = Host::open();
        host.admit(1, &[TWO_PARTS]);
        // The ciphertext as it was admitted, before any step is taken.
        let admitted: Vec<_> = host
            .service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .into_iter()
            .map(|object| {
                (
                    object.object_id,
                    std::fs::read(&object.staged_path).expect("the staged ciphertext"),
                )
            })
            .collect();
        {
            let mut uploader = host.uploader(10_000);
            for _ in 0..stopped_after {
                uploader
                    .step(TimestampMs::new(10_000))
                    .await
                    .expect("a step")
                    .expect("a step to take");
            }
        }
        let (mut uploader, settled) = host.restart(20_000).await;
        assert!(
            settled.is_empty(),
            "nothing was on its way after {stopped_after} steps"
        );
        passes(&mut uploader, 20_000).await;
        let late = passes(&mut uploader, 20_000 + ADMISSIBLE_MS).await;

        let record = host.generation(1);
        if stopped_after == uninterrupted.len() - 1 {
            // Stopped between the publication's dispatch and its send. Reconciliation wrote down an
            // outcome this host cannot establish, and once this host stopped asking about it the
            // attempt ended with that generation unknown: nothing is published again, and the next
            // generation carries the backup.
            assert_eq!(record.production, Production::Cancelled);
            assert_eq!(record.remote, Remote::Unknown);
            assert!(host.web.publication(1).is_none());
            assert_eq!(kinds(&late), ["unknown"]);
        } else {
            assert_eq!(
                record.production,
                Production::Complete,
                "stopped after {stopped_after} steps"
            );
            assert_eq!(
                record.remote,
                Remote::Published,
                "stopped after {stopped_after} steps"
            );
            assert!(
                late.is_empty(),
                "stopped after {stopped_after} steps: {late:?}"
            );
            for (object_id, ciphertext) in &admitted {
                assert_eq!(
                    host.web.stored_bytes(*object_id).as_ref(),
                    Some(ciphertext),
                    "the service holds the ciphertext that was admitted, after a stop after \
                     {stopped_after} steps"
                );
            }
        }
        assert!(
            host.service.outbox().expect("a read").is_empty(),
            "every attempt ended after a stop after {stopped_after} steps"
        );
        assert_eq!(host.web.stored_objects(), 2);
        host.web.nothing_asked_twice();
    }
}

/// A publication on its way when this host stopped is the one outcome a restart can leave unknown,
/// and it changes nothing newer. Reaching the service after the next generation is published, it
/// is refused, because the service takes no generation at or below the newest it has held; the
/// newer generation stays the one a fetch of the newest is answered with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_publication_that_lands_after_a_newer_generation_is_refused_and_hides_nothing() {
    for lands_first in [false, true] {
        let mut host = Host::open();
        host.admit(1, &[64]);
        host.web.fail(Kind::Publish, 1, Fault::Delayed);
        {
            let mut uploader = host.uploader(10_000);
            let stopped = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                uploader.pass(TimestampMs::new(10_000)),
            )
            .await;
            assert!(
                stopped.is_err(),
                "the host stopped while its publication was on its way"
            );
        }
        let (mut uploader, settled) = host.restart(20_000).await;
        assert!(settled.is_empty(), "the service does not hold it yet");
        assert_eq!(host.generation(1).remote, Remote::Unknown);

        if lands_first {
            // The control. Before a newer generation is published the service takes this same
            // publication, so what refuses it below is when it arrives, not what it is.
            let answers = host.web.deliver_late();
            assert!(
                matches!(answers.as_slice(), [Ok(ArchiveAnswer::Done(_))]),
                "{answers:?}"
            );
        }

        // The next generation carries the backup.
        host.admit(2, &[64]);
        passes(&mut uploader, 20_000).await;
        let record = host.generation(2);
        assert_eq!(record.production, Production::Complete, "{lands_first}");
        assert_eq!(record.remote, Remote::Published, "{lands_first}");
        let newer = host
            .web
            .publication(2)
            .expect("the next generation is published");

        if !lands_first {
            let answers = host.web.deliver_late();
            let [Err(ClientError::Refused { error, .. })] = answers.as_slice() else {
                panic!("the service took a publication older than one it holds: {answers:?}");
            };
            assert_eq!(error.code, ErrorCode::PermissionDenied);
            assert!(host.web.publication(1).is_none(), "nothing of it is held");
        }
        // Whenever it arrived, the newer generation is as it was published and is the newest.
        assert_eq!(host.web.publication(2).as_ref(), Some(&newer));
        assert_eq!(host.web.newest(), Some(newer), "{lands_first}");

        // This host sent it once and never again.
        passes(&mut uploader, 20_000 + ADMISSIBLE_MS).await;
        assert!(host.service.outbox().expect("a read").is_empty());
        host.web.nothing_asked_twice();
    }
}

/// An older generation this host is still publishing when the service already holds a newer one of
/// the same archive can never be published, since the service takes no generation at or below the
/// newest it has held. It ends once, naming the newer generation that carries its content, and its
/// publication is not sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_generation_the_service_has_passed_ends_once_and_is_not_sent_again() {
    let host = Host::open();
    host.admit(1, &[TWO_PARTS]);
    host.admit(2, &[64]);
    // The older generation's second part does not arrive, so the newer one is published first.
    host.web.fail(Kind::Part, 2, Fault::Dropped);
    let mut uploader = host.uploader(10_000);
    let steps = passes(&mut uploader, 10_000).await;
    assert_eq!(host.generation(2).remote, Remote::Published);
    let Some(reason) = steps.iter().find_map(|step| match step {
        Stepped::Stopped { reason, .. } => Some(reason),
        _ => None,
    }) else {
        panic!("the older generation did not end: {steps:?}");
    };
    assert!(
        reason.contains(&format!("generation 2 of archive {}", archive_id())),
        "{reason}"
    );
    assert!(reason.contains("carries its content"), "{reason}");

    let record = host.generation(1);
    assert_eq!(record.production, Production::Cancelled);
    assert_ne!(record.remote, Remote::Published);
    assert!(host.service.outbox().expect("a read").is_empty());
    assert!(host.web.publication(1).is_none());
    assert_eq!(host.web.newest(), host.web.publication(2));
    assert_eq!(
        host.web
            .count(|asked| *asked == Asked::Publish(BackupGeneration::new(1))),
        1,
        "refused once and not sent again"
    );
    // What it stored is given back, since no publication can name it; the newer generation keeps
    // everything.
    for (generation, kept) in [(1, false), (2, true)] {
        for object in host
            .service
            .objects(archive_id(), BackupGeneration::new(generation))
            .expect("a read")
        {
            assert_eq!(
                host.web.stored_bytes(object.object_id).is_some(),
                kept,
                "{object:?}"
            );
            assert_eq!(object.released_at_ms.is_none(), kept, "{object:?}");
        }
    }
    assert!(passes(&mut uploader, 11_000).await.is_empty());
}

/// Runs an uploader until it has dispatched the publication attempt `publication`, and stops there:
/// the process ends between the publication's dispatch and its send.
async fn stop_between_dispatch_and_send(host: &Host, publication: u64) {
    let mut uploader = host.uploader(10_000);
    loop {
        let step = uploader
            .step(TimestampMs::new(10_000))
            .await
            .expect("a step")
            .expect("a step to take");
        if matches!(step, Stepped::Dispatched { sequence } if sequence == publication) {
            return;
        }
    }
}

/// A crash between a publication's dispatch and its send leaves that generation unknown, and
/// unknown is never success. The store holds it cancelled with its outcome unknown, and each pass
/// after the restart names it unknown and says the next generation carries its content; only the
/// next generation is counted as a completed backup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_crash_a_generation_the_service_does_not_hold_is_reported_unknown_never_complete() {
    let mut host = Host::open();
    let publication = host.admit(1, &[64]) + 1;
    stop_between_dispatch_and_send(&host, publication).await;
    let (mut uploader, settled) = host.restart(20_000).await;
    assert!(settled.is_empty(), "the service does not hold it");

    let names_it_unknown = |lines: &[String]| {
        lines.iter().any(|line| {
            line.contains(&format!("backup generation 1 of archive {}", archive_id()))
                && line.contains("unknown")
                && line.contains("not a completed backup")
                && line.contains("not sent again")
                && line.contains("the next generation carries its content")
        })
    };
    let asking = uploader
        .pass(TimestampMs::new(20_000))
        .await
        .expect("a pass")
        .describe();
    assert!(names_it_unknown(&asking), "{asking:?}");
    let given_up = uploader
        .pass(TimestampMs::new(20_000 + ADMISSIBLE_MS))
        .await
        .expect("a pass");
    assert_eq!(kinds(&given_up.steps), ["unknown"]);
    let said = given_up.describe();
    assert!(names_it_unknown(&said), "{said:?}");
    for line in asking.iter().chain(&said) {
        assert!(!line.contains("published"), "{line}");
    }

    // The store never counts it: production is over without completing, what the service holds
    // is unknown, and the attempt stopped rather than being accepted.
    let record = host.generation(1);
    assert_eq!(record.production, Production::Cancelled);
    assert_eq!(record.remote, Remote::Unknown);
    assert_eq!(host.outcome(publication), Some(AttemptOutcome::Stopped));
    assert!(host.web.publication(1).is_none());

    // The next generation carries its content and is the one completed backup.
    host.admit(2, &[64]);
    let steps = passes(&mut uploader, 30_000 + ADMISSIBLE_MS).await;
    let published = format!(
        "backup attempt {} published its generation",
        publication + 2
    );
    assert!(
        steps.iter().any(|step| step.describe() == published),
        "{steps:?}"
    );
    let completed: Vec<u64> = host
        .service
        .generations()
        .expect("a read")
        .iter()
        .filter(|record| {
            record.production == Production::Complete && record.remote == Remote::Published
        })
        .map(|record| record.backup_generation.get())
        .collect();
    assert_eq!(completed, [2]);
    assert_eq!(host.generation(1).remote, Remote::Unknown);

    // The control: a crash after the service took the publication is settled at the restart, and
    // nothing is reported unknown.
    let mut host = Host::open();
    host.admit(1, &[64]);
    host.web.fail(Kind::Publish, 1, Fault::Lost);
    {
        let mut uploader = host.uploader(10_000);
        steps_until(&mut uploader, 10_000, "waiting").await;
    }
    let (mut uploader, settled) = host.restart(20_000).await;
    assert_eq!(kinds(&settled), ["settled"]);
    let report = uploader
        .pass(TimestampMs::new(20_000))
        .await
        .expect("a pass");
    let lines: Vec<String> = settled.iter().map(Stepped::describe).collect();
    for line in lines.iter().chain(&report.describe()) {
        assert!(!line.contains("unknown"), "{line}");
    }
    assert_eq!(host.generation(1).production, Production::Complete);
    assert_eq!(host.generation(1).remote, Remote::Published);

    // A generation privacy mode drew its line under is unknown in the same way, and no later
    // generation is said to carry its content: privacy mode removes it from this host.
    let mut host = Host::open();
    let publication = host.admit(1, &[64]) + 1;
    stop_between_dispatch_and_send(&host, publication).await;
    host.service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(15_000))
        .expect("the fence is raised");
    let (mut uploader, _) = host.restart(20_000).await;
    let asking = uploader
        .pass(TimestampMs::new(20_000))
        .await
        .expect("a pass")
        .describe();
    let given_up = uploader
        .pass(TimestampMs::new(20_000 + ADMISSIBLE_MS))
        .await
        .expect("a pass");
    assert_eq!(kinds(&given_up.steps), ["unknown"]);
    for lines in [asking, given_up.describe()] {
        assert!(
            lines.iter().any(|line| {
                line.contains("backup generation 1")
                    && line.contains("unknown")
                    && line.contains("not a completed backup")
                    && line.contains(
                        "no later generation carries its content, because privacy mode stopped \
                         backup production at privacy generation 1",
                    )
            }),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .all(|line| !line.contains("the next generation")),
            "{lines:?}"
        );
    }
}

/// Runs a host to where the crash case leaves it: generation 1's publication was dispatched and
/// never sent, the host restarted, and it has stopped asking about it, so generation 1 is unknown.
async fn a_host_with_an_unknown_generation(
    members: &[(BackupObjectId, usize)],
) -> (Host, Uploader) {
    let mut host = Host::open();
    let publication = host.admit_objects(1, members) + 1;
    stop_between_dispatch_and_send(&host, publication).await;
    let (mut uploader, _) = host.restart(20_000).await;
    passes(&mut uploader, 20_000).await;
    passes(&mut uploader, 20_000 + ADMISSIBLE_MS).await;
    let record = host.generation(1);
    assert_eq!(record.production, Production::Cancelled);
    assert_eq!(record.remote, Remote::Unknown);
    (host, uploader)
}

fn deletions(host: &Host) -> usize {
    host.web.count(|asked| matches!(asked, Asked::Delete(_)))
}

/// What an unknown generation left at the service is given back. Once this host holds a newer
/// generation of the archive as published, the service takes no publication of the unknown one any
/// more, so nothing can name its objects. The uploader asks whether the service holds it, and when
/// it does not, deletes each of its objects once and writes each deletion down; the service gives
/// their storage back after its tombstone window. Nothing is deleted before that, and nothing
/// twice, in this process or the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_generations_objects_are_deleted_once_a_newer_one_is_published() {
    let (mut host, mut uploader) =
        a_host_with_an_unknown_generation(&[(member_of(1, 0), 64)]).await;
    let unknown: Vec<BackupObjectId> = host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .iter()
        .map(|object| object.object_id)
        .collect();
    assert_eq!(unknown.len(), 2, "a member and the encrypted manifest");
    for object in &unknown {
        assert!(host.web.stored_bytes(*object).is_some());
    }

    // The control: until a newer generation is published, the unknown one keeps everything.
    assert!(passes(&mut uploader, 30_000).await.is_empty());
    assert_eq!(deletions(&host), 0);

    host.admit(2, &[64]);
    let steps = passes(&mut uploader, 40_000).await;
    assert_eq!(host.generation(2).remote, Remote::Published);
    let released: Vec<&Stepped> = steps
        .iter()
        .filter(|step| kind_of(step) == "released")
        .collect();
    assert_eq!(released.len(), unknown.len(), "{steps:?}");
    let said = released[0].describe();
    assert!(said.contains("deleted at the service"), "{said}");
    assert!(said.contains("no publication can name it"), "{said}");
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert!(
            host.web.stored_bytes(object.object_id).is_none(),
            "{object:?}"
        );
        assert!(object.released_at_ms.is_some(), "written down: {object:?}");
        assert!(object.is_acknowledged(), "what was acknowledged stays");
    }
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(2))
        .expect("a read")
    {
        assert!(
            host.web.stored_bytes(object.object_id).is_some(),
            "{object:?}"
        );
        assert_eq!(object.released_at_ms, None);
    }

    // Nothing more is asked, in this process or the next.
    let asked = host.web.asked().len();
    assert!(passes(&mut uploader, 50_000).await.is_empty());
    let (mut uploader, _) = host.restart(60_000).await;
    assert!(passes(&mut uploader, 60_000).await.is_empty());
    assert_eq!(host.web.asked().len(), asked);
    host.web.nothing_asked_twice();
}

/// A deletion whose answer never came back waits for the next pass, which asks again; the service
/// answers with the tombstone it already made, and the release is written down once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_whose_answer_was_lost_is_asked_again_in_the_next_pass() {
    let (host, mut uploader) = a_host_with_an_unknown_generation(&[(member_of(1, 0), 64)]).await;
    host.web.fail(Kind::Delete, 1, Fault::Lost);
    host.admit(2, &[64]);
    let steps = passes(&mut uploader, 30_000).await;
    assert!(
        steps.iter().any(|step| matches!(
            step,
            Stepped::Waiting { reason, .. } if reason.contains("was not deleted at the service yet")
        )),
        "{steps:?}"
    );
    let objects = host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read");
    for object in &objects {
        assert!(object.released_at_ms.is_some(), "{object:?}");
        assert!(
            host.web.stored_bytes(object.object_id).is_none(),
            "{object:?}"
        );
    }
    assert_eq!(
        host.web
            .count(|asked| *asked == Asked::Delete(member_of(1, 0))),
        2,
        "the lost deletion and the one after it"
    );
    assert_eq!(deletions(&host), objects.len() + 1);
}

/// A deletion delayed on its way reaches no object admitted after it. Once a deletion has been asked
/// for, no generation this host admits names that object again, so the request that answers first
/// and the one that lands later both find only the object they were about.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_delayed_on_its_way_reaches_no_object_admitted_after_it() {
    let member = member_of(1, 0);
    let (host, mut uploader) = a_host_with_an_unknown_generation(&[(member, 64)]).await;
    host.admit(2, &[64]);
    steps_until(&mut uploader, 30_000, "published").await;
    // The first deletion is delayed on its way, and the pass is given up while it is.
    host.web.fail(Kind::Delete, 1, Fault::Delayed);
    let stopped = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        uploader.pass(TimestampMs::new(31_000)),
    )
    .await;
    assert!(stopped.is_err(), "the deletion is on its way");

    // The next pass asks again, and the service answers.
    passes(&mut uploader, 32_000).await;
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert!(object.released_at_ms.is_some(), "{object:?}");
        assert!(
            host.web.stored_bytes(object.object_id).is_none(),
            "{object:?}"
        );
    }

    // A generation naming that object again is refused, so nothing can take its name.
    let reused = host.try_admit_objects(3, &[(member, 64)]);
    assert!(
        matches!(reused, Err(ControllerError::InvalidArgument(_))),
        "{reused:?}"
    );
    host.admit(3, &[64]);
    passes(&mut uploader, 33_000).await;
    assert_eq!(host.generation(3).remote, Remote::Published);

    // The delayed deletion lands last. It finds the object it was about, already a tombstone, and
    // every object a published generation names is still held.
    let late = host.web.deliver_late_deletions();
    assert!(
        matches!(late.as_slice(), [Ok(ObjectDeleted { already: true, .. })]),
        "{late:?}"
    );
    for generation in [2, 3] {
        for object in host
            .service
            .objects(archive_id(), BackupGeneration::new(generation))
            .expect("a read")
        {
            assert!(
                host.web.stored_bytes(object.object_id).is_some(),
                "{object:?}"
            );
        }
    }
}

/// No generation admitted while a deletion is on its way names that object. The deletion is written
/// down before it leaves, and admission refuses the name from then on, so a generation offered in
/// between is refused rather than having its object deleted from under it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_generation_admitted_while_a_deletion_is_on_its_way_names_that_object() {
    let member = member_of(1, 0);
    let (host, mut uploader) = a_host_with_an_unknown_generation(&[(member, 64)]).await;
    host.admit(2, &[64]);
    steps_until(&mut uploader, 30_000, "published").await;

    // A generation naming that member, offered for admission as the deletion of it reaches the
    // service.
    let objects = [stage_object(
        &ObjectSource {
            object_id: member,
            filename: "member-0.cbor",
            plaintext: &[0x5a; 64],
        },
        KeyRotation::INITIAL,
    )
    .expect("a staged object")];
    let sealed = seal_generation(&host.producer, 3, &objects);
    let service = Arc::clone(&host.service);
    let writer = host.producer.writer.key_id();
    let outcome: Arc<Mutex<Option<Result<Admitted, ControllerError>>>> = Arc::default();
    let seen = Arc::clone(&outcome);
    let mut offered = Some((sealed, objects));
    host.web.when_asked(move |asked| {
        if *asked == Asked::Delete(member)
            && let Some((sealed, objects)) = offered.take()
        {
            let admitted = service.admit(&sealed, &objects, writer, TimestampMs::new(31_500));
            *seen.lock().expect("the outcome") = Some(admitted);
        }
    });
    passes(&mut uploader, 31_000).await;

    let admitted = outcome
        .lock()
        .expect("the outcome")
        .take()
        .expect("a generation was offered while the deletion was on its way");
    assert!(
        matches!(admitted, Err(ControllerError::InvalidArgument(_))),
        "{admitted:?}"
    );
    assert!(
        host.service
            .generation(archive_id(), BackupGeneration::new(3))
            .expect("a read")
            .is_none(),
        "nothing of it was admitted"
    );
    assert!(host.web.stored_bytes(member).is_none());
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(2))
        .expect("a read")
    {
        assert!(
            host.web.stored_bytes(object.object_id).is_some(),
            "{object:?}"
        );
    }
}

/// Privacy mode drawn while the service is asked about an unknown generation keeps everything it
/// left there: what happens after the answer reads privacy mode afresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fence_raised_while_the_service_is_asked_keeps_the_unknown_generation_whole() {
    let (host, mut uploader) = a_host_with_an_unknown_generation(&[(member_of(1, 0), 64)]).await;
    host.admit(2, &[64]);
    steps_until(&mut uploader, 30_000, "published").await;
    let service = Arc::clone(&host.service);
    let mut fence = Some(PrivacyGeneration::new(1));
    host.web.when_asked(move |asked| {
        if *asked == Asked::Fetch(BackupGeneration::new(1))
            && let Some(generation) = fence.take()
        {
            service
                .raise_fence(generation, TimestampMs::new(30_500))
                .expect("the fence is raised");
        }
    });
    passes(&mut uploader, 31_000).await;
    assert_eq!(deletions(&host), 0);
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert!(
            host.web.stored_bytes(object.object_id).is_some(),
            "{object:?}"
        );
        assert_eq!(object.released_at_ms, None);
    }
}

/// The report of an unknown generation reads privacy mode after the service answered, so a fence
/// raised while this host asked is named in it, and no later generation is said to carry it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_generation_given_up_while_a_fence_goes_up_names_privacy_modes_line() {
    let mut host = Host::open();
    let publication = host.admit(1, &[64]) + 1;
    stop_between_dispatch_and_send(&host, publication).await;
    let (mut uploader, _) = host.restart(20_000).await;
    passes(&mut uploader, 20_000).await;
    let service = Arc::clone(&host.service);
    let mut fence = Some(PrivacyGeneration::new(1));
    host.web.when_asked(move |asked| {
        if matches!(asked, Asked::Fetch(_))
            && let Some(generation) = fence.take()
        {
            service
                .raise_fence(generation, TimestampMs::new(20_000 + ADMISSIBLE_MS))
                .expect("the fence is raised");
        }
    });
    let given_up = uploader
        .pass(TimestampMs::new(20_000 + ADMISSIBLE_MS))
        .await
        .expect("a pass");
    assert_eq!(kinds(&given_up.steps), ["unknown"]);
    let said = given_up.describe();
    assert!(
        said.iter().any(|line| line.contains(
            "no later generation carries its content, because privacy mode stopped backup \
             production at privacy generation 1"
        )),
        "{said:?}"
    );
    assert!(
        said.iter()
            .all(|line| !line.contains("the next generation")),
        "{said:?}"
    );
}

/// An object is deleted only when no generation this host still holds names it. This host's store
/// keys each object by its generation, so nothing stops two generations of one archive naming the
/// same object, and the service holds one object under that name: deleting it for one generation
/// would delete it for the other. A generation still producing keeps every object it names, and
/// what no other generation names is deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_object_a_producing_generation_names_is_never_deleted() {
    let shared = object_id(0x51);
    let own = object_id(0x52);
    let (host, mut uploader) = a_host_with_an_unknown_generation(&[(shared, 64), (own, 64)]).await;
    // Generation 2 waits to upload the object, which the service holds for generation 1, and
    // generation 3 is published.
    host.admit_objects(2, &[(shared, 64)]);
    host.admit(3, &[64]);
    passes(&mut uploader, 30_000).await;
    assert_eq!(host.generation(2).production, Production::Producing);
    assert_eq!(host.generation(3).remote, Remote::Published);
    assert_eq!(
        host.web.count(|asked| *asked == Asked::Delete(shared)),
        0,
        "the object generation 2 names is kept"
    );
    assert!(host.web.stored_bytes(shared).is_some());
    assert_eq!(host.web.count(|asked| *asked == Asked::Delete(own)), 1);
    assert!(host.web.stored_bytes(own).is_none());
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert_eq!(
            object.released_at_ms.is_some(),
            object.object_id != shared,
            "{object:?}"
        );
    }
}

/// A generation the service holds as published keeps every object it names, when a generation
/// whose outcome is unknown names one of them too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_object_a_published_generation_names_is_never_deleted() {
    let shared = object_id(0x61);
    let own = object_id(0x62);
    let host = Host::open();
    host.admit_objects(1, &[(shared, 64), (own, 64)]);
    host.admit_objects(2, &[(shared, 64)]);
    // Generation 1's first creation never arrives, so generation 2 uploads the object it names
    // and is published, and generation 1 then waits on that object.
    host.web.fail(Kind::Create, 1, Fault::Dropped);
    let mut uploader = host.uploader(10_000);
    passes(&mut uploader, 10_000).await;
    assert_eq!(host.generation(2).remote, Remote::Published);
    // Its staged copy of that object goes, so generation 1 can never be sent: it stops with its
    // outcome unknown.
    let staged = host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .into_iter()
        .find(|object| object.object_id == shared)
        .expect("the shared object")
        .staged_path;
    std::fs::remove_file(&staged).expect("the staged copy is removed");
    passes(&mut uploader, 11_000).await;
    let record = host.generation(1);
    assert_eq!(record.production, Production::Cancelled);
    assert_eq!(record.remote, Remote::Unknown);
    assert_eq!(
        host.web.count(|asked| *asked == Asked::Delete(shared)),
        0,
        "the object the published generation names is kept"
    );
    assert!(host.web.stored_bytes(shared).is_some());
    assert_eq!(host.web.newest(), host.web.publication(2));
    assert_eq!(
        host.web.count(|asked| *asked == Asked::Delete(own)),
        1,
        "asked once, and the service holds none of it"
    );
}

/// An unknown generation the service turns out to hold keeps its objects: its publication reached
/// the service before the newer one, so the service holds it as published, and so does this host
/// once it asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_generation_the_service_holds_is_written_down_published_and_keeps_its_objects() {
    let mut host = Host::open();
    host.admit(1, &[64]);
    host.web.fail(Kind::Publish, 1, Fault::Delayed);
    {
        let mut uploader = host.uploader(10_000);
        let stopped = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            uploader.pass(TimestampMs::new(10_000)),
        )
        .await;
        assert!(stopped.is_err(), "the host stopped with it on its way");
    }
    let (mut uploader, _) = host.restart(20_000).await;
    passes(&mut uploader, 20_000).await;
    passes(&mut uploader, 20_000 + ADMISSIBLE_MS).await;
    assert_eq!(host.generation(1).remote, Remote::Unknown);

    // It lands after this host stopped asking, and before the next generation is published.
    let answers = host.web.deliver_late();
    assert!(
        matches!(answers.as_slice(), [Ok(ArchiveAnswer::Done(_))]),
        "{answers:?}"
    );
    host.admit(2, &[64]);
    let steps = passes(&mut uploader, 30_000).await;
    assert!(
        steps.iter().any(|step| matches!(
            step,
            Stepped::Published {
                publication: Publication::RetainedArtifact { .. },
                ..
            }
        )),
        "{steps:?}"
    );
    assert_eq!(host.generation(1).remote, Remote::Published);
    assert_eq!(deletions(&host), 0);
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert!(
            host.web.stored_bytes(object.object_id).is_some(),
            "{object:?}"
        );
        assert_eq!(object.released_at_ms, None);
    }
}

/// Privacy mode's retained artifacts are deleted only by the person's own action. An unknown
/// generation stays as it is while privacy mode is on, and after it is off again, since it belongs
/// to the work privacy mode drew its line under.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_generation_privacy_mode_keeps_is_never_deleted() {
    let (host, mut uploader) = a_host_with_an_unknown_generation(&[(member_of(1, 0), 64)]).await;
    host.admit(2, &[64]);
    steps_until(&mut uploader, 30_000, "published").await;
    host.service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(31_000))
        .expect("the fence is raised");
    passes(&mut uploader, 32_000).await;
    assert_eq!(deletions(&host), 0, "nothing is deleted under the fence");

    host.service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(33_000))
        .expect("the cleanup runs");
    assert_eq!(
        host.service
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(34_000),
            )
            .expect("the release is attempted"),
        FenceRelease::Released
    );
    host.admit(3, &[64]);
    passes(&mut uploader, 35_000).await;
    assert_eq!(host.generation(3).remote, Remote::Published);
    assert_eq!(deletions(&host), 0, "nor after privacy mode is off");
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
    {
        assert!(
            host.web.stored_bytes(object.object_id).is_some(),
            "{object:?}"
        );
    }
    // The store refuses it too, whoever asks: the generation belongs to the line privacy mode drew.
    let mut store = BackupStore::open(&host.state).expect("the backup store");
    let refused = store.note_deletion_asked(
        archive_id(),
        BackupGeneration::new(1),
        member_of(1, 0),
        TimestampMs::new(36_000),
    );
    assert!(
        matches!(refused, Err(ControllerError::Refused { .. })),
        "{refused:?}"
    );
}

/// A collection deleted from the account console is the service's to empty: this host asks for
/// nothing of it once it has been told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_generation_whose_collection_was_deleted_is_never_deleted() {
    let (host, mut uploader) = a_host_with_an_unknown_generation(&[(member_of(1, 0), 64)]).await;
    host.admit(2, &[64]);
    steps_until(&mut uploader, 30_000, "published").await;
    host.web.delete_collection(archive_id());
    host.admit(3, &[64]);
    let steps = passes(&mut uploader, 31_000).await;
    assert!(kinds(&steps).contains(&"collection deleted"), "{steps:?}");
    assert_eq!(deletions(&host), 0);
}

/// A process can also stop while an answer is on its way back. The request it had sent is asked
/// for again, or found, and the service stores nothing twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_lost_before_a_crash_is_asked_for_again_and_nothing_is_stored_twice() {
    for (kind, nth) in [
        (Kind::Create, 1),
        (Kind::Part, 2),
        (Kind::Complete, 1),
        (Kind::Publish, 1),
    ] {
        let mut host = Host::open();
        host.admit(1, &[TWO_PARTS]);
        host.web.fail(kind, nth, Fault::Lost);
        {
            let mut uploader = host.uploader(10_000);
            steps_until(&mut uploader, 10_000, "waiting").await;
        }
        let (mut uploader, settled) = host.restart(20_000).await;
        passes(&mut uploader, 20_000).await;
        if kind == Kind::Create {
            // The service holds the first upload open under an identity this host never learned,
            // and takes no other upload of the object until that one's lifetime runs out.
            assert_eq!(host.generation(1).remote, Remote::Nothing);
            host.web.expire_uploads();
            passes(&mut uploader, 30_000).await;
        }

        let record = host.generation(1);
        assert_eq!(record.production, Production::Complete, "{kind:?}");
        assert_eq!(record.remote, Remote::Published, "{kind:?}");
        host.web.stored_once();
        let member = member_of(1, 0);
        match kind {
            Kind::Create => {
                assert_eq!(
                    host.web.count(|asked| *asked == Asked::Create(member)),
                    3,
                    "the lost one, the one refused while it was open, and the one after"
                );
                assert!(host.web.parts_of("upload-1").is_empty());
                assert_eq!(host.web.parts_of("upload-2"), [1, 2]);
            }
            Kind::Part => assert_eq!(
                host.web.parts_of("upload-1"),
                [1, 2, 2],
                "the part whose answer was lost, and nothing before it"
            ),
            Kind::Complete => assert_eq!(
                host.web
                    .count(|asked| *asked == Asked::Complete("upload-1".to_owned())),
                2
            ),
            _ => {
                assert_eq!(kinds(&settled), ["settled"]);
                assert_eq!(
                    host.web.count(|asked| matches!(asked, Asked::Publish(_))),
                    1,
                    "a publication the service holds is not sent again"
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_crash_an_upload_goes_on_at_the_part_after_the_last_one_acknowledged() {
    let mut host = Host::open();
    host.admit(1, &[THREE_PARTS]);
    // The third part never arrives: the process stops while it is on its way.
    host.web.fail(Kind::Part, 3, Fault::Dropped);
    {
        let mut uploader = host.uploader(10_000);
        let report = uploader
            .pass(TimestampMs::new(10_000))
            .await
            .expect("a pass");
        assert_eq!(kinds(&report.steps), ["dispatched", "created", "waiting"]);
    }
    assert_eq!(host.web.parts_of("upload-1"), [1, 2]);

    let (mut uploader, _) = host.restart(20_000).await;
    let steps = passes(&mut uploader, 20_000).await;
    assert_eq!(kinds(&steps)[..2], ["sent", "stored"]);
    assert_eq!(
        host.web.parts_of("upload-1"),
        [1, 2, 3],
        "the two acknowledged parts are not sent again"
    );
    assert_eq!(host.generation(1).remote, Remote::Published);
    host.web.nothing_asked_twice();
}

/// Section 23: a publication that may have left without an answer is established by a fetch and
/// never sent again. One the service holds is recorded; one it still does not hold after the wait is
/// given up on, with its outcome unknown and its generation's production over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_publication_that_may_have_left_is_fetched_and_never_sent_again() {
    // The request never arrived, which nothing here can tell from one still on its way.
    let host = Host::open();
    let publication = host.admit(1, &[64]) + 1;
    host.web.fail(Kind::Publish, 1, Fault::Dropped);
    let mut uploader = host.uploader(10_000);
    let sent = uploader
        .pass(TimestampMs::new(10_000))
        .await
        .expect("a pass");
    assert_eq!(kinds(&sent.steps).last(), Some(&"waiting"));

    // The uploader asks whether the service holds it, and sends nothing.
    let within = uploader
        .pass(TimestampMs::new(10_000 + ADMISSIBLE_MS - 1))
        .await
        .expect("a pass");
    assert_eq!(kinds(&within.steps), ["waiting"]);

    // After the wait it gives up on it, and still sends nothing.
    let after = uploader
        .pass(TimestampMs::new(10_000 + ADMISSIBLE_MS))
        .await
        .expect("a pass");
    assert_eq!(kinds(&after.steps), ["unknown"]);
    assert_eq!(
        host.web.count(|asked| matches!(asked, Asked::Publish(_))),
        0,
        "the one publication sent never arrived, and none was sent again"
    );
    assert!(host.web.count(|asked| matches!(asked, Asked::Fetch(_))) >= 2);
    let record = host.generation(1);
    assert_eq!(record.production, Production::Cancelled);
    assert_eq!(record.remote, Remote::Unknown);
    assert_eq!(host.outcome(publication), Some(AttemptOutcome::Stopped));

    // The request arrived and its answer was lost: the fetch finds it, and it is not sent again.
    let host = Host::open();
    host.admit(1, &[64]);
    host.web.fail(Kind::Publish, 1, Fault::Lost);
    let mut uploader = host.uploader(10_000);
    uploader
        .pass(TimestampMs::new(10_000))
        .await
        .expect("a pass");
    let found = uploader
        .pass(TimestampMs::new(10_060))
        .await
        .expect("a pass");
    assert_eq!(kinds(&found.steps), ["published"]);
    assert_eq!(
        host.web.count(|asked| matches!(asked, Asked::Publish(_))),
        1
    );
    assert_eq!(host.generation(1).production, Production::Complete);
}

/// A pass cancelled while its publication is on its way leaves the next pass asking the service,
/// never sending the publication again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_publication_cancelled_on_its_way_is_asked_about_and_never_sent_again() {
    let host = Host::open();
    host.admit(1, &[64]);
    host.web.fail(Kind::Publish, 1, Fault::Hang);
    let mut uploader = host.uploader(10_000);
    let cancelled = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        uploader.pass(TimestampMs::new(10_000)),
    )
    .await;
    assert!(
        cancelled.is_err(),
        "the pass was cancelled while its publication was on its way"
    );
    assert_eq!(
        host.web.count(|asked| matches!(asked, Asked::Publish(_))),
        1
    );

    let next = uploader
        .pass(TimestampMs::new(11_000))
        .await
        .expect("a pass");
    assert_eq!(kinds(&next.steps), ["waiting"]);
    let later = uploader
        .pass(TimestampMs::new(10_000 + ADMISSIBLE_MS))
        .await
        .expect("a pass");
    assert_eq!(kinds(&later.steps), ["unknown"]);
    assert_eq!(
        host.web.count(|asked| matches!(asked, Asked::Publish(_))),
        1,
        "the publication on its way when the pass was cancelled is the only one sent"
    );
    assert!(host.web.count(|asked| matches!(asked, Asked::Fetch(_))) >= 2);
    assert_eq!(host.generation(1).remote, Remote::Unknown);
}

/// A publication given up on only once its stop is written down: a store that refuses the stop
/// leaves the attempt dispatched, and the next pass asks the service again rather than sending.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_publication_whose_stop_the_store_refused_is_asked_about_again_and_never_sent() {
    let host = Host::open();
    host.admit(1, &[64]);
    host.web.fail(Kind::Publish, 1, Fault::Dropped);
    let mut uploader = host.uploader(10_000);
    let sent = uploader
        .pass(TimestampMs::new(10_000))
        .await
        .expect("a pass");
    assert_eq!(kinds(&sent.steps).last(), Some(&"waiting"));

    host.service
        .set_query_only(true)
        .expect("the store stops taking writes");
    let refused = uploader
        .pass(TimestampMs::new(10_000 + ADMISSIBLE_MS))
        .await;
    assert!(
        refused.is_err(),
        "the stop could not be written: {refused:?}"
    );
    host.service
        .set_query_only(false)
        .expect("the store takes writes again");

    let after = uploader
        .pass(TimestampMs::new(10_000 + ADMISSIBLE_MS))
        .await
        .expect("a pass");
    assert_eq!(kinds(&after.steps), ["unknown"]);
    assert_eq!(
        host.web.count(|asked| matches!(asked, Asked::Publish(_))),
        0,
        "the publication that never arrived was not sent again"
    );
    assert_eq!(host.generation(1).remote, Remote::Unknown);
}

/// An upload the service completed, whose answer never reached this host, is not abandoned when
/// privacy mode asks, and the report makes no promise about it: what the service holds of the
/// object is written down as unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_the_service_completed_is_reported_unknown_when_it_will_not_be_abandoned() {
    let host = Host::open();
    let upload = host.admit(1, &[64]);
    host.web.fail(Kind::Complete, 1, Fault::Lost);
    let mut uploader = host.uploader(10_000);
    steps_until(&mut uploader, 10_000, "waiting").await;
    host.service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(11_000))
        .expect("the fence is raised");

    let steps = passes(&mut uploader, 12_000).await;
    assert_eq!(kinds(&steps), ["unabandoned", "stopped"]);
    let said = steps[0].describe();
    assert!(said.contains("not known here"), "{said}");
    assert!(!said.contains("lifetime"), "{said}");
    assert_eq!(host.generation(1).remote, Remote::Unknown);
    assert_eq!(host.outcome(upload), Some(AttemptOutcome::Stopped));
    assert_eq!(
        host.web.stored_objects(),
        1,
        "the object the service stored, once"
    );
    host.web.stored_once();
}

/// KR-REQ-24.28: a privacy fence raised in the middle of an upload sends no further part, object or
/// publication, and abandons the upload at the service.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_privacy_fence_raised_mid_upload_stops_everything_not_yet_sent() {
    let host = Host::open();
    let first = host.admit(1, &[THREE_PARTS]);
    let second = host.admit(2, &[64]);
    // Privacy mode is turned on while the first part is on its way.
    let service = Arc::clone(&host.service);
    host.web.when_a_part_arrives(move |number| {
        if number == 1 {
            let generation = PrivacyGeneration::new(1);
            service
                .raise_fence(generation, TimestampMs::new(11_000))
                .expect("the fence is raised");
            service
                .cancel_undispatched_work(generation, TimestampMs::new(11_000))
                .expect("undispatched work is taken back");
        }
    });

    let mut uploader = host.uploader(10_000);
    let steps = passes(&mut uploader, 12_000).await;
    assert_eq!(
        kinds(&steps),
        ["dispatched", "created", "waiting", "abandoned", "stopped"]
    );
    let Stepped::Stopped { reason, .. } = &steps[4] else {
        unreachable!("the kinds say so");
    };
    assert!(
        reason.contains("privacy mode stopped backup production at privacy generation 1"),
        "{reason}"
    );

    // The part in flight when the fence went up is the last thing that left: no further part, no
    // completion, no other object and no publication, and nothing of the generation behind it.
    let member = member_of(1, 0);
    assert_eq!(
        host.web.asked(),
        [
            Asked::Status,
            Asked::Create(member),
            Asked::Part("upload-1".to_owned(), 1),
            Asked::Abort("upload-1".to_owned()),
        ]
    );
    assert_eq!(host.outcome(first), Some(AttemptOutcome::Stopped));
    assert_eq!(host.outcome(second), Some(AttemptOutcome::Cancelled));

    // With the attempt ended, privacy mode's cleanup finishes.
    host.service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(13_000))
        .expect("the cleanup runs");
    assert!(host.service.obligations().expect("a read").is_empty());
    let backup = privacy(&host.service);
    let subsystems: Vec<&dyn PrivacySubsystem> = vec![&backup];
    assert!(PrivacyMode::reconcile(&subsystems).is_complete());
}

/// A clock a test moves, which waits for nothing.
#[derive(Debug)]
struct Moving {
    now: Mutex<std::time::Instant>,
}

impl Moving {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(std::time::Instant::now()),
        })
    }

    fn advance(&self, by: std::time::Duration) {
        *self.now.lock().expect("the clock") += by;
    }
}

impl Timer for Moving {
    fn sleep(
        &self,
        _duration: std::time::Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(std::future::pending())
    }

    fn now(&self) -> std::time::Instant {
        *self.now.lock().expect("the clock")
    }

    fn unix_ms(&self) -> u64 {
        kr_ipc::now_ms().get()
    }
}

/// A service that asked to be left alone is sent nothing until the delay has passed, and the pass
/// says where it stopped, so that whatever runs it waits for what was left of the delay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_stops_where_the_service_asked_to_be_left_alone_and_says_so() {
    let host = Host::open();
    host.admit(1, &[64]);
    let clock = Moving::new();
    let quiet = Arc::new(Quiet::new(clock.clone()));
    let mut uploader = host.uploader_asked_to_wait(10_000, Arc::clone(&quiet));
    quiet.owe(std::time::Duration::from_secs(600));

    let report = uploader
        .pass(TimestampMs::new(10_000))
        .await
        .expect("a pass");
    assert!(report.steps.is_empty(), "{:?}", report.steps);
    assert_eq!(report.idle, None);
    assert_eq!(
        report.quiet.map(|owed| owed.left),
        Some(std::time::Duration::from_secs(600))
    );
    assert!(
        host.web.asked().is_empty(),
        "nothing was sent inside the delay"
    );

    // Part of the delay passes, and what is left is what the pass would say.
    clock.advance(std::time::Duration::from_secs(100));
    let report = uploader
        .pass(TimestampMs::new(10_000))
        .await
        .expect("a pass");
    assert_eq!(
        report.quiet.map(|owed| owed.left),
        Some(std::time::Duration::from_secs(500))
    );
    assert!(host.web.asked().is_empty());

    // The delay passes, and the work goes.
    clock.advance(std::time::Duration::from_secs(501));
    let report = uploader
        .pass(TimestampMs::new(10_000))
        .await
        .expect("a pass");
    assert_eq!(report.quiet, None);
    assert_eq!(host.generation(1).remote, Remote::Published);
}

/// An abandonment the host does not send because the service asked to be left alone is not an
/// abandonment the service refused: the upload is kept, and abandoned when the delay has passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_abandonment_put_off_by_a_delay_is_kept_and_sent_when_the_delay_has_passed() {
    let host = Host::open();
    host.admit(1, &[TWO_PARTS]);
    let clock = Moving::new();
    let quiet = Arc::new(Quiet::new(clock.clone()));
    let mut uploader = host.uploader_asked_to_wait(10_000, Arc::clone(&quiet));
    // The upload is begun, and then the collection is deleted from the account console: the
    // production is cancelled, the attempt stops, and nothing carries the upload any more.
    steps_until(&mut uploader, 10_000, "created").await;
    host.web.delete_collection(archive_id());
    steps_until(&mut uploader, 10_000, "collection deleted").await;
    quiet.owe(std::time::Duration::from_secs(600));

    let put_off = uploader
        .step(TimestampMs::new(11_000))
        .await
        .expect("a step")
        .expect("a step is taken");
    assert!(
        matches!(put_off, Stepped::Waiting { .. }),
        "the abandonment waits, and is not read as refused: {put_off:?}"
    );
    assert_eq!(host.web.count(|asked| matches!(asked, Asked::Abort(_))), 0);

    // The delay passes, and the upload that was kept is abandoned.
    clock.advance(std::time::Duration::from_secs(601));
    let steps = passes(&mut uploader, 12_000).await;
    assert!(
        kinds(&steps)
            .iter()
            .any(|kind| matches!(*kind, "abandoned" | "unabandoned")),
        "{steps:?}"
    );
    assert_eq!(host.web.count(|asked| matches!(asked, Asked::Abort(_))), 1);
}

/// An attempt that ends while its upload could not be abandoned leaves the abandonment owed, and
/// the pass says so, so that whatever runs it asks again and the upload is not left open at the
/// service until its lifetime runs out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_that_ends_an_attempt_without_abandoning_its_upload_says_the_abandonment_is_owed() {
    let host = Host::open();
    host.admit(1, &[THREE_PARTS]);
    host.web.fail(Kind::Abort, 1, Fault::Dropped);
    // Privacy mode is turned on while the first part is on its way.
    let service = Arc::clone(&host.service);
    host.web.when_a_part_arrives(move |number| {
        if number == 1 {
            let generation = PrivacyGeneration::new(1);
            service
                .raise_fence(generation, TimestampMs::new(11_000))
                .expect("the fence is raised");
            service
                .cancel_undispatched_work(generation, TimestampMs::new(11_000))
                .expect("undispatched work is taken back");
        }
    });
    let mut uploader = host.uploader(10_000);
    // The first pass ends where the fence took the part's attempt away. The second ends the
    // attempt, and the abort it sends is lost.
    uploader
        .pass(TimestampMs::new(12_000))
        .await
        .expect("a pass");
    let second = uploader
        .pass(TimestampMs::new(13_000))
        .await
        .expect("a pass");
    assert!(
        kinds(&second.steps).contains(&"stopped"),
        "{:?}",
        second.steps
    );
    assert!(
        second.hold.is_some(),
        "the abandonment that is still owed is in the report: {second:?}"
    );
    assert_eq!(
        host.web.count(|asked| matches!(asked, Asked::Abort(_))),
        0,
        "the abort that was lost never arrived"
    );

    // The next pass abandons it.
    let third = uploader
        .pass(TimestampMs::new(14_000))
        .await
        .expect("a pass");
    assert!(
        kinds(&third.steps).contains(&"abandoned"),
        "{:?}",
        third.steps
    );
    assert_eq!(third.hold, None);
    assert_eq!(host.web.count(|asked| matches!(asked, Asked::Abort(_))), 1);
}

/// KR-REQ-24.28: ending work in flight under privacy mode does not wait out a delay the service
/// asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_privacy_fence_ends_the_work_in_flight_inside_a_delay_the_service_asked_for() {
    let host = Host::open();
    host.admit(1, &[THREE_PARTS]);
    let clock = Moving::new();
    let quiet = Arc::new(Quiet::new(clock));
    let service = Arc::clone(&host.service);
    let owed = Arc::clone(&quiet);
    host.web.when_a_part_arrives(move |number| {
        if number == 1 {
            owed.owe(std::time::Duration::from_secs(600));
            let generation = PrivacyGeneration::new(1);
            service
                .raise_fence(generation, TimestampMs::new(11_000))
                .expect("the fence is raised");
            service
                .cancel_undispatched_work(generation, TimestampMs::new(11_000))
                .expect("undispatched work is taken back");
        }
    });
    let mut uploader = host.uploader_asked_to_wait(10_000, quiet);
    // The first pass ends where the fence took the part's attempt away, and the next ends the
    // upload at the service.
    let first = uploader
        .pass(TimestampMs::new(12_000))
        .await
        .expect("a pass");
    assert_eq!(first.quiet, None, "a fence is not held by a delay");
    let report = uploader
        .pass(TimestampMs::new(12_000))
        .await
        .expect("a pass");
    assert_eq!(report.quiet, None, "a fence is not held by a delay");
    assert_eq!(
        host.web.asked(),
        [
            Asked::Status,
            Asked::Create(member_of(1, 0)),
            Asked::Part("upload-1".to_owned(), 1),
            Asked::Abort("upload-1".to_owned()),
        ],
        "the part that was on its way, and then the abandonment"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_collection_stops_the_attempt_and_says_to_enrol_a_new_one() {
    // An upload meets it, with another generation of the archive queued behind.
    let host = Host::open();
    let first = host.admit(1, &[64]);
    let second = host.admit(2, &[64]);
    host.web.delete_collection(archive_id());
    let mut uploader = host.uploader(10_000);
    let steps = passes(&mut uploader, 10_000).await;
    assert_eq!(kinds(&steps), ["dispatched", "collection deleted"]);
    let said = steps[1].describe();
    assert!(said.contains("deleted from the account console"), "{said}");
    assert!(said.contains("enrol a new collection"), "{said}");
    assert!(!said.to_lowercase().contains("update"), "{said}");

    // Nothing more goes to a collection that takes nothing: the attempt stops, the generations
    // still producing are cancelled with the reason, and the writer is retired for the archive, so
    // no new generation of it is admitted.
    assert_eq!(host.outcome(first), Some(AttemptOutcome::Stopped));
    assert_eq!(host.outcome(second), Some(AttemptOutcome::Cancelled));
    for generation in [1, 2] {
        let record = host.generation(generation);
        assert_eq!(record.production, Production::Cancelled);
        assert!(
            record
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("enrol a new collection")),
            "{record:?}"
        );
    }
    let refused = host.try_admit(3, &[64]);
    assert!(
        matches!(refused, Err(ControllerError::PermissionDenied { .. })),
        "{refused:?}"
    );
    assert_eq!(
        host.web.asked(),
        [Asked::Status, Asked::Create(member_of(1, 0))]
    );
    assert!(passes(&mut uploader, 11_000).await.is_empty());

    // An upload in progress meets it at its completion, and is abandoned at the service.
    let host = Host::open();
    host.admit(1, &[TWO_PARTS]);
    let mut uploader = host.uploader(10_000);
    steps_until(&mut uploader, 10_000, "sent").await;
    host.web.delete_collection(archive_id());
    let steps = passes(&mut uploader, 10_000).await;
    assert_eq!(kinds(&steps), ["collection deleted", "abandoned"]);
    assert_eq!(host.web.stored_objects(), 0);

    // A publication meets it once every object is at the service.
    let host = Host::open();
    host.admit(1, &[64]);
    let mut uploader = host.uploader(10_000);
    steps_until(&mut uploader, 10_000, "accepted").await;
    host.web.delete_collection(archive_id());
    let steps = passes(&mut uploader, 10_000).await;
    assert_eq!(kinds(&steps), ["dispatched", "collection deleted"]);
    assert!(steps[1].describe().contains("enrol a new collection"));
    assert!(host.web.publication(1).is_none());
    assert_eq!(host.generation(1).production, Production::Cancelled);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attempt_the_store_no_longer_holds_is_never_sent() {
    // Ended by another hand between two steps: nothing of it is sent.
    let host = Host::open();
    let upload = host.admit(1, &[64]);
    let mut uploader = host.uploader(10_000);
    assert_eq!(
        uploader
            .step(TimestampMs::new(10_000))
            .await
            .expect("a step"),
        Some(Stepped::Dispatched { sequence: upload })
    );
    host.service
        .note_attempt_stopped(upload, TimestampMs::new(10_500))
        .expect("the attempt is ended elsewhere");
    let report = uploader
        .pass(TimestampMs::new(11_000))
        .await
        .expect("a pass");
    assert!(report.steps.is_empty(), "{report:?}");
    assert!(
        host.web.asked().iter().all(|asked| *asked == Asked::Status),
        "{:?}",
        host.web.asked()
    );

    // Ended while a part is on its way: that part lands, and nothing after it leaves.
    let host = Host::open();
    let upload = host.admit(1, &[THREE_PARTS]);
    let service = Arc::clone(&host.service);
    host.web.when_a_part_arrives(move |number| {
        if number == 1 {
            service
                .note_attempt_stopped(upload, TimestampMs::new(10_500))
                .expect("the attempt is ended elsewhere");
        }
    });
    let mut uploader = host.uploader(10_000);
    let steps = passes(&mut uploader, 11_000).await;
    assert_eq!(kinds(&steps), ["dispatched", "created", "waiting"]);
    assert_eq!(host.web.parts_of("upload-1"), [1]);
    assert_eq!(
        host.web
            .count(|asked| matches!(asked, Asked::Complete(_) | Asked::Publish(_))),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_sent_while_backup_storage_is_off_or_before_the_store_is_reconciled() {
    let mut host = Host::open();
    let upload = host.admit(1, &[64]);
    host.web.turn_backup_off();
    {
        let mut uploader = host.uploader(10_000);
        let report = uploader
            .pass(TimestampMs::new(10_000))
            .await
            .expect("a pass");
        assert_eq!(report.idle, Some(Idle::BackupOff));
        assert!(report.steps.is_empty());
        assert_eq!(
            report.describe(),
            ["managed backup storage is off, so nothing is uploaded until it is turned on"]
        );
    }
    assert_eq!(host.web.asked(), [Asked::Status]);
    assert_eq!(host.outcome(upload), None, "the attempt is still queued");

    // A host that has opened its store and not yet reconciled it sends nothing either.
    host.service = Arc::new(BackupService::open(&host.state).expect("the store opens again"));
    let mut uploader = host.uploader(20_000);
    let report = uploader
        .pass(TimestampMs::new(20_000))
        .await
        .expect("a pass");
    assert!(
        matches!(report.idle, Some(Idle::Unready { .. })),
        "{report:?}"
    );
    assert_eq!(
        uploader
            .step(TimestampMs::new(20_000))
            .await
            .expect("a step"),
        None
    );
    assert_eq!(host.web.asked(), [Asked::Status]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_refused_as_not_permitted_is_abandoned_and_uploaded_again_under_a_new_one() {
    let host = Host::open();
    host.admit(1, &[TWO_PARTS]);
    host.web.fail(Kind::Part, 2, Fault::Forbidden);
    let mut uploader = host.uploader(10_000);
    let first = uploader
        .pass(TimestampMs::new(10_000))
        .await
        .expect("a pass");
    assert_eq!(
        kinds(&first.steps),
        ["dispatched", "created", "abandoned", "waiting"]
    );
    passes(&mut uploader, 11_000).await;
    assert_eq!(host.generation(1).remote, Remote::Published);
    assert_eq!(host.web.parts_of("upload-1"), [1, 2]);
    assert_eq!(host.web.parts_of("upload-2"), [1, 2]);
    assert_eq!(
        host.web
            .count(|asked| *asked == Asked::Abort("upload-1".to_owned())),
        1
    );
    host.web.stored_once();

    // An abandonment the service refuses too leaves the upload as it is, and the next pass goes on
    // under the same identity.
    let host = Host::open();
    host.admit(1, &[TWO_PARTS]);
    host.web.fail(Kind::Part, 2, Fault::Forbidden);
    host.web.fail(Kind::Abort, 1, Fault::Forbidden);
    let mut uploader = host.uploader(10_000);
    let first = uploader
        .pass(TimestampMs::new(10_000))
        .await
        .expect("a pass");
    assert_eq!(kinds(&first.steps), ["dispatched", "created", "waiting"]);
    passes(&mut uploader, 11_000).await;
    assert_eq!(host.generation(1).remote, Remote::Published);
    assert_eq!(host.web.parts_of("upload-1"), [1, 2, 2]);
    assert_eq!(
        host.web
            .count(|asked| *asked == Asked::Create(member_of(1, 0))),
        1
    );
    host.web.stored_once();
}

// ---------------------------------------------------------------------------------------------
// The host's own production: the lease a pass holds, the setup, the count and the release.
// ---------------------------------------------------------------------------------------------

fn files_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                directories.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// A pass that is writing to the staging directory is outside the account privacy mode keeps, so
/// the lease holds the cleanup a fence owes open: the walk of the staging directory is not
/// discharged while the pass runs, the fence cannot be released, and the pass is told to stop. When
/// it has stopped its files are gone and the cleanup completes. The control is the same fence with
/// no pass.
#[test]
fn a_running_pass_holds_the_cleanup_a_fence_owes_open_until_it_has_stopped() {
    let environment = Environment::open();
    let service = environment.service();
    let lease = service.begin_production().expect("a lease");
    let staged = lease
        .stage(
            archive_id(),
            BackupGeneration::new(1),
            object_id(1),
            b"ciphertext",
        )
        .expect("the first object is staged");
    assert!(staged.path.exists());

    privacy(service)
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    assert!(lease.is_cancelled(), "a fence cancels the pass");
    assert!(matches!(
        lease.stage(
            archive_id(),
            BackupGeneration::new(1),
            object_id(2),
            b"more ciphertext"
        ),
        Err(kr_controller::backup::Staging::Cancelled)
    ));

    service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(7_000))
        .expect("cleanup");
    let owed = service.obligations().expect("a read");
    assert!(
        owed.iter()
            .any(|obligation| obligation.kind == ObligationKind::ScanStaging),
        "the walk is not discharged while the pass runs: {owed:?}"
    );
    assert!(
        !service.outstanding_work().expect("a read").is_complete(),
        "privacy mode is not complete while the pass runs"
    );
    assert!(matches!(
        service
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(7_100),
            )
            .expect("a release is attempted"),
        FenceRelease::Pending { .. }
    ));

    drop(lease);
    assert!(
        files_under(&service.staging_root()).is_empty(),
        "the pass took away what it wrote"
    );
    service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(7_200))
        .expect("cleanup");
    assert!(service.obligations().expect("a read").is_empty());
    assert_eq!(
        service
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(7_300),
            )
            .expect("a release"),
        FenceRelease::Released
    );

    // The control: a fence with no pass running is cleaned up on the first try.
    let quiet = Environment::open();
    privacy(quiet.service())
        .fence(PrivacyGeneration::new(1))
        .expect("the fence goes up");
    quiet
        .service()
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(7_000))
        .expect("cleanup");
    assert!(quiet.service().obligations().expect("a read").is_empty());
}

/// A lease is refused to a host privacy mode has stopped, whether the fence is up or only asked
/// for.
#[test]
fn a_lease_is_refused_while_privacy_mode_stops_production() {
    let environment = Environment::open();
    let service = environment.service();
    service
        .accept_privacy_request(PrivacyGeneration::new(1), TimestampMs::new(6_000))
        .expect("the request is accepted");
    assert!(
        matches!(
            service.begin_production(),
            Err(ControllerError::Refused { .. })
        ),
        "a request accepted whose fence is not up counts"
    );
}

/// Content read under one privacy generation is never stamped with a later one. After a complete
/// privacy cycle the generation the content was read under is not the one in force, and the store
/// refuses the generation in the transaction that would write it. The control is the same
/// generation read under the generation in force.
#[test]
fn content_read_before_a_privacy_cycle_is_not_admitted_after_it() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let read_under = {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        let read_under = service.begin_production().expect("a lease").read_under();
        privacy(&service)
            .fence(PrivacyGeneration::new(1))
            .expect("the fence goes up");
        service
            .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(7_000))
            .expect("cleanup");
        assert_eq!(
            service
                .release_fence(
                    PrivacyGeneration::new(1),
                    PrivacyGeneration::new(2),
                    TimestampMs::new(7_100),
                )
                .expect("a release"),
            FenceRelease::Released
        );
        read_under
    };
    let mut store = BackupStore::open(&state).expect("the backup store");
    let rows: Vec<NewObject> = objects
        .iter()
        .map(|object| NewObject {
            object_id: object.object_id(),
            encrypted_object_hash: object.reference().encrypted_object_hash,
            encrypted_len: object.reference().encrypted_len.get(),
            staged_path: state.join("not-written"),
        })
        .collect();
    let offered = |read_under: u64| NewGeneration {
        archive_id: archive_id(),
        backup_generation: BackupGeneration::new(1),
        writer_key_id: producer.writer.key_id(),
        descriptor: sealed.descriptor_bytes.clone(),
        created_at_ms: TimestampMs::new(8_000),
        content_read_under: read_under,
        made_from: Some(MadeFrom {
            fingerprint: Digest256::from_bytes([7; 32]),
            unreadable: vec![Digest256::from_bytes([8; 32])],
        }),
    };
    let refused = store.admit(&offered(read_under), &rows, TimestampMs::new(8_000));
    assert!(
        matches!(refused, Err(ControllerError::Refused { .. })),
        "{refused:?}"
    );
    assert!(store.generations().expect("a read").is_empty());
    store
        .admit(&offered(2), &rows, TimestampMs::new(8_100))
        .expect("content read under the generation in force is admitted");
    assert_eq!(
        store
            .made_from(archive_id(), BackupGeneration::new(1))
            .expect("a read"),
        Some(MadeFrom {
            fingerprint: Digest256::from_bytes([7; 32]),
            unreadable: vec![Digest256::from_bytes([8; 32])],
        })
    );
}

fn a_setup(archive: ArchiveId, producer: &Producer, fingerprint: &str) -> SetupRecord {
    SetupRecord {
        archive_id: archive,
        origin: "https://storage.example".to_owned(),
        account_mark: [9; 32],
        recovery_public_key: *producer.device.public(),
        kit_fingerprint: fingerprint.to_owned(),
        writer_key_id: producer.writer.key_id(),
        producer_key_id: producer.sender.key_id(),
        enabled_at_ms: TimestampMs::new(1_000),
    }
}

/// The setup is one transaction with the writer's enrolment, repeats as itself, refuses another
/// archive without a replacement, keeps what it recorded, and never lowers the count of the last
/// generation made, which a generation admitted raises.
#[test]
fn the_setup_is_written_with_its_writer_repeats_as_itself_and_counts_generations_up() {
    let root = tempfile::tempdir().expect("a disposable directory");
    let mut store = BackupStore::in_memory(&root.path().join("backup")).expect("a store");
    let producer = Producer::generate();
    assert!(store.setup().expect("a read").is_none());

    let record = a_setup(archive_id(), &producer, "ABCD2345");
    assert_eq!(
        store
            .commit_setup(&record, false, TimestampMs::new(1_000))
            .expect("the setup is written"),
        SetupCommit::Written
    );
    assert!(
        store
            .authorises(archive_id(), producer.writer.key_id())
            .expect("a read"),
        "the writer is enrolled in the same transaction"
    );
    assert_eq!(
        store
            .commit_setup(&record, false, TimestampMs::new(1_001))
            .expect("a repeat"),
        SetupCommit::Unchanged
    );
    let other_kit = a_setup(archive_id(), &producer, "ZZZZ2345");
    assert!(matches!(
        store.commit_setup(&other_kit, false, TimestampMs::new(1_002)),
        Err(ControllerError::InvalidArgument(_))
    ));
    let other_archive = a_setup(
        ArchiveId::new(Uuid::from_bytes([0x12; 16])),
        &producer,
        "QQQQ2345",
    );
    assert!(
        matches!(
            store.commit_setup(&other_archive, false, TimestampMs::new(1_003)),
            Err(ControllerError::InvalidArgument(_))
        ),
        "another archive is a replacement, asked for"
    );
    assert_eq!(
        store.setup().expect("a read").expect("a setup").record,
        record
    );

    // The count is raised and never lowered.
    store
        .raise_generation_counter(archive_id(), BackupGeneration::new(3))
        .expect("raised");
    store
        .raise_generation_counter(archive_id(), BackupGeneration::new(2))
        .expect("not lowered");
    assert_eq!(
        store
            .setup()
            .expect("a read")
            .expect("a setup")
            .generation_counter,
        3
    );
}

/// A replacement retires the earlier archive's writer and cancels what the earlier archive had
/// not finished, in the one transaction that writes the new setup, and starts its own count. What
/// the earlier archive had finished is left alone.
#[test]
fn a_replacement_retires_the_earlier_writer_cancels_what_it_had_not_finished_and_counts_afresh() {
    let root = tempfile::tempdir().expect("a disposable directory");
    let service = BackupService::in_memory(&root.path().join("backup")).expect("a service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("reconciliation");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    let record = a_setup(archive_id(), &producer, "ABCD2345");
    service
        .commit_setup(&record, false, TimestampMs::new(1_000), &|write| write())
        .expect("the setup is written");
    let admitted = service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("a generation is admitted");
    assert_eq!(
        service
            .setup()
            .expect("a read")
            .expect("a setup")
            .generation_counter,
        1,
        "admitting a generation raises the count"
    );
    let _ = admitted;

    let next = ArchiveId::new(Uuid::from_bytes([0x12; 16]));
    let replacement = a_setup(next, &producer, "QQQQ2345");
    assert_eq!(
        service
            .commit_setup(&replacement, true, TimestampMs::new(6_000), &|write| write(
            ))
            .expect("the replacement is written"),
        SetupCommit::Replaced {
            earlier: archive_id(),
            cancelled: 1
        }
    );
    let generation = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation is still recorded");
    assert_eq!(generation.production, Production::Cancelled);
    assert!(
        !service
            .authorised_writers()
            .expect("a read")
            .contains(&(archive_id(), producer.writer.key_id())),
        "the earlier archive's writer is retired"
    );
    assert!(
        service
            .authorised_writers()
            .expect("a read")
            .contains(&(next, producer.writer.key_id())),
        "the new archive's writer is enrolled"
    );
    let setup = service.setup().expect("a read").expect("a setup");
    assert_eq!(setup.record, replacement);
    assert_eq!(setup.generation_counter, 0, "the new archive counts afresh");
}

/// The count of an archive is not lowered by anything, direct SQL included, and a setup is never
/// deleted.
#[test]
fn the_database_refuses_to_lower_the_count_or_to_delete_the_setup() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    {
        let mut store = BackupStore::open(&state).expect("the backup store");
        store
            .commit_setup(
                &a_setup(archive_id(), &producer, "ABCD2345"),
                false,
                TimestampMs::new(1_000),
            )
            .expect("the setup is written");
        store
            .raise_generation_counter(archive_id(), BackupGeneration::new(5))
            .expect("raised");
    }
    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    assert!(
        connection
            .execute("UPDATE host_backup SET generation_counter = 1", [])
            .is_err()
    );
    assert!(connection.execute("DELETE FROM host_backup", []).is_err());
    assert!(
        connection
            .execute("UPDATE host_backup SET kit_fingerprint = 'OTHER234'", [])
            .is_err(),
        "a setup of one archive keeps what it recorded"
    );
}

/// The ciphertext of a generation whose production is over leaves the disk, and not before: one
/// still producing keeps its files, one whose upload is open keeps them, and a generation that
/// completed loses them, its rows say so and its directory goes. An unlink that fails leaves the
/// object pending, and the next try finishes it.
#[cfg(unix)]
#[test]
fn finished_ciphertext_leaves_the_disk_and_a_failed_unlink_is_tried_again() {
    use std::os::unix::fs::PermissionsExt as _;

    let environment = Environment::open();
    let service = environment.service();
    let producer = Producer::generate();
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one"), stage(2, "b.cbor", b"two")];
    let admitted = service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    service
        .note_dispatched(admitted.sequence, EXECUTOR, TimestampMs::new(5_100))
        .expect("its upload leaves");
    let before = files_under(&service.staging_root());
    assert_eq!(before.len(), 3, "two members and the manifest are staged");
    assert!(
        !service.has_finished_ciphertext().expect("a read"),
        "a generation still producing keeps its ciphertext"
    );
    assert_eq!(
        service
            .release_finished_ciphertext()
            .expect("a release")
            .objects,
        0
    );

    let publication = dispatch_publication(
        service,
        admitted.sequence,
        BackupGeneration::new(1),
        TimestampMs::new(5_200),
    );
    service
        .note_published(
            publication,
            PrivacyGeneration::INITIAL,
            TimestampMs::new(5_300),
        )
        .expect("the generation is published");

    // A directory that cannot be written to makes the unlink fail.
    let directory = before[0]
        .parent()
        .expect("a generation directory")
        .to_path_buf();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500))
        .expect("the directory is made read-only");
    assert!(service.has_finished_ciphertext().expect("a read"));
    let failed = service.release_finished_ciphertext().expect("a release");
    if failed.pending > 0 {
        // Not a user that can write anywhere (root): the failure cannot be made.
        assert_eq!(failed.objects, 0);
        assert!(failed.failure.is_some());
        assert_eq!(files_under(&service.staging_root()).len(), 3);
        assert!(service.has_finished_ciphertext().expect("a read"));
    }
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
        .expect("the directory is writable again");

    let released = service.release_finished_ciphertext().expect("a release");
    assert_eq!(released.pending, 0);
    assert!(files_under(&service.staging_root()).is_empty());
    assert!(
        !directory.exists(),
        "the generation's directory goes with its last object"
    );
    assert!(
        service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .iter()
            .all(|row| row.local_state == LocalState::Absent)
    );
    assert!(!service.has_finished_ciphertext().expect("a read"));
}

/// A file in the staging directory that no object row names is removed at start, and a file a row
/// names is not, even when the state directory is reached under another name than the one the row
/// was written under.
#[test]
fn unclaimed_staging_is_removed_by_name_and_a_moved_state_directory_keeps_what_it_claims() {
    let root = tempfile::tempdir().expect("a disposable directory");
    let first = root.path().join("first");
    std::fs::create_dir_all(&first).expect("the state directory");
    let producer = Producer::generate();
    let objects = [stage(1, "a.cbor", b"one")];
    {
        let service = BackupService::open(&first).expect("a service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("reconciliation");
        service
            .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
            .expect("the writer is enrolled");
        service
            .admit(
                &producer.seal(1, &objects),
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000),
            )
            .expect("the generation is admitted");
    }
    let second = root.path().join("second");
    std::fs::rename(&first, &second).expect("the state directory is moved");
    let stray = second.join("backup").join("stray-1").join("nothing.krb");
    std::fs::create_dir_all(stray.parent().expect("a directory")).expect("a directory");
    std::fs::write(&stray, b"left by a pass that was killed").expect("a stray file");

    let service = BackupService::open(&second).expect("a service at the moved directory");
    let claimed = files_under(&second.join("backup")).len() - 1;
    assert_eq!(service.remove_unclaimed_staging().expect("a sweep"), 1);
    assert!(!stray.exists());
    assert!(
        !stray.parent().expect("a directory").exists(),
        "the directory it left empty goes"
    );
    assert_eq!(
        files_under(&second.join("backup")).len(),
        claimed,
        "what a row names stays"
    );
}

// ---------------------------------------------------------------------------------------------
// Retention: the host keeps the newest K published generations and deletes the older ones' objects.
// ---------------------------------------------------------------------------------------------

impl Host {
    /// Records the owner's setup for the host's archive, with its writer enrolled.
    fn set_up(&self) {
        self.service
            .commit_setup(
                &a_setup(archive_id(), &self.producer, "ABCD2345"),
                false,
                TimestampMs::new(1_000),
                &|write| write(),
            )
            .expect("the setup is written");
    }

    /// Admits generations `first` to `last` one at a time, each carried to its publication.
    async fn publish_generations(&self, uploader: &mut Uploader, first: u64, last: u64) {
        for generation in first..=last {
            self.admit(generation, &[64]);
            passes(uploader, 10_000 * generation).await;
            assert_eq!(self.generation(generation).remote, Remote::Published);
        }
    }

    fn held_at_the_service(&self, generation: u64) -> bool {
        self.service
            .objects(archive_id(), BackupGeneration::new(generation))
            .expect("a read")
            .iter()
            .all(|object| self.web.stored_bytes(object.object_id).is_some())
    }

    fn deleted_at_the_service(&self, generation: u64) -> bool {
        self.service
            .objects(archive_id(), BackupGeneration::new(generation))
            .expect("a read")
            .iter()
            .all(|object| {
                self.web.stored_bytes(object.object_id).is_none() && object.released_at_ms.is_some()
            })
    }
}

/// With two kept, publishing the third generation deletes the first one's objects at the service
/// and nothing else; the objects of the two newest stay. With three kept, nothing is deleted. The
/// figure is the account's recorded daily snapshots, held between two and the service's chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_keeps_the_newest_published_generations_and_deletes_the_objects_of_older_ones() {
    assert_eq!(generations_kept(0), 2);
    assert_eq!(generations_kept(1), 2, "a figure of one keeps two");
    assert_eq!(generations_kept(5), 5);
    assert_eq!(
        generations_kept(30),
        30,
        "thirty daily snapshots are thirty kept generations"
    );
    assert_eq!(generations_kept(31), 30, "no more than the service's chain");
    assert_eq!(SERVICE_CHAIN_LENGTH, 30);

    let host = Host::open();
    host.set_up();
    host.web.scripted().daily_snapshots = Some(2);
    let mut uploader = host.uploader(10_000);
    host.publish_generations(&mut uploader, 1, 3).await;
    passes(&mut uploader, 40_000).await;
    assert!(host.deleted_at_the_service(1), "older than the newest two");
    assert!(host.held_at_the_service(2));
    assert!(host.held_at_the_service(3));
    // Written down once, asked once.
    let asked = host.web.asked().len();
    assert!(passes(&mut uploader, 50_000).await.is_empty());
    assert_eq!(host.web.asked().len(), asked);
    host.web.nothing_asked_twice();

    // The control: three kept, nothing is deleted.
    let host = Host::open();
    host.set_up();
    host.web.scripted().daily_snapshots = Some(3);
    let mut uploader = host.uploader(10_000);
    host.publish_generations(&mut uploader, 1, 3).await;
    passes(&mut uploader, 40_000).await;
    assert!(host.held_at_the_service(1));
    assert_eq!(deletions(&host), 0);
}

/// A host with no setup deletes nothing by retention, whatever it holds as published.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_with_no_setup_deletes_nothing_by_retention() {
    let host = Host::open();
    host.web.scripted().daily_snapshots = Some(2);
    let mut uploader = host.uploader(10_000);
    host.publish_generations(&mut uploader, 1, 4).await;
    passes(&mut uploader, 50_000).await;
    assert_eq!(deletions(&host), 0);
    assert!(host.held_at_the_service(1));
}

/// The store decides each deletion in the transaction that writes it down, and refuses it for each
/// reason on its own. The control is the same deletion with none of them standing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_store_refuses_a_retention_deletion_for_each_reason_on_its_own() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let one = |store: &mut BackupStore, generation: u64, keep: u64| {
        let object = member_of(generation, 0);
        store.note_retained_deletion_asked(
            archive_id(),
            BackupGeneration::new(generation),
            object,
            keep,
            TimestampMs::new(99_000),
        )
    };
    let counter = AtomicU64::new(0);
    // A host with three published generations and a setup, a fresh one for each case.
    let published = async || {
        let host = Host::open();
        host.set_up();
        let mut uploader = host.uploader(10_000);
        host.publish_generations(&mut uploader, 1, 3).await;
        counter.fetch_add(1, Ordering::SeqCst);
        host
    };

    // The control: generation 1 has two newer ones published.
    let host = published().await;
    let mut store = BackupStore::open(&host.state).expect("the store");
    one(&mut store, 1, 2).expect("asked");
    one(&mut store, 1, 2).expect("asked again, written down once");

    // The floor of two at the store.
    let host = published().await;
    let mut store = BackupStore::open(&host.state).expect("the store");
    assert!(matches!(
        one(&mut store, 1, 1),
        Err(ControllerError::InvalidArgument(_))
    ));
    // The newest generation, and the one before it with only one newer.
    assert!(matches!(
        one(&mut store, 3, 2),
        Err(ControllerError::InvalidArgument(_))
    ));
    assert!(matches!(
        one(&mut store, 2, 2),
        Err(ControllerError::InvalidArgument(_))
    ));

    // An object another generation names.
    let host = published().await;
    rusqlite::Connection::open(host.state.join("backup.sqlite"))
        .expect("the store")
        .execute(
            "INSERT INTO objects (archive_id, backup_generation, object_id, encrypted_hash,
                                  encrypted_len, staged_path, local_state, acknowledged_bytes)
             SELECT archive_id, 2, object_id, encrypted_hash, encrypted_len, staged_path || 'x',
                    'absent', encrypted_len
               FROM objects WHERE backup_generation = 1 AND object_id = ?1",
            rusqlite::params![member_of(1, 0).get().as_bytes().as_slice()],
        )
        .expect("a second generation that names the object");
    let mut store = BackupStore::open(&host.state).expect("the store");
    assert!(matches!(
        one(&mut store, 1, 2),
        Err(ControllerError::Refused { .. })
    ));

    // An attempt of the generation that is still open.
    let host = published().await;
    rusqlite::Connection::open(host.state.join("backup.sqlite"))
        .expect("the store")
        .execute(
            "INSERT INTO outbox (archive_id, backup_generation, step, privacy_generation, status,
                                 enqueued_at_ms)
             VALUES (?1, 1, 'upload', 0, 'queued', 1)",
            rusqlite::params![archive_id().get().as_bytes().as_slice()],
        )
        .expect("an open attempt");
    let mut store = BackupStore::open(&host.state).expect("the store");
    assert!(matches!(
        one(&mut store, 1, 2),
        Err(ControllerError::Refused { .. })
    ));

    // A fence.
    let host = published().await;
    host.service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(98_000))
        .expect("the fence goes up");
    let mut store = BackupStore::open(&host.state).expect("the store");
    assert!(matches!(
        one(&mut store, 1, 2),
        Err(ControllerError::Refused { .. })
    ));

    // A retired writer, and a deletion written down and asked again after the writer was retired.
    let host = published().await;
    {
        let mut store = BackupStore::open(&host.state).expect("the store");
        one(&mut store, 1, 2).expect("asked");
    }
    host.service
        .retire_writer(
            archive_id(),
            host.producer.writer.key_id(),
            TimestampMs::new(98_000),
        )
        .expect("the writer is retired");
    let mut store = BackupStore::open(&host.state).expect("the store");
    assert!(matches!(
        one(&mut store, 1, 2),
        Err(ControllerError::Refused { .. })
    ));
    assert!(matches!(
        one(&mut store, 1, 2),
        Err(ControllerError::Refused { .. })
    ));

    // An archive that is not the setup's.
    let host = published().await;
    let other = ArchiveId::new(Uuid::from_bytes([0x12; 16]));
    host.service
        .commit_setup(
            &a_setup(other, &host.producer, "QQQQ2345"),
            true,
            TimestampMs::new(98_000),
            &|write| write(),
        )
        .expect("a replacement");
    let mut store = BackupStore::open(&host.state).expect("the store");
    assert!(matches!(
        one(&mut store, 1, 2),
        Err(ControllerError::Refused { .. })
    ));

    // A host with no setup.
    let host = Host::open();
    let mut uploader = host.uploader(10_000);
    host.publish_generations(&mut uploader, 1, 3).await;
    let mut store = BackupStore::open(&host.state).expect("the store");
    assert!(matches!(
        one(&mut store, 1, 2),
        Err(ControllerError::Refused { .. })
    ));
    assert!(counter.load(Ordering::SeqCst) >= 6);
}

/// "Not held" is a record that can be false: under an account the archive is not bound to, the
/// service answers "not found" for an object another principal paid for. The store refuses it for
/// an archive that is not the setup's, and records a deletion the service confirmed all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_of_not_held_is_not_recorded_for_an_archive_the_host_is_not_bound_to() {
    let (host, mut uploader) = a_host_with_an_unknown_generation(&[(member_of(1, 0), 64)]).await;
    // A newer generation is published, the first deletion is asked for and its answer never comes.
    for nth in 1..=8 {
        host.web.fail(Kind::Delete, nth, Fault::Dropped);
    }
    host.admit(2, &[64]);
    passes(&mut uploader, 40_000).await;
    let asked = host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .into_iter()
        .find(|object| object.deletion_asked_at_ms.is_some() && object.released_at_ms.is_none())
        .expect("a deletion asked for and not answered");

    // The host is then set up for another archive, and an answer of "not held" for this one says
    // nothing of the object.
    let mut store = BackupStore::open(&host.state).expect("the store");
    let other = ArchiveId::new(Uuid::from_bytes([0x12; 16]));
    store
        .commit_setup(
            &a_setup(other, &host.producer, "QQQQ2345"),
            false,
            TimestampMs::new(50_000),
        )
        .expect("a setup of another archive");
    let refused = store.note_object_released(
        archive_id(),
        BackupGeneration::new(1),
        asked.object_id,
        false,
        TimestampMs::new(60_000),
    );
    assert!(
        matches!(refused, Err(ControllerError::Refused { .. })),
        "{refused:?}"
    );
    // A deletion the service confirmed cannot come from another principal, and is recorded.
    store
        .note_object_released(
            archive_id(),
            BackupGeneration::new(1),
            asked.object_id,
            true,
            TimestampMs::new(60_100),
        )
        .expect("recorded");
}

/// Ciphertext is given back by the cleanup a fence owes and by nothing else while a fence stands:
/// the carrier's release stays out, and the directory of a generation is not taken from under a
/// cleanup that has still to flush it. The control: with no fence the same release goes through.
#[test]
fn finished_ciphertext_is_not_released_under_a_fence_and_the_cleanup_completes() {
    let environment = Environment::open();
    let service = environment.service();
    let producer = Producer::generate();
    service
        .enrol_writer(producer.writer.key_id(), archive_id(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    let objects = [stage(1, "a.cbor", b"one")];
    service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(6_000))
        .expect("the fence goes up");
    service
        .cancel_undispatched_work(PrivacyGeneration::new(1), TimestampMs::new(6_100))
        .expect("the work is taken back");
    assert!(!service.has_finished_ciphertext().expect("a read"));
    assert_eq!(
        service
            .release_finished_ciphertext()
            .expect("a release")
            .objects,
        0,
        "nothing is given back under a fence"
    );
    service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(6_200))
        .expect("the cleanup runs");
    assert!(
        service.obligations().expect("a read").is_empty(),
        "the cleanup finished, with the directories its files were in still there to flush"
    );
    assert_eq!(
        service
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(6_300),
            )
            .expect("a release"),
        FenceRelease::Released
    );
}

/// A setup repeated as itself does not move the binding, so the carrier's tokens are not refused
/// for an iteration by a repeat; a replacement is refused for an archive the host already has
/// generations of.
#[test]
fn a_repeated_setup_leaves_the_binding_and_a_used_archive_is_not_set_up_again() {
    let root = tempfile::tempdir().expect("a disposable directory");
    let service = BackupService::in_memory(&root.path().join("backup")).expect("a service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("reconciliation");
    let producer = Producer::generate();
    let record = a_setup(archive_id(), &producer, "ABCD2345");
    service
        .commit_setup(&record, false, TimestampMs::new(1_000), &|write| write())
        .expect("written");
    let epoch = service.binding().read().epoch;
    assert_eq!(
        service
            .commit_setup(&record, false, TimestampMs::new(1_001), &|write| write())
            .expect("a repeat"),
        SetupCommit::Unchanged
    );
    assert_eq!(service.binding().read().epoch, epoch);

    let objects = [stage(1, "a.cbor", b"one")];
    service
        .admit(
            &producer.seal(1, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        )
        .expect("a generation");
    let next = ArchiveId::new(Uuid::from_bytes([0x12; 16]));
    service
        .commit_setup(
            &a_setup(next, &producer, "QQQQ2345"),
            true,
            TimestampMs::new(6_000),
            &|write| write(),
        )
        .expect("a replacement");
    assert!(
        matches!(
            service.commit_setup(&record, true, TimestampMs::new(7_000), &|write| write()),
            Err(ControllerError::InvalidArgument(_))
        ),
        "a late repeat for the archive that was replaced does not bring it back"
    );
}

/// The publication of `generation` as the writer signs it, or with its signature spoiled.
fn publication_of(
    producer: &Producer,
    generation: u64,
    signed: bool,
) -> BackupGenerationPublication {
    let objects = [stage(0x70, "held.cbor", b"held")];
    let sealed = producer.seal_with_manifest(generation, &objects, object_id(0xf1));
    let payload = BackupGenerationPublicationPayload {
        descriptor: sealed.descriptor.clone(),
        writer_key_id: producer.writer.key_id(),
        published_at_ms: TimestampMs::new(9_000),
    };
    let transcript = kr_crypto::sign::SigningTranscript::from_canonical_bytes(
        kr_protocol::archive::BACKUP_PUBLICATION_DOMAIN,
        payload.signing_input().expect("a publication input"),
    )
    .expect("a transcript");
    let signing = if signed {
        &producer.writer
    } else {
        &AuthorisationKeyPair::generate().expect("another key")
    };
    let signature = kr_crypto::sign::sign(signing, &transcript).expect("a signature");
    BackupGenerationPublication { payload, signature }
}

/// The service names a generation number higher than the host has made, because the host's state
/// is older than the service's chain. The host's count follows the number only when the
/// publication it comes from verifies under the host's own writer key: otherwise the number is only
/// the service's word, and a count raised by it would skip every number below it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_count_follows_the_service_only_for_a_publication_the_writer_signed() {
    for signed in [true, false] {
        let host = Host::open();
        host.set_up();
        host.web.hold(publication_of(&host.producer, 5, signed));
        host.admit(1, &[64]);
        let mut uploader = host.uploader(10_000);
        passes(&mut uploader, 10_000).await;
        assert_eq!(host.generation(1).production, Production::Cancelled);
        let counted = host
            .service
            .setup()
            .expect("a read")
            .expect("a setup")
            .generation_counter;
        assert_eq!(counted, if signed { 5 } else { 1 }, "signed: {signed}");
    }
}

/// A generation after a complete privacy cycle is one privacy mode drew a line under: retention
/// does not delete its objects, whatever newer generations are published. The control is the same
/// host before the cycle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retention_leaves_a_generation_privacy_mode_drew_a_line_under() {
    let host = Host::open();
    host.set_up();
    let mut uploader = host.uploader(10_000);
    host.publish_generations(&mut uploader, 1, 3).await;
    let ask = |generation: u64| {
        let mut store = BackupStore::open(&host.state).expect("the store");
        store.note_retained_deletion_asked(
            archive_id(),
            BackupGeneration::new(generation),
            member_of(generation, 0),
            2,
            TimestampMs::new(99_000),
        )
    };

    host.service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(98_000))
        .expect("the fence goes up");
    host.service
        .cancel_undispatched_work(PrivacyGeneration::new(1), TimestampMs::new(98_100))
        .expect("the work is taken back");
    host.service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(98_200))
        .expect("cleanup");
    assert_eq!(
        host.service
            .release_fence(
                PrivacyGeneration::new(1),
                PrivacyGeneration::new(2),
                TimestampMs::new(98_300),
            )
            .expect("a release"),
        FenceRelease::Released
    );
    assert!(matches!(ask(1), Err(ControllerError::Refused { .. })));

    // The control: a generation admitted after the cycle is deleted in its turn.
    host.publish_generations(&mut uploader, 4, 6).await;
    ask(4).expect("a generation of the generation in force, with two newer published");
}

/// The store decides a deletion the person asks for in the transaction that writes it down, and
/// refuses it for each reason on its own. Neither a privacy fence nor the line privacy mode drew
/// under a generation is one of them: the copies privacy mode lists are what the action is for. The
/// control is the same deletion with none of the reasons standing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_store_refuses_a_deletion_the_person_asks_for_each_reason_on_its_own() {
    let ask = |host: &Host, generation: u64| {
        host.service.ask_deletion(
            archive_id(),
            BackupGeneration::new(generation),
            TimestampMs::new(99_000),
            &|write| write(),
        )
    };
    // A host with two published generations and a setup, a fresh one for each case.
    let published = async || {
        let host = Host::open();
        host.set_up();
        let mut uploader = host.uploader(10_000);
        host.publish_generations(&mut uploader, 1, 2).await;
        host
    };
    let refused = |answer: Result<u64, ControllerError>| {
        assert!(
            matches!(answer, Err(ControllerError::Refused { .. })),
            "{answer:?}"
        );
    };

    // The control: every object of the generation is written down, and asking again changes
    // nothing it wrote.
    let host = published().await;
    assert_eq!(
        ask(&host, 1).expect("asked"),
        2,
        "a member and the manifest"
    );
    let written: Vec<_> = host
        .service
        .objects(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .iter()
        .map(|object| (object.object_id, object.deletion_asked_at_ms))
        .collect();
    assert!(written.iter().all(|(_, asked)| asked.is_some()));
    host.service
        .ask_deletion(
            archive_id(),
            BackupGeneration::new(1),
            TimestampMs::new(99_500),
            &|write| write(),
        )
        .expect("asked again");
    assert_eq!(
        host.service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .iter()
            .map(|object| (object.object_id, object.deletion_asked_at_ms))
            .collect::<Vec<_>>(),
        written,
        "a request already written down is left as it is"
    );
    // The newest generation is deletable too: the person decides what they keep.
    ask(&host, 2).expect("the newest published generation");

    // A generation this host never admitted.
    let host = published().await;
    refused(ask(&host, 9));

    // A privacy fence is not a reason.
    let host = published().await;
    host.service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(98_000))
        .expect("the fence goes up");
    ask(&host, 1).expect("the person's deletion is not stopped by privacy mode");

    // Nor is the line a complete privacy cycle drew under a generation: retention leaves that
    // generation, and the person may not be refused what retention is.
    let host = published().await;
    host.service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(98_000))
        .expect("the fence goes up");
    host.service
        .cancel_undispatched_work(PrivacyGeneration::new(1), TimestampMs::new(98_100))
        .expect("the work is taken back");
    host.service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(98_200))
        .expect("cleanup");
    host.service
        .release_fence(
            PrivacyGeneration::new(1),
            PrivacyGeneration::new(2),
            TimestampMs::new(98_300),
        )
        .expect("a release");
    ask(&host, 1).expect("a generation under the line is the person's to delete");

    // An object another generation names.
    let host = published().await;
    rusqlite::Connection::open(host.state.join("backup.sqlite"))
        .expect("the store")
        .execute(
            "INSERT INTO objects (archive_id, backup_generation, object_id, encrypted_hash,
                                  encrypted_len, staged_path, local_state, acknowledged_bytes)
             SELECT archive_id, 2, object_id, encrypted_hash, encrypted_len, staged_path || 'x',
                    'absent', encrypted_len
               FROM objects WHERE backup_generation = 1 AND object_id = ?1",
            rusqlite::params![member_of(1, 0).get().as_bytes().as_slice()],
        )
        .expect("a second generation that names the object");
    refused(ask(&host, 1));
    assert!(
        host.service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .iter()
            .all(|object| object.deletion_asked_at_ms.is_none()),
        "a refused deletion writes nothing down"
    );

    // An attempt of the generation that is still open.
    let host = published().await;
    rusqlite::Connection::open(host.state.join("backup.sqlite"))
        .expect("the store")
        .execute(
            "INSERT INTO outbox (archive_id, backup_generation, step, privacy_generation, status,
                                 enqueued_at_ms)
             VALUES (?1, 1, 'upload', 0, 'queued', 1)",
            rusqlite::params![archive_id().get().as_bytes().as_slice()],
        )
        .expect("an open attempt");
    refused(ask(&host, 1));

    // A retired writer.
    let host = published().await;
    host.service
        .retire_writer(
            archive_id(),
            host.producer.writer.key_id(),
            TimestampMs::new(98_000),
        )
        .expect("the writer is retired");
    refused(ask(&host, 1));

    // An archive that is not the setup's.
    let host = published().await;
    let other = ArchiveId::new(Uuid::from_bytes([0x12; 16]));
    host.service
        .commit_setup(
            &a_setup(other, &host.producer, "QQQQ2345"),
            true,
            TimestampMs::new(98_000),
            &|write| write(),
        )
        .expect("a replacement");
    refused(ask(&host, 1));

    // A host with no setup.
    let host = Host::open();
    let mut uploader = host.uploader(10_000);
    host.publish_generations(&mut uploader, 1, 2).await;
    refused(ask(&host, 1));
}

/// A generation whose outcome this host could not establish is the person's to delete once a newer
/// generation of the archive is published, because a publication of it landing later would name
/// objects that are gone. Before then it is refused, and the control is the same generation after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_generation_of_unknown_outcome_is_deleted_by_the_person_only_once_a_newer_one_is_published()
 {
    let (host, mut uploader) = a_host_with_an_unknown_generation(&[(member_of(1, 0), 64)]).await;
    host.set_up();
    let ask = || {
        host.service.ask_deletion(
            archive_id(),
            BackupGeneration::new(1),
            TimestampMs::new(99_000),
            &|write| write(),
        )
    };
    assert!(matches!(ask(), Err(ControllerError::Refused { .. })));
    assert!(
        host.service
            .objects(archive_id(), BackupGeneration::new(1))
            .expect("a read")
            .iter()
            .all(|object| object.deletion_asked_at_ms.is_none())
    );

    host.admit(2, &[64]);
    passes(&mut uploader, 40_000).await;
    assert_eq!(host.generation(2).remote, Remote::Published);
    ask().expect("a newer generation is published");
}

/// Under a privacy fence the carrier sends the deletions the person has just asked for and nothing
/// else: a deletion this host decided on for itself and wrote down before privacy mode came on is
/// not sent, because privacy mode's copies go by the person's action and no other. Once the fence is
/// down it is asked again by the rule that wrote it down, as that rule stands then: the person's
/// deletion of generation 2 leaves generations 1 and 3 as the two the host keeps, and generation 1
/// is behind the line privacy mode drew, which only the person's own deletion crosses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn under_a_fence_the_carrier_sends_the_deletions_the_person_asked_for_and_no_others() {
    let host = Host::open();
    host.set_up();
    let mut uploader = host.uploader(10_000);
    host.publish_generations(&mut uploader, 1, 3).await;
    // A retention deletion of generation 1's member, written down and not yet sent.
    BackupStore::open(&host.state)
        .expect("the store")
        .note_retained_deletion_asked(
            archive_id(),
            BackupGeneration::new(1),
            member_of(1, 0),
            2,
            TimestampMs::new(50_000),
        )
        .expect("asked");
    host.service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(98_000))
        .expect("the fence goes up");

    // The control: the fence alone sends nothing.
    assert!(passes(&mut uploader, 60_000).await.is_empty());
    assert_eq!(deletions(&host), 0);

    // The person asks for generation 2: its objects go and no others.
    host.service
        .ask_deletion(
            archive_id(),
            BackupGeneration::new(2),
            TimestampMs::new(61_000),
            &|write| write(),
        )
        .expect("asked");
    passes(&mut uploader, 62_000).await;
    assert!(host.deleted_at_the_service(2));
    assert_eq!(
        deletions(&host),
        2,
        "a member and the manifest of generation 2"
    );
    assert!(host.held_at_the_service(1));
    assert!(host.held_at_the_service(3));

    // A restart forgets which deletions were just asked for and keeps the rows written down: under
    // the fence nothing is sent for generation 1.
    let mut host = host;
    let (mut uploader, _) = host.restart(70_000).await;
    assert!(passes(&mut uploader, 70_000).await.is_empty());
    assert_eq!(deletions(&host), 2);

    // The fence comes down. The account keeps two generations, and with generation 2 being deleted
    // the two are 1 and 3, so retention's request for generation 1 is not one it would make now and
    // is not sent.
    host.web.scripted().daily_snapshots = Some(2);
    host.service
        .cancel_undispatched_work(PrivacyGeneration::new(1), TimestampMs::new(98_100))
        .expect("the work is taken back");
    host.service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(98_200))
        .expect("cleanup");
    host.service
        .release_fence(
            PrivacyGeneration::new(1),
            PrivacyGeneration::new(2),
            TimestampMs::new(98_300),
        )
        .expect("a release");
    passes(&mut uploader, 80_000).await;
    assert!(
        host.held_at_the_service(1),
        "a generation retention would keep now is not deleted by its earlier request"
    );
    assert!(host.held_at_the_service(3));
    assert_eq!(deletions(&host), 2, "only the person's deletion was sent");

    // The control: a newer generation does not send retention's request for generation 1, which
    // is behind privacy mode's line, and the person's own deletion of it is sent.
    host.admit(4, &[64]);
    passes(&mut uploader, 90_000).await;
    assert_eq!(host.generation(4).remote, Remote::Published);
    assert!(host.held_at_the_service(1));
    host.service
        .ask_deletion(
            archive_id(),
            BackupGeneration::new(1),
            TimestampMs::new(91_000),
            &|write| write(),
        )
        .expect("the person asks");
    passes(&mut uploader, 92_000).await;
    assert!(host.deleted_at_the_service(1));
    assert!(host.held_at_the_service(3));
    assert!(host.held_at_the_service(4));
}

/// A deletion retention wrote down and the service did not answer is asked again by retention's
/// rule as it stands then, and not by the person's. The person deletes generation 2, which leaves
/// generations 1 and 3 as the two the host keeps, so the request for generation 1 is not sent; once
/// a fourth generation is published it is one of the older ones again, and the request is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_retention_wrote_down_is_asked_again_only_while_retention_would_make_it() {
    let host = Host::open();
    host.set_up();
    let mut uploader = host.uploader(10_000);
    host.publish_generations(&mut uploader, 1, 3).await;
    // Retention's deletion of generation 1's member, written down and not sent.
    BackupStore::open(&host.state)
        .expect("the store")
        .note_retained_deletion_asked(
            archive_id(),
            BackupGeneration::new(1),
            member_of(1, 0),
            2,
            TimestampMs::new(50_000),
        )
        .expect("asked");
    host.service
        .ask_deletion(
            archive_id(),
            BackupGeneration::new(2),
            TimestampMs::new(60_000),
            &|write| write(),
        )
        .expect("the person asks");
    host.web.scripted().daily_snapshots = Some(2);

    passes(&mut uploader, 70_000).await;
    assert!(host.deleted_at_the_service(2));
    assert!(
        host.held_at_the_service(1),
        "a generation retention would keep now is not deleted by its earlier request"
    );
    assert_eq!(deletions(&host), 2, "only the person's deletion was sent");
    assert!(
        privacy(&host.service)
            .exported()
            .expect("a list")
            .iter()
            .all(|copy| !copy.kind.contains("deletion asked and not yet confirmed")),
        "the list does not say a deletion is asked that the host will not send"
    );

    host.admit(4, &[64]);
    passes(&mut uploader, 80_000).await;
    assert_eq!(host.generation(4).remote, Remote::Published);
    assert!(host.deleted_at_the_service(1));
    assert!(host.held_at_the_service(3));
    assert!(host.held_at_the_service(4));
}

/// While privacy mode is on, a deletion is confirmed before its request leaves only for an object
/// the person has just asked for. A deletion this host decided on for itself and wrote down is not
/// the person's: a pass that read its row before privacy mode came on must not send it after. The
/// control is the same confirmation with no fence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn under_a_fence_only_a_deletion_the_person_just_asked_for_is_confirmed() {
    let host = Host::open();
    host.set_up();
    let mut uploader = host.uploader(10_000);
    host.publish_generations(&mut uploader, 1, 3).await;
    BackupStore::open(&host.state)
        .expect("the store")
        .note_retained_deletion_asked(
            archive_id(),
            BackupGeneration::new(1),
            member_of(1, 0),
            2,
            TimestampMs::new(50_000),
        )
        .expect("asked");
    let confirm = |generation: u64, object: BackupObjectId| {
        host.service
            .confirm_asked_deletion(archive_id(), BackupGeneration::new(generation), object)
    };
    confirm(1, member_of(1, 0)).expect("without a fence a written deletion is confirmed");

    host.service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(98_000))
        .expect("the fence goes up");
    assert!(
        matches!(
            confirm(1, member_of(1, 0)),
            Err(ControllerError::Refused { .. })
        ),
        "the host's own deletion is not confirmed under a fence"
    );

    host.service
        .ask_deletion(
            archive_id(),
            BackupGeneration::new(2),
            TimestampMs::new(99_000),
            &|write| write(),
        )
        .expect("the person asks");
    for object in host
        .service
        .objects(archive_id(), BackupGeneration::new(2))
        .expect("a read")
    {
        confirm(2, object.object_id).expect("the person just asked for it");
    }
}

/// A deletion the person asked for under a privacy fence waits out a delay the service asked for,
/// as any request does: the fence opens the gate to ending work in flight and to nothing else. The
/// control is the same pass once the delay has passed, which sends every request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn under_a_fence_a_deletion_the_person_asked_for_waits_out_the_delay_the_service_asked_for() {
    let host = Host::open();
    host.set_up();
    let mut publisher = host.uploader(10_000);
    host.publish_generations(&mut publisher, 1, 3).await;
    let clock = Moving::new();
    let quiet = Arc::new(Quiet::new(clock.clone()));
    let mut uploader = host.uploader_asked_to_wait(60_000, Arc::clone(&quiet));
    host.service
        .raise_fence(PrivacyGeneration::new(1), TimestampMs::new(98_000))
        .expect("the fence goes up");
    for generation in [1, 2] {
        host.service
            .ask_deletion(
                archive_id(),
                BackupGeneration::new(generation),
                TimestampMs::new(61_000),
                &|write| write(),
            )
            .expect("asked");
    }
    quiet.owe(std::time::Duration::from_secs(600));

    passes(&mut uploader, 62_000).await;
    assert_eq!(deletions(&host), 0, "nothing is sent inside the delay");

    clock.advance(std::time::Duration::from_secs(601));
    passes(&mut uploader, 63_000).await;
    assert!(host.deleted_at_the_service(1));
    assert!(host.deleted_at_the_service(2));
    assert!(host.held_at_the_service(3));
}

/// The end of a production pass tells the cleanup a fence owes, and wakes neither the producer nor
/// the carrier: a pass that failed would otherwise begin again at once and never wait out its
/// delay, and a carrier woken at the end of a pass looks again at once, inside a wait that listens
/// for work, when nothing it reads has changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_a_pass_tells_the_cleanup_a_fence_owes_and_wakes_nothing_else() {
    let environment = Environment::open();
    let service = environment.service();
    let signals = service.signals();
    let lease = service.begin_production().expect("a lease");
    drop(lease);
    assert!(
        signals.lease_ended.notified().now_or_never().is_some(),
        "the cleanup a fence owes is told the pass is over"
    );
    assert!(
        signals.work.notified().now_or_never().is_none(),
        "the carrier is not told"
    );
    assert!(
        signals.produce.notified().now_or_never().is_none(),
        "the producer is not told"
    );
    assert!(
        signals.fence.notified().now_or_never().is_none(),
        "nothing is told of a fence"
    );
}

/// A generation's admission wakes the carrier once, and the end of the pass that made it does not
/// wake it again: a carrier that is told twice looks a second time at once, inside a wait that
/// listens for work. The pass's lease is kept across the admission, so that the wake that is
/// counted is the admission's and the end of the pass is seen apart from it.
#[test]
fn the_admission_of_a_generation_wakes_the_carrier_once() {
    let root = tempfile::tempdir().expect("a disposable directory");
    let service = BackupService::in_memory(&root.path().join("backup")).expect("a service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("reconciliation");
    let producer = Producer::generate();
    service
        .commit_setup(
            &a_setup(archive_id(), &producer, "ABCD2345"),
            false,
            TimestampMs::new(1_000),
            &|write| write(),
        )
        .expect("written");
    let signals = service.signals();
    // What the setup woke is not what is counted.
    assert!(signals.work.notified().now_or_never().is_some());
    let mut first = std::pin::pin!(signals.work.notified());
    first.as_mut().enable();
    let mut second = std::pin::pin!(signals.work.notified());
    second.as_mut().enable();

    let lease = service.begin_production().expect("a lease");
    let objects = [stage(1, "a.cbor", b"one")];
    let sealed = producer.seal(1, &objects);
    let generation = BackupGeneration::new(1);
    for member in &objects {
        lease
            .stage(archive_id(), generation, member.object_id(), member.bytes())
            .expect("a member is staged");
    }
    lease
        .stage(
            archive_id(),
            generation,
            sealed.descriptor.encrypted_manifest.object_id,
            &sealed.encrypted_manifest,
        )
        .expect("the manifest is staged");
    service
        .admit_produced(
            &lease,
            &sealed,
            &objects,
            producer.writer.key_id(),
            MadeFrom {
                fingerprint: Digest256::from_bytes([9; 32]),
                unreadable: Vec::new(),
            },
            TimestampMs::new(5_000),
        )
        .expect("the generation is admitted");
    assert!(
        first.as_mut().now_or_never().is_some(),
        "the admission woke the carrier"
    );
    assert!(
        second.as_mut().now_or_never().is_none(),
        "nothing else has woken it while the pass runs"
    );

    drop(lease);
    assert!(
        second.as_mut().now_or_never().is_none(),
        "the end of the pass did not wake it a second time"
    );
    assert!(
        signals.lease_ended.notified().now_or_never().is_some(),
        "the cleanup a fence owes is told the pass is over"
    );
}

/// A number at or below the last one this host made is not made again, whether or not a
/// generation of that number is still there: cleanup frees numbers, and the count keeps them.
#[test]
fn a_generation_number_at_or_below_the_count_is_not_admitted() {
    let root = tempfile::tempdir().expect("a disposable directory");
    let service = BackupService::in_memory(&root.path().join("backup")).expect("a service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("reconciliation");
    let producer = Producer::generate();
    service
        .commit_setup(
            &a_setup(archive_id(), &producer, "ABCD2345"),
            false,
            TimestampMs::new(1_000),
            &|write| write(),
        )
        .expect("written");
    service
        .raise_generation_counter(archive_id(), BackupGeneration::new(3))
        .expect("the count is raised");
    for number in [2, 3] {
        let objects = [stage(1, "a.cbor", b"one")];
        let refused = service.admit(
            &producer.seal(number, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000),
        );
        assert!(
            matches!(refused, Err(ControllerError::InvalidArgument(_))),
            "{number}: {refused:?}"
        );
    }
    let objects = [stage(1, "a.cbor", b"one")];
    service
        .admit(
            &producer.seal(4, &objects),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_100),
        )
        .expect("the number after the count is admitted");
}

/// A removal is made durable before the cleanup a fence owes is called done: a pass took its file
/// away and the flush of the staging directory failed, so the walk is not discharged, whatever the
/// service remembers; the cleanup finishes once the directory can be flushed. The state is the
/// disk's and the store's, so it holds across opening the service again.
#[test]
fn a_removal_that_could_not_be_flushed_holds_the_cleanup_open_across_a_restart() {
    let (_root, state) = state_directory();
    let refused = {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation");
        let lease = service.begin_production().expect("a lease");
        lease
            .stage(
                archive_id(),
                BackupGeneration::new(1),
                object_id(1),
                b"ciphertext",
            )
            .expect("a file is staged");
        privacy(&service)
            .fence(PrivacyGeneration::new(1))
            .expect("the fence goes up");
        let refused = kr_flush::testing::refuse_flushes_of(service.staging_root());
        drop(lease);
        assert!(
            files_under(&service.staging_root()).is_empty(),
            "the pass took away what it wrote"
        );
        refused
    };

    let service = BackupService::open(&state).expect("the service is opened again");
    service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(7_000))
        .expect("cleanup");
    assert!(
        service
            .obligations()
            .expect("a read")
            .iter()
            .any(|obligation| obligation.kind == ObligationKind::ScanStaging),
        "the walk is not discharged while the removal is not durable"
    );
    drop(refused);
    service
        .run_cleanup(PrivacyGeneration::new(1), TimestampMs::new(7_100))
        .expect("cleanup");
    assert!(
        service.obligations().expect("a read").is_empty(),
        "the directory is flushed and the cleanup completes"
    );
}

/// The sweep of unclaimed files reports success only when the staging directory has been made
/// durable, on every call: a sweep that finds nothing, after one that removed a file and could not
/// flush, is not a sweep that succeeded.
#[test]
fn the_sweep_is_not_done_while_the_staging_directory_cannot_be_flushed() {
    let environment = Environment::open();
    let service = environment.service();
    let root = service.staging_root();
    let strays = root.join("stray-1");
    std::fs::create_dir_all(&strays).expect("a directory of a pass that was killed");
    std::fs::write(strays.join("lost.krb"), b"ciphertext nothing names").expect("a stray file");

    let refused = kr_flush::testing::refuse_flushes_of(root.clone());
    assert!(
        service.remove_unclaimed_staging().is_err(),
        "the file went and the flush failed"
    );
    assert!(files_under(&root).is_empty(), "the stray file is gone");
    assert!(
        service.remove_unclaimed_staging().is_err(),
        "a sweep that finds nothing does not make the failed flush a success"
    );
    drop(refused);
    assert_eq!(service.remove_unclaimed_staging().expect("a sweep"), 0);
}

/// A pass that begins after the daemon was told to stop is cancelled when it is granted, so a
/// look that had not yet taken its lease does not start work the stop was meant to end.
#[test]
fn a_pass_that_begins_after_the_stop_is_cancelled() {
    let environment = Environment::open();
    let service = environment.service();
    let before = service.begin_production().expect("a lease");
    assert!(!before.is_cancelled(), "the control: no stop yet");
    service.stop_production_passes();
    assert!(before.is_cancelled());
    drop(before);
    let after = service.begin_production().expect("a lease");
    assert!(after.is_cancelled());
}

/// The sweep makes the directory of a generation durable as well as the root: a stray file in a
/// directory that stays (it holds something else) is removed, and the flush of that directory
/// failing is a failed sweep.
#[test]
fn the_sweep_is_not_done_while_a_generation_directory_cannot_be_flushed() {
    let environment = Environment::open();
    let service = environment.service();
    let root = service.staging_root();
    let generation = root.join("stray-2");
    std::fs::create_dir_all(generation.join("kept")).expect("a directory that stays");
    std::fs::write(generation.join("lost.krb"), b"ciphertext nothing names").expect("a stray file");

    let refused = kr_flush::testing::refuse_flushes_of(generation.clone());
    assert!(
        service.remove_unclaimed_staging().is_err(),
        "the file went and the flush of its directory failed"
    );
    assert!(generation.join("kept").exists(), "the directory stays");
    drop(refused);
    assert_eq!(service.remove_unclaimed_staging().expect("a sweep"), 0);
}

/// A staging directory that was taken away is not a fault of the sweep: it has nothing to remove
/// and nothing to flush, and the next pass makes it again.
#[test]
fn a_sweep_of_a_staging_directory_that_is_gone_finds_nothing() {
    let environment = Environment::open();
    let service = environment.service();
    let root = service.staging_root();
    std::fs::remove_dir_all(&root).expect("the staging directory is taken away");
    assert_eq!(service.remove_unclaimed_staging().expect("a sweep"), 0);
    let lease = service.begin_production().expect("a lease");
    let staged = lease
        .stage(
            archive_id(),
            BackupGeneration::new(1),
            object_id(1),
            b"ciphertext",
        )
        .expect("the directory is made again");
    assert!(staged.path.exists());
}

// ---------------------------------------------------------------------------------------------
// `backup.checkpoint`: the newest generation a service accepted that this host still keeps.
// ---------------------------------------------------------------------------------------------

/// The service every setup of these cases is made at.
const CHECKPOINT_ORIGIN: &str = "https://storage.example";

/// What the host refuses with when its records are not what a checkpoint is made from.
const CHECKPOINT_UNREADABLE: &str = "this host cannot read its backup records, so it cannot say \
                                     which backup generation it last published";

/// A service over a store file, reconciled as a daemon's is, whose owner has set backups up.
fn service_with_setup(state: &std::path::Path, producer: &Producer) -> BackupService {
    let service = BackupService::open(state).expect("a backup service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation");
    service
        .commit_setup(
            &a_setup(archive_id(), producer, "ABCD2345"),
            false,
            TimestampMs::new(1_000),
            &|write| write(),
        )
        .expect("the setup is written");
    service
}

/// Takes one generation as far as a publication attempt that has left this host. Returns that
/// attempt's sequence and the hash of the generation's encrypted manifest.
fn dispatched_publication(
    service: &BackupService,
    producer: &Producer,
    generation: u64,
) -> (u64, Digest256) {
    let seed = u8::try_from(generation).expect("a small generation");
    let objects = [stage(0x20 + seed, "a.cbor", b"content")];
    let sealed = producer.seal_with_manifest(generation, &objects, object_id(0xf0 + seed));
    let upload = service
        .admit(
            &sealed,
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(5_000 + generation),
        )
        .expect("the generation is admitted")
        .sequence;
    service
        .note_dispatched(upload, EXECUTOR, TimestampMs::new(5_100 + generation))
        .expect("its upload leaves");
    let publication = dispatch_publication(
        service,
        upload,
        BackupGeneration::new(generation),
        TimestampMs::new(5_200 + generation),
    );
    let hash = ArchiveDescriptor::from_canonical_bytes(&sealed.descriptor_bytes)
        .expect("a descriptor")
        .encrypted_manifest
        .encrypted_object_hash;
    (publication, hash)
}

/// Takes one generation to what a service accepted, and returns the hash of its encrypted
/// manifest.
fn accepted_by_the_service(
    service: &BackupService,
    producer: &Producer,
    generation: u64,
) -> Digest256 {
    let (publication, hash) = dispatched_publication(service, producer, generation);
    service
        .note_published(
            publication,
            PrivacyGeneration::INITIAL,
            TimestampMs::new(5_300 + generation),
        )
        .expect("the service holds it");
    hash
}

fn checkpoint_of(generation: u64, hash: Digest256) -> HostCheckpoint {
    HostCheckpoint {
        service_origin: GatewayOrigin::new(CHECKPOINT_ORIGIN).expect("an origin"),
        archive_id: archive_id(),
        backup_generation: BackupGeneration::new(generation),
        encrypted_manifest_hash: hash,
    }
}

/// No setup, no generation, and a generation that no service accepted give no checkpoint,
/// whichever of the three states short of accepted it is in.
#[test]
fn a_host_with_no_accepted_generation_has_no_checkpoint() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    let service = BackupService::open(&state).expect("a backup service");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation");
    assert_eq!(
        service.latest_published().expect("a read"),
        None,
        "no setup"
    );

    service
        .commit_setup(
            &a_setup(archive_id(), &producer, "ABCD2345"),
            false,
            TimestampMs::new(1_000),
            &|write| write(),
        )
        .expect("the setup is written");
    assert_eq!(
        service.latest_published().expect("a read"),
        None,
        "a setup and no generation"
    );

    // Generation 1 is only admitted, 2 has every object at the service, and 3 left a publication
    // whose outcome this host cannot establish.
    for generation in 1_u64..=3 {
        let seed = u8::try_from(generation).expect("a small generation");
        let objects = [stage(0x20 + seed, "a.cbor", b"content")];
        let upload = service
            .admit(
                &producer.seal_with_manifest(generation, &objects, object_id(0xf0 + seed)),
                &objects,
                producer.writer.key_id(),
                TimestampMs::new(5_000 + generation),
            )
            .expect("the generation is admitted")
            .sequence;
        service
            .note_dispatched(upload, EXECUTOR, TimestampMs::new(5_100 + generation))
            .expect("its upload leaves");
        match generation {
            2 => {
                acknowledge_every_object(
                    &service,
                    upload,
                    BackupGeneration::new(2),
                    TimestampMs::new(5_200),
                );
            }
            3 => {
                let publication = dispatch_publication(
                    &service,
                    upload,
                    BackupGeneration::new(3),
                    TimestampMs::new(5_300),
                );
                service
                    .note_attempt_stopped(publication, TimestampMs::new(5_400))
                    .expect("the publication's outcome is unknown");
            }
            _ => {}
        }
    }
    let remotes: Vec<Remote> = (1..=3)
        .map(|generation| {
            service
                .generation(archive_id(), BackupGeneration::new(generation))
                .expect("a read")
                .expect("the generation")
                .remote
        })
        .collect();
    assert_eq!(
        remotes,
        [Remote::Nothing, Remote::Objects, Remote::Unknown],
        "the three states short of accepted"
    );
    assert_eq!(service.latest_published().expect("a read"), None);
}

/// The newest accepted generation is the checkpoint, with the setup's service, and a newer one
/// that no service accepted is not.
#[test]
fn the_newest_accepted_generation_is_the_checkpoint_with_the_setups_origin() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    let service = service_with_setup(&state, &producer);

    let first = accepted_by_the_service(&service, &producer, 1);
    assert_eq!(
        service.latest_published().expect("a read"),
        Some(checkpoint_of(1, first))
    );
    let second = accepted_by_the_service(&service, &producer, 2);
    assert_ne!(first, second, "the two manifests differ");
    assert_eq!(
        service.latest_published().expect("a read"),
        Some(checkpoint_of(2, second)),
        "the newer of two accepted generations"
    );

    // A third generation that is admitted and not accepted is not the checkpoint.
    let objects = [stage(0x23, "a.cbor", b"content")];
    service
        .admit(
            &producer.seal_with_manifest(3, &objects, object_id(0xf3)),
            &objects,
            producer.writer.key_id(),
            TimestampMs::new(6_000),
        )
        .expect("the generation is admitted");
    assert_eq!(
        service.latest_published().expect("a read"),
        Some(checkpoint_of(2, second)),
        "a newer generation no service accepted is not sent"
    );
}

/// A generation whose descriptor a service accepted counts although its production did not
/// complete: the answer reached this host after privacy mode's line.
#[test]
fn a_generation_whose_production_was_cancelled_after_the_service_accepted_it_still_counts() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    let service = service_with_setup(&state, &producer);
    let first = accepted_by_the_service(&service, &producer, 1);

    let (publication, second) = dispatched_publication(&service, &producer, 2);
    service
        .accept_privacy_request(PrivacyGeneration::new(1), TimestampMs::new(6_000))
        .expect("the request is accepted");
    assert_eq!(
        service
            .note_published(
                publication,
                PrivacyGeneration::INITIAL,
                TimestampMs::new(7_000)
            )
            .expect("an answer while this host is stopped"),
        Publication::RetainedArtifact {
            privacy_generation: 0
        }
    );
    let record = service
        .generation(archive_id(), BackupGeneration::new(2))
        .expect("a read")
        .expect("the generation");
    assert_ne!(record.production, Production::Complete);
    assert_eq!(record.remote, Remote::Published);
    assert_ne!(first, second);
    assert_eq!(
        service.latest_published().expect("a read"),
        Some(checkpoint_of(2, second))
    );
}

/// A generation whose every object the host is deleting is no backup the host has, so the
/// checkpoint is the newest generation that is not being deleted, and none once every one is.
#[test]
fn a_generation_the_host_is_deleting_is_left_out() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    let service = service_with_setup(&state, &producer);
    let first = accepted_by_the_service(&service, &producer, 1);
    let second = accepted_by_the_service(&service, &producer, 2);
    let third = accepted_by_the_service(&service, &producer, 3);
    assert_eq!(
        service.latest_published().expect("a read"),
        Some(checkpoint_of(3, third))
    );

    service
        .ask_deletion(
            archive_id(),
            BackupGeneration::new(3),
            TimestampMs::new(8_000),
            &|write| write(),
        )
        .expect("the person asks for every object of the newest generation to go");
    assert_eq!(
        service.latest_published().expect("a read"),
        Some(checkpoint_of(2, second)),
        "the generation being deleted is not the checkpoint, and its row is still published"
    );
    assert_eq!(
        service
            .generation(archive_id(), BackupGeneration::new(3))
            .expect("a read")
            .expect("the generation")
            .remote,
        Remote::Published
    );

    service
        .ask_deletion(
            archive_id(),
            BackupGeneration::new(2),
            TimestampMs::new(8_100),
            &|write| write(),
        )
        .expect("and the one before it");
    assert_eq!(
        service.latest_published().expect("a read"),
        Some(checkpoint_of(1, first)),
        "the next newest is the checkpoint"
    );
    service
        .ask_deletion(
            archive_id(),
            BackupGeneration::new(1),
            TimestampMs::new(8_200),
            &|write| write(),
        )
        .expect("and the first");
    assert_eq!(
        service.latest_published().expect("a read"),
        None,
        "no generation the host keeps"
    );
}

/// What a replaced setup's earlier archive published is not sent: the answer is of the setup's
/// own archive.
#[test]
fn a_replaced_setups_earlier_archive_is_not_sent() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    let service = service_with_setup(&state, &producer);
    accepted_by_the_service(&service, &producer, 1);
    assert!(service.latest_published().expect("a read").is_some());

    let next = ArchiveId::new(Uuid::from_bytes([0x12; 16]));
    service
        .commit_setup(
            &a_setup(next, &producer, "QQQQ2345"),
            true,
            TimestampMs::new(9_000),
            &|write| write(),
        )
        .expect("the replacement is written");
    assert_eq!(
        service.latest_published().expect("a read"),
        None,
        "the earlier archive's generation stays where it is and is not the checkpoint"
    );
}

/// The newest accepted row is the answer or the refusal. A row whose descriptor is missing, does
/// not read, or names another archive or generation is a refusal, and is never skipped for the
/// older row beside it or taken for no generation.
#[test]
fn a_newest_row_the_host_cannot_read_back_is_a_refusal_and_never_the_row_before_it() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    let service = service_with_setup(&state, &producer);
    accepted_by_the_service(&service, &producer, 1);
    let second = accepted_by_the_service(&service, &producer, 2);
    assert_eq!(
        service.latest_published().expect("a read"),
        Some(checkpoint_of(2, second)),
        "the control: the newest row reads back"
    );

    let first_descriptor = service
        .generation(archive_id(), BackupGeneration::new(1))
        .expect("a read")
        .expect("the generation")
        .descriptor
        .expect("a descriptor");
    let second_descriptor = service
        .generation(archive_id(), BackupGeneration::new(2))
        .expect("a read")
        .expect("the generation")
        .descriptor
        .expect("a descriptor");
    // The same generation 2, sealed for another archive.
    let other_archive = {
        let objects = [stage(0x22, "a.cbor", b"content")];
        let mut recipients = ArchiveRecipients::new(CollectionKind::Owned);
        assert!(recipients.add(*producer.device.public()));
        seal_archive(
            &producer.writer,
            &producer.sender,
            &recipients,
            &ArchivePlan {
                archive_id: ArchiveId::new(Uuid::from_bytes([0x44; 16])),
                backup_generation: BackupGeneration::new(2),
                owner_device_id: owner_device(),
                manifest_object_id: object_id(0xf2),
                created_at_ms: TimestampMs::new(1_700_000_000_000),
            },
            &objects,
        )
        .expect("a sealed archive")
        .descriptor_bytes
    };

    let connection =
        rusqlite::Connection::open(state.join("backup.sqlite")).expect("the backup store");
    let set_descriptor = |bytes: Option<&[u8]>| {
        connection
            .execute(
                "UPDATE generations SET descriptor = ?1 WHERE backup_generation = 2",
                rusqlite::params![bytes],
            )
            .expect("the row is changed");
    };
    // The refusal is asserted here, in the body, so that a read that answers where it should
    // refuse fails this case's own assertion.
    let assert_unreadable = |answer: Result<Option<HostCheckpoint>, ControllerError>,
                             what: &str| {
        assert!(
            matches!(
                &answer,
                Err(ControllerError::RegistryUnavailable { detail })
                    if detail.as_str() == CHECKPOINT_UNREADABLE
            ),
            "{what}: the host's refusal was expected, not {answer:?}"
        );
    };
    set_descriptor(None);
    assert_unreadable(service.latest_published(), "no descriptor");
    set_descriptor(Some(b"not a descriptor".as_slice()));
    assert_unreadable(
        service.latest_published(),
        "a descriptor that does not read",
    );
    set_descriptor(Some(first_descriptor.as_slice()));
    assert_unreadable(
        service.latest_published(),
        "a descriptor that names generation 1 on the row of generation 2",
    );
    set_descriptor(Some(other_archive.as_slice()));
    assert_unreadable(
        service.latest_published(),
        "a descriptor that names another archive",
    );
    set_descriptor(Some(second_descriptor.as_slice()));
    assert_eq!(
        service.latest_published().expect("a read"),
        Some(checkpoint_of(2, second)),
        "the control again: the row as it was"
    );
}

/// A newest row numbered 0 is a refusal: no generation is numbered 0, and a checkpoint of one is
/// not one the wire carries. The descriptor beside the row names 0 too, so the row's number is
/// the one thing that is wrong.
#[test]
fn a_newest_row_numbered_0_is_a_refusal() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    let service = service_with_setup(&state, &producer);
    assert_eq!(
        service.latest_published().expect("a read"),
        None,
        "a setup and no generation"
    );

    let numbered_0 = producer
        .seal_with_manifest(0, &[stage(0x20, "a.cbor", b"content")], object_id(0xf0))
        .descriptor_bytes;
    assert_eq!(
        ArchiveDescriptor::from_canonical_bytes(&numbered_0)
            .expect("a descriptor")
            .backup_generation
            .get(),
        0,
        "the descriptor names the number the row will carry"
    );
    // The store admits no generation numbered 0 and rewrites no row's number, so the row is
    // written as a damaged store would hold it.
    rusqlite::Connection::open(state.join("backup.sqlite"))
        .expect("the backup store")
        .execute(
            "INSERT INTO generations
             (archive_id, backup_generation, production, remote, writer_key_id,
              privacy_generation, descriptor, created_at_ms, settled_at_ms, detail)
             VALUES (?1, 0, 'complete', 'published', ?2, 0, ?3, 1000, NULL, NULL)",
            rusqlite::params![
                archive_id().get().as_bytes().as_slice(),
                producer.writer.key_id().as_bytes().as_slice(),
                numbered_0
            ],
        )
        .expect("the row is written");
    let answer = service.latest_published();
    assert!(
        matches!(
            &answer,
            Err(ControllerError::RegistryUnavailable { detail })
                if detail.as_str() == CHECKPOINT_UNREADABLE
        ),
        "a row numbered 0: the host's refusal was expected, not {answer:?}"
    );
}

/// A setup whose service is not an origin, and a store that cannot be read, are refusals: the
/// host does not say it has published nothing.
#[test]
fn a_setup_with_no_origin_and_a_store_that_cannot_be_read_are_refusals() {
    let (_root, state) = state_directory();
    let producer = Producer::generate();
    // The refusal is asserted here, in the body, so that a read that answers where it should
    // refuse fails this case's own assertion.
    let assert_unreadable = |answer: Result<Option<HostCheckpoint>, ControllerError>,
                             what: &str| {
        assert!(
            matches!(
                &answer,
                Err(ControllerError::RegistryUnavailable { detail })
                    if detail.as_str() == CHECKPOINT_UNREADABLE
            ),
            "{what}: the host's refusal was expected, not {answer:?}"
        );
    };
    {
        let service = BackupService::open(&state).expect("a backup service");
        service
            .reconcile(TimestampMs::new(4_000))
            .expect("the startup reconciliation");
        let mut record = a_setup(archive_id(), &producer, "ABCD2345");
        record.origin = "storage.example/path".to_owned();
        service
            .commit_setup(&record, false, TimestampMs::new(1_000), &|write| write())
            .expect("the setup is written");
        accepted_by_the_service(&service, &producer, 1);
        assert_unreadable(
            service.latest_published(),
            "a setup whose service is not an origin",
        );
    }

    let (_other_root, other_state) = state_directory();
    let service = service_with_setup(&other_state, &producer);
    accepted_by_the_service(&service, &producer, 1);
    assert!(service.latest_published().expect("a read").is_some());
    rusqlite::Connection::open(other_state.join("backup.sqlite"))
        .expect("the backup store")
        .execute("ALTER TABLE host_backup RENAME TO host_backup_gone", [])
        .expect("the table is renamed");
    assert_unreadable(service.latest_published(), "a store that cannot be read");
}
