//! A worker's paste of a file's path, asked of a real daemon over its rendezvous endpoint.
//!
//! The worker is the test's own process, which the daemon has on record as the session's worker, and
//! every question and answer crosses the endpoint in the daemon's own frames. Nothing is started and
//! nothing is signalled. The daemon runs the build `kr-test/0`, so a worker built as `kr-worker/0` is
//! of its release and one built as `kr-worker/1` is of an earlier one.

use std::sync::Arc;
use std::time::Duration;

use kr_ipc::endpoint::{Connection, Listener};
use kr_ipc::framed::split;
use kr_protocol::envelope::ControlFrame;
use kr_protocol::error::ErrorCode;
use kr_protocol::frame::StreamKind;
use kr_protocol::hello::{PROTOCOL_VERSION, ReceiveLimits};
use kr_protocol::ids::{ActionId, BuildId};
use kr_protocol::insertion::{
    DraftAnswer, DraftStep, DraftWanted, PasteBegin, PasteReport, PasteSettlement,
};
use kr_protocol::local::{LocalClientKind, LocalHello};
use kr_protocol::paste::PasteReason;
use kr_protocol::scalars::{Bytes, CanonicalSet, Digest256, Nullable, U64, Uuid};
use kr_protocol::signal::SignalAgent;
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AttachmentContribution, AttachmentHandle, ChunkDescriptor,
    DraftCreateParams, DraftRecord, InsertionMethod, InsertionState, UploadBeginParams,
    UploadChunkParams, UploadFinishParams,
};
use kr_worker::privacy::PrivacyGeneration;

use crate::privacy::Published;
use crate::service::a_close_a_worker_never_answers::{self as fake, Silent};

/// A worker of the daemon's own release.
const THIS_RELEASE: &str = "kr-worker/0";

/// A worker that outlived an update of the daemon.
const ANOTHER_RELEASE: &str = "kr-worker/1";

/// How long one exchange with the daemon may take before the case fails.
const EXCHANGE: Duration = Duration::from_secs(60);

/// The rendezvous endpoint of a world, served for as long as this value lives.
struct Door {
    serving: tokio::task::JoinHandle<crate::error::Result<()>>,
}

impl Drop for Door {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

fn open_the_door(world: &Silent) -> Door {
    let endpoint = world
        ._temp
        .environment()
        .rendezvous_endpoint()
        .expect("a rendezvous endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the rendezvous endpoint");
    Door {
        serving: tokio::spawn(Arc::clone(&world.controller).serve_rendezvous(listener)),
    }
}

/// Puts one question about a draft to the daemon as the session's worker, built as `build`, and
/// returns the answer. The exchange has a time of its own.
async fn ask(world: &Silent, build: &str, step: DraftStep) -> DraftAnswer {
    exchange(world, build, step, true).await
}

async fn exchange(world: &Silent, build: &str, step: DraftStep, offer: bool) -> DraftAnswer {
    tokio::time::timeout(EXCHANGE, async {
        let endpoint = world
            ._temp
            .environment()
            .rendezvous_endpoint()
            .expect("a rendezvous endpoint");
        let connection = Connection::connect(&endpoint)
            .await
            .expect("connects to the rendezvous endpoint");
        let (mut reader, mut writer) = split(connection, StreamKind::Control);
        let mut capabilities = CanonicalSet::new();
        if offer {
            capabilities.insert(
                kr_protocol::ids::CapabilityId::new(
                    kr_protocol::paste::PASTE_SETTLEMENT_CAPABILITY,
                )
                .expect("capability"),
            );
        }
        writer
            .write_message(&ControlFrame::Hello(LocalHello {
                offered_versions: vec![PROTOCOL_VERSION],
                build_id: BuildId::new(build).expect("a build identifier"),
                client: LocalClientKind::Worker,
                capabilities,
                max_receive: ReceiveLimits::default(),
                origin: None,
            }))
            .await
            .expect("the hello is written");
        let acknowledged: ControlFrame = reader.read_message().await.expect("acknowledged");
        assert!(matches!(acknowledged, ControlFrame::HelloAck(_)));
        let ControlFrame::HelloAck(ack) = acknowledged else {
            unreachable!()
        };
        assert_eq!(ack.role, kr_protocol::local::LocalRole::Rendezvous);
        assert_eq!(
            kr_protocol::paste::supports_paste_settlement(&ack.capabilities),
            offer
        );
        if matches!(step, DraftStep::PasteBegin(_) | DraftStep::PasteReport(_)) {
            assert!(offer);
        }
        writer
            .write_message(&ControlFrame::DraftWanted(Box::new(DraftWanted {
                session_id: world.session_id,
                actor_id: the_owner(),
                step,
            })))
            .await
            .expect("the question is written");
        let answer: ControlFrame = reader.read_message().await.expect("answered");
        let ControlFrame::DraftAnswer(answer) = answer else {
            panic!("the daemon answered {answer:?}");
        };
        *answer
    })
    .await
    .expect("the daemon answered within the time of the exchange")
}

/// The principal that owns the drafts of these cases.
fn the_owner() -> kr_protocol::ids::ActorId {
    kr_protocol::ids::ActorId::new("local:test").expect("a principal")
}

/// Publishes one small file for the world's session.
fn a_published_file(
    world: &Silent,
    owner: &kr_protocol::ids::ActorId,
    name: &str,
) -> AttachmentHandle {
    let service = world.controller.transfer().service();
    let bytes = name.as_bytes().to_vec();
    let digest = Digest256::from_bytes(kr_cbor::sha256(&bytes));
    let begun = service
        .upload_begin(
            owner,
            &UploadBeginParams {
                environment_id: world.environment_id,
                session_id: Nullable::some(world.session_id),
                device_id: Nullable::null(),
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest,
                declared_media_type: "application/octet-stream".to_owned(),
                original_file_name: name.to_owned(),
            },
            None,
            None,
        )
        .expect("reserves the upload");
    service
        .upload_chunk(
            owner,
            &UploadChunkParams {
                transfer_id: begun.transfer_id,
                chunk: ChunkDescriptor {
                    index: U64::new(0),
                    byte_len: U64::new(bytes.len() as u64),
                    digest,
                },
                bytes: Bytes::new(bytes.clone()),
            },
            None,
        )
        .expect("takes the chunk");
    service
        .upload_finish(
            owner,
            &UploadFinishParams {
                transfer_id: begun.transfer_id,
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest,
            },
            None,
        )
        .expect("publishes the file")
        .handle
}

/// A draft of the world's session with one file bound to be inserted by hand, as the phone binds it.
fn a_draft_with_a_file(world: &Silent) -> (DraftRecord, AttachmentHandle) {
    for_actor(world, &the_owner())
}

pub(super) fn for_actor(
    world: &Silent,
    owner: &kr_protocol::ids::ActorId,
) -> (DraftRecord, AttachmentHandle) {
    let service = world.controller.transfer().service();
    let created = service
        .draft_create(
            owner,
            &DraftCreateParams {
                environment_id: world.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(world.session_id),
                application_instance_id: Nullable::null(),
                text: "a draft".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect("creates the draft")
        .draft;
    let handle = a_published_file(world, owner, "photo.png");
    let bound = service
        .draft_add_attachment(
            owner,
            &AgentDraftAddAttachmentParams {
                draft_id: created.draft_id,
                expected_revision: created.revision,
                transfer_id: handle.transfer_id,
                contribution: AttachmentContribution {
                    operation_id: "attach".to_owned(),
                    accepted_media_types: vec![handle.declared_media_type.clone()],
                    max_byte_len: U64::new(1024),
                    max_count: U64::new(4),
                    insertion_method: InsertionMethod::ManualTerminalWorkflow,
                    external_destination: Nullable::null(),
                    model_media_capability: false,
                },
            },
            None,
            None,
        )
        .expect("binds the file")
        .draft;
    (bound, handle)
}

fn read(world: &Silent, draft: &DraftRecord) -> DraftRecord {
    world
        .controller
        .transfer()
        .service()
        .draft(&the_owner(), draft.draft_id)
        .expect("reads the draft")
}

fn state_of(draft: &DraftRecord, handle: &AttachmentHandle) -> Option<InsertionState> {
    draft
        .attachments
        .iter()
        .find(|attachment| attachment.handle.transfer_id == handle.transfer_id)
        .map(|attachment| attachment.state)
}

/// The claim of the paste of `handle`, at the attempt the draft's facts give the binding, read
/// through the daemon as the worker reads them.
async fn begin_of(world: &Silent, draft: &DraftRecord, handle: &AttachmentHandle) -> PasteBegin {
    let answer = ask(
        world,
        THIS_RELEASE,
        DraftStep::Facts {
            draft_id: draft.draft_id,
        },
    )
    .await;
    let DraftAnswer::Facts(facts) = answer else {
        panic!("the draft's facts were not given: {answer:?}");
    };
    assert_eq!(facts.revision, draft.revision);
    let attempt = facts
        .bindings
        .iter()
        .find(|binding| binding.transfer_id == handle.transfer_id)
        .expect("the file is bound")
        .attempt;
    PasteBegin {
        action_id: ActionId::new(Uuid::from_bytes([21; 16])),
        draft_id: draft.draft_id,
        transfer_id: handle.transfer_id,
        shown_revision: draft.revision,
        binding_occurrence: draft.revision,
        attempt,
        payload_digest: Digest256::from_bytes([4; 32]),
        product: SignalAgent::ClaudeCode,
        group: U64::new(4242),
        deadline_boot_ms: U64::new(u64::MAX),
    }
}

pub(super) fn report_of(begin: &PasteBegin, outcome: PasteSettlement) -> DraftStep {
    DraftStep::PasteReport(PasteReport {
        action_id: begin.action_id,
        draft_id: begin.draft_id,
        transfer_id: begin.transfer_id,
        shown_revision: begin.shown_revision,
        binding_occurrence: begin.binding_occurrence,
        attempt: begin.attempt,
        payload_digest: begin.payload_digest,
        product: begin.product,
        group: begin.group,
        outcome,
    })
}

fn journal(world: &Silent) -> rusqlite::Connection {
    rusqlite::Connection::open(kr_transfer::staging::StagingArea::store_path(
        &world._temp.environment(),
    ))
    .expect("opens the journal")
}

/// How many pastes the journal holds a record of, whatever came of them.
fn records_of_pastes(world: &Silent) -> i64 {
    journal(world)
        .query_row("SELECT COUNT(*) FROM paste_settlements", [], |row| {
            row.get(0)
        })
        .expect("counts the records")
}

/// What the journal keeps of the one paste it holds: how it was settled, the product and the group.
fn the_record_of_the_paste(world: &Silent) -> (String, String, i64) {
    journal(world)
        .query_row(
            "SELECT outcome, product, foreground_group FROM paste_settlements",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("reads the record")
}

/// A claim made by a worker of another release than the daemon's is refused with the words that tell
/// the person to start a new session, and the journal holds no record of it. The same claim from a
/// worker of the daemon's own release is taken, which is the control, and the report of that claim
/// from the worker of the other release is taken too, so a claim made before an update is settled
/// after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claim_from_a_worker_of_another_release_is_refused_and_its_report_is_taken() {
    let world = fake::fake_worker(None).await;
    let _door = open_the_door(&world);
    let (draft, handle) = a_draft_with_a_file(&world);
    let begin = begin_of(&world, &draft, &handle).await;
    assert_eq!(records_of_pastes(&world), 0, "nothing is claimed yet");

    let answer = ask(
        &world,
        ANOTHER_RELEASE,
        DraftStep::PasteBegin(begin.clone()),
    )
    .await;
    let DraftAnswer::Refused(refusal) = answer else {
        panic!("a claim from a worker of another release is refused: {answer:?}");
    };
    assert_eq!(refusal.code, PasteReason::NewSessionNeeded.code());
    assert_eq!(refusal.message, PasteReason::NewSessionNeeded.words());
    assert_eq!(records_of_pastes(&world), 0, "the refusal left no claim");
    assert_eq!(
        read(&world, &draft),
        draft,
        "the refusal changed nothing of the draft"
    );

    // The report of a claim that was never made is the service's refusal, not the release's: the
    // report is taken from a worker of any release.
    let answer = ask(
        &world,
        ANOTHER_RELEASE,
        report_of(&begin, PasteSettlement::Restored),
    )
    .await;
    let DraftAnswer::Refused(unclaimed) = answer else {
        panic!("no paste was claimed under the action: {answer:?}");
    };
    assert_ne!(unclaimed.message, PasteReason::NewSessionNeeded.words());

    let answer = ask(&world, THIS_RELEASE, DraftStep::PasteBegin(begin.clone())).await;
    let DraftAnswer::PasteClaim(claim) = answer else {
        panic!("a claim from a worker of the daemon's release is taken: {answer:?}");
    };
    assert_eq!(claim.grant.transfer_id, handle.transfer_id);
    assert_eq!(records_of_pastes(&world), 1, "the claim is recorded");
    let claimed = read(&world, &draft);
    assert_eq!(state_of(&claimed, &handle), Some(InsertionState::Inserting));
    assert_eq!(claimed.revision.get(), draft.revision.get() + 1);

    let answer = ask(
        &world,
        ANOTHER_RELEASE,
        report_of(&begin, PasteSettlement::Restored),
    )
    .await;
    let DraftAnswer::PasteReported(reported) = answer else {
        panic!("the report of a claim that exists is taken from any release: {answer:?}");
    };
    assert_eq!(reported.settlement, PasteSettlement::Restored);
    assert_eq!(
        state_of(&read(&world, &draft), &handle),
        Some(InsertionState::Recorded),
        "the binding is put back"
    );
}

/// What a paste left behind once it was claimed, reported as pasted and reported again, under
/// privacy mode on or off at the report.
struct Settled {
    first: DraftAnswer,
    repeat: DraftAnswer,
    record: (String, String, i64),
    binding: Option<InsertionState>,
}

async fn a_paste_settled(private: bool) -> Settled {
    let world = fake::fake_worker(None).await;
    let _door = open_the_door(&world);
    let (draft, handle) = a_draft_with_a_file(&world);
    let begin = begin_of(&world, &draft, &handle).await;
    let answer = ask(&world, THIS_RELEASE, DraftStep::PasteBegin(begin.clone())).await;
    assert!(
        matches!(answer, DraftAnswer::PasteClaim(_)),
        "the paste is claimed: {answer:?}"
    );

    world.controller.privacy.state().set(Published {
        generation: PrivacyGeneration::new(1),
        private,
        ..Published::default()
    });
    let first = ask(
        &world,
        THIS_RELEASE,
        report_of(&begin, PasteSettlement::Pasted),
    )
    .await;
    let repeat = ask(
        &world,
        THIS_RELEASE,
        report_of(&begin, PasteSettlement::Pasted),
    )
    .await;
    Settled {
        first,
        repeat,
        record: the_record_of_the_paste(&world),
        binding: state_of(&read(&world, &draft), &handle),
    }
}

/// A paste reported while privacy mode is on is settled and keeps nothing: the journal holds the
/// record as withheld, with no product and no group, and a repeat of the report is told that the
/// result is not kept. The control is the same paste with privacy mode off, which keeps its product
/// and group and answers a repeat as it answered the first report.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paste_reported_under_privacy_mode_keeps_no_product_and_no_group() {
    let open = a_paste_settled(false).await;
    let DraftAnswer::PasteReported(first) = open.first else {
        panic!("the report is taken: {:?}", open.first);
    };
    assert_eq!(first.settlement, PasteSettlement::Pasted);
    assert_eq!(open.repeat, DraftAnswer::PasteReported(first));
    assert_eq!(open.binding, None, "the file is no longer bound");
    assert_ne!(open.record.0, "withheld");
    assert_eq!(open.record.1, SignalAgent::ClaudeCode.as_str());
    assert_eq!(open.record.2, 4242);

    let private = a_paste_settled(true).await;
    let DraftAnswer::PasteReported(first) = private.first else {
        panic!("the report is taken: {:?}", private.first);
    };
    assert_eq!(first.settlement, PasteSettlement::Pasted);
    assert_eq!(private.binding, None, "the file is no longer bound");
    let DraftAnswer::Refused(repeat) = private.repeat else {
        panic!("a repeat of a report settled under privacy mode is refused");
    };
    assert_eq!(repeat.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        private.record,
        ("withheld".to_owned(), String::new(), 0),
        "the record keeps no product and no group"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_legacy_exchange_serves_facts_but_neither_claims_nor_settles() {
    let world = fake::fake_worker(None).await;
    let _door = open_the_door(&world);
    let (draft, handle) = a_draft_with_a_file(&world);
    let facts = exchange(
        &world,
        THIS_RELEASE,
        DraftStep::Facts {
            draft_id: draft.draft_id,
        },
        false,
    )
    .await;
    assert!(matches!(facts, DraftAnswer::Facts(_)));
    let begin = begin_of(&world, &draft, &handle).await;
    // Exercise refusal at the receiving boundary. A legacy sender transmits no new frame.
    let refused = |step| {
        let wanted = DraftWanted {
            session_id: world.session_id,
            actor_id: the_owner(),
            step,
        };
        let controller = &world.controller;
        async move {
            let peer = kr_ipc::peer::PeerIdentity {
                uid: 0,
                gid: 0,
                pid: Some(std::process::id()),
            };
            let worker = BuildId::new(THIS_RELEASE).expect("build");
            let answer = controller.draft_wanted(wanted, &peer, &worker, false).await;
            let DraftAnswer::Refused(error) = answer else {
                panic!("unnegotiated step accepted")
            };
            assert_eq!(error.code, ErrorCode::UnsupportedCapability);
        }
    };
    refused(DraftStep::PasteBegin(begin.clone())).await;
    assert_eq!(records_of_pastes(&world), 0);
    assert_eq!(read(&world, &draft), draft);
    let claimed = ask(&world, THIS_RELEASE, DraftStep::PasteBegin(begin.clone())).await;
    assert!(matches!(claimed, DraftAnswer::PasteClaim(_)));
    let pending = read(&world, &draft);
    let delayed = report_of(&begin, PasteSettlement::PastedWithOpenRequest);
    refused(delayed.clone()).await;
    assert_eq!(read(&world, &draft), pending);
    assert_eq!(state_of(&pending, &handle), Some(InsertionState::Inserting));
    let recorded = ask(&world, ANOTHER_RELEASE, delayed.clone()).await;
    let DraftAnswer::PasteReported(ref kept) = recorded else {
        panic!("report refused")
    };
    assert_eq!(kept.settlement, PasteSettlement::PastedWithOpenRequest);
    assert_eq!(ask(&world, THIS_RELEASE, delayed).await, recorded);
    assert_eq!(state_of(&read(&world, &draft), &handle), None);
    assert_eq!(records_of_pastes(&world), 1);
    world.serving.abort();
}
