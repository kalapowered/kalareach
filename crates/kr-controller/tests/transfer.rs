//! The transfer methods through the real control daemon, on both of its endpoints.
//!
//! The seven methods are dispatched through the daemon's own admission path, a lost reply is
//! resolved from the retained record, the draft and media methods run under the daemon's authority,
//! and an upload is resumable by identifier.
//!
//! These run the real endpoints, the real handshake, the real envelope checks and the real store.
//! A 1 MiB chunk does not fit a control frame, so the chunk traffic runs on the attachment-chunk
//! endpoint, which is the whole reason that endpoint exists.

use std::sync::Arc;

use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::ControllerIdentity;
#[cfg(unix)]
use kr_protocol::envelope::MutationRequest;
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::frame::StreamKind;
use kr_protocol::ids::{
    ActionId, AgentBindingRevision, ApplicationInstanceId, BuildId, EnvironmentId, SessionEpoch,
    SessionId, TransferId,
};
use kr_protocol::limits::UPLOAD_CHUNK_LEN;
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::scalars::{Bytes, Digest256, Nullable, U64};
use kr_protocol::transfer::{
    ChunkBitmap, ChunkDescriptor, ChunkLayout, DownloadBeginParams, DownloadBeginResult,
    DownloadSource, DraftCreateParams, DraftCreateResult, DraftUpdateParams, DraftUpdateResult,
    UploadBeginParams, UploadBeginResult, UploadFinishParams, UploadFinishResult, UploadState,
    UploadStatusParams, UploadStatusResult,
};
use kr_transfer::chunks::{ChunkChannel, chunk_endpoint};

/// A supervisor that starts nothing. These tests create no sessions.
#[derive(Debug)]
struct RefusingSupervisor;

impl WorkerSupervisor for RefusingSupervisor {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: "this test starts no workers".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that starts nothing"
    }
}

struct Host {
    controller: Arc<Controller>,
    environment_id: EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    chunks: kr_ipc::paths::Endpoint,
    clients: tokio::task::JoinHandle<kr_controller::error::Result<()>>,
    chunk_task: tokio::task::JoinHandle<()>,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
}

impl Host {
    /// Ends this daemon the way its process ending would end it, and returns the environment.
    ///
    /// Both endpoints are released before this returns: the tasks that hold the listeners are
    /// stopped and awaited, so a replacement daemon binding the same addresses finds them free.
    async fn stop(self) -> kr_ipc::testing::TempHost {
        self.clients.abort();
        self.chunk_task.abort();
        let _ = self.clients.await;
        let _ = self.chunk_task.await;
        drop(self.controller);
        self.temp
    }
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

async fn host() -> Host {
    host_on(kr_ipc::testing::TempHost::create()).await
}

/// Starts a daemon on an environment that may already hold a transfer journal.
async fn host_on(temp: kr_ipc::testing::TempHost) -> Host {
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let controller = start_controller(&environment, environment_id).await;
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let clients = tokio::spawn(Arc::clone(&controller).serve_clients(listener));
    // The attachment-chunk endpoint belongs to whoever runs the daemon, exactly as the control
    // endpoint does, so these tests bind it and own the task that serves it.
    let chunk_listener = kr_controller::transfer::bind_chunk_endpoint(&environment)
        .expect("binds the attachment-chunk endpoint");
    let chunk_task = tokio::spawn(kr_controller::transfer::serve_chunks(
        Arc::downgrade(&controller),
        chunk_listener,
    ));
    let chunks = chunk_endpoint(&environment).expect("an addressable chunk endpoint");
    Host {
        temp,
        controller,
        environment_id,
        endpoint,
        chunks,
        clients,
        chunk_task,
    }
}

/// What a daemon in this suite is started with.
fn setup(
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: EnvironmentId,
) -> ControllerSetup {
    let secrets = environment.secrets_dir();
    ControllerSetup {
        paths: environment.clone(),
        environment_id,
        identity: Box::new(move || {
            let store = open_store_in(&secrets).expect("a secret store for the test environment");
            Ok(
                ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                    .expect("an identity"),
            )
        }),
        secret_store: StoreSelection::File,
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        supervisor: Box::new(RefusingSupervisor),
        worker_program: std::path::PathBuf::from("/nonexistent/kr-worker"),
        build_id: build(),
        release: "0".to_owned(),
        shell_packages: None,
        terminal: Box::new(kr_controller::supervision::NoTerminal),
    }
}

/// Starts the controller, waiting for a daemon this one replaces to let go of the environment
/// ([`kr_controller::testing::taken_over`]).
///
/// Anything other than the environment still being held fails at once, with what it said and how
/// long the start had been going.
async fn start_controller(
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: EnvironmentId,
) -> Arc<Controller> {
    let started = std::time::Instant::now();
    kr_controller::testing::taken_over(|| Controller::start(setup(environment, environment_id)))
        .await
        .unwrap_or_else(|error| {
            panic!(
                "the daemon did not start in {:.1?}: {error}",
                started.elapsed()
            )
        })
}

async fn client(host: &Host) -> LocalClient {
    LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects to the control endpoint")
}

async fn channel(host: &Host) -> ChunkChannel {
    ChunkChannel::connect(&host.chunks, build())
        .await
        .expect("connects to the attachment-chunk endpoint")
}

fn digest(bytes: &[u8]) -> Digest256 {
    Digest256::from_bytes(kr_cbor::sha256(bytes))
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| u8::try_from((index * 17 + 3) % 251).unwrap_or(0))
        .collect()
}

fn chunk_of(bytes: &[u8], index: u64) -> (ChunkDescriptor, Bytes) {
    let layout = ChunkLayout::for_length(bytes.len() as u64);
    let offset = layout.offset_of(index).expect("an index in the layout");
    let len = layout.length_of(index).expect("an index in the layout");
    let start = usize::try_from(offset).expect("an addressable offset");
    let end = start + usize::try_from(len).expect("an addressable length");
    let payload = &bytes[start..end];
    (
        ChunkDescriptor {
            index: U64::new(index),
            byte_len: U64::new(len),
            digest: digest(payload),
        },
        Bytes::new(payload.to_vec()),
    )
}

fn typed<T: kr_protocol::wire::WireMessage>(value: &ParamsValue) -> T {
    value.to_typed().expect("a result of the declared shape")
}

fn begin_params(host: &Host, bytes: &[u8], name: &str) -> UploadBeginParams {
    UploadBeginParams {
        environment_id: host.environment_id,
        session_id: Nullable::null(),
        device_id: Nullable::null(),
        declared_byte_len: U64::new(bytes.len() as u64),
        declared_digest: digest(bytes),
        declared_media_type: "application/octet-stream".to_owned(),
        original_file_name: name.to_owned(),
    }
}

/// KR-REQ-14.07: the seven transfer methods reach the service through the daemon's own admission
/// path, on the endpoint each one's frame size needs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_and_a_download_run_end_to_end_over_the_two_endpoints() {
    let host = host().await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    // One full chunk and a remainder: the first frame is the largest one the protocol allows.
    let bytes = pattern(UPLOAD_CHUNK_LEN + 4096);

    let begun: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &begin_params(&host, &bytes, "notes.bin"),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.begin succeeds"),
    );
    assert_eq!(begun.layout.chunk_count, U64::new(2));

    for index in 0..begun.layout.chunk_count.get() {
        let (chunk, payload) = chunk_of(&bytes, index);
        let accepted = chunks
            .send_chunk(
                &ActionTarget::environment(host.environment_id),
                begun.transfer_id,
                chunk,
                payload,
            )
            .await
            .expect("upload.chunk succeeds on the attachment endpoint");
        assert_eq!(accepted.index, U64::new(index));
        assert!(!accepted.duplicate);
    }

    let status: UploadStatusResult = typed(
        &control
            .request(
                Method::UploadStatus,
                &UploadStatusParams {
                    transfer_id: begun.transfer_id,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.status succeeds"),
    );
    assert_eq!(status.state, UploadState::Receiving);
    let bitmap = ChunkBitmap::decode(&status.received_chunks, status.layout.chunk_count.get())
        .expect("a bitmap for this layout");
    assert!(bitmap.is_complete(), "every chunk arrived");

    let finished: UploadFinishResult = typed(
        &control
            .mutate(
                Method::UploadFinish,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &UploadFinishParams {
                    transfer_id: begun.transfer_id,
                    declared_byte_len: U64::new(bytes.len() as u64),
                    declared_digest: digest(&bytes),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.finish succeeds"),
    );
    assert!(!finished.already_published);
    assert_eq!(finished.handle.content_digest, digest(&bytes));
    assert_eq!(finished.handle.environment_id, host.environment_id);

    // The published attachment is an immutable source, and its chunks come back over the same
    // attachment endpoint.
    let download: DownloadBeginResult = typed(
        &control
            .request(
                Method::DownloadBegin,
                &DownloadBeginParams {
                    environment_id: host.environment_id,
                    resume_transfer_id: Nullable::null(),
                    source: Nullable::some(DownloadSource::Attachment {
                        transfer_id: finished.handle.transfer_id,
                    }),
                    device_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("download.begin succeeds"),
    );
    assert_eq!(download.byte_len, U64::new(bytes.len() as u64));
    assert_eq!(download.content_digest, digest(&bytes));
    let mut assembled = Vec::new();
    for index in 0..download.layout.chunk_count.get() {
        let chunk = chunks
            .read_chunk(download.transfer_id, index)
            .await
            .expect("download.chunk succeeds on the attachment endpoint");
        assert_eq!(chunk.chunk.digest, digest(chunk.bytes.as_slice()));
        assembled.extend_from_slice(chunk.bytes.as_slice());
    }
    assert_eq!(assembled, bytes, "the bytes came back exactly");
}

/// KR-REQ-14.12, KR-REQ-24.09: a lost reply to `upload.finish` is answered from the retained
/// record, under the same identifier, without publishing a second file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_reply_to_finish_is_answered_from_the_retained_record() {
    let host = host().await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let bytes = pattern(4096);

    let begun: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &begin_params(&host, &bytes, "notes.bin"),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.begin succeeds"),
    );
    let (chunk, payload) = chunk_of(&bytes, 0);
    chunks
        .send_chunk(
            &ActionTarget::environment(host.environment_id),
            begun.transfer_id,
            chunk,
            payload,
        )
        .await
        .expect("upload.chunk succeeds");

    // The exact mutation is kept, so the repeat is the original payload and window rather than a
    // new action with the same identifier.
    let finish = control
        .compose(
            Method::UploadFinish,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &UploadFinishParams {
                transfer_id: begun.transfer_id,
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest(&bytes),
            },
        )
        .await
        .expect("composes the mutation");
    let first: UploadFinishResult = typed(
        &control
            .repeat(&finish)
            .await
            .expect("the call reaches the daemon")
            .expect("upload.finish succeeds"),
    );
    assert!(!first.already_published);

    // The reply is lost and the caller sends the same action again, on a new connection.
    drop(control);
    let mut resumed = client(&host).await;
    let again: UploadFinishResult = typed(
        &resumed
            .repeat(&finish)
            .await
            .expect("the call reaches the daemon")
            .expect("the repeat is answered"),
    );
    assert_eq!(
        again.handle.transfer_id, first.handle.transfer_id,
        "the same identifier, the same file"
    );
    assert_eq!(again.handle.content_digest, first.handle.content_digest);
    let status: UploadStatusResult = typed(
        &resumed
            .request(
                Method::UploadStatus,
                &UploadStatusParams {
                    transfer_id: begun.transfer_id,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.status succeeds"),
    );
    assert_eq!(status.state, UploadState::Published);
    assert_eq!(
        status
            .handle
            .as_ref()
            .expect("a published handle")
            .transfer_id,
        first.handle.transfer_id
    );
}

/// Begins an upload of `bytes`, sends its one chunk and composes the finish that would publish it.
#[cfg(unix)]
async fn upload_ready_to_finish(
    host: &Host,
    control: &mut LocalClient,
    chunks: &mut ChunkChannel,
    bytes: &[u8],
    name: &str,
) -> (TransferId, MutationRequest) {
    let begun: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &begin_params(host, bytes, name),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.begin succeeds"),
    );
    let (chunk, payload) = chunk_of(bytes, 0);
    chunks
        .send_chunk(
            &ActionTarget::environment(host.environment_id),
            begun.transfer_id,
            chunk,
            payload,
        )
        .await
        .expect("upload.chunk succeeds");
    let finish = control
        .compose(
            Method::UploadFinish,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &UploadFinishParams {
                transfer_id: begun.transfer_id,
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest(bytes),
            },
        )
        .await
        .expect("composes the mutation");
    (begun.transfer_id, finish)
}

/// Commits the claim a finish makes with its publication intent and nothing after it, as an
/// interrupted finish leaves it: the journal says the publication began, and no handle is recorded.
#[cfg(unix)]
fn leave_a_publication_unrecorded(
    host: &Host,
    transfer_id: TransferId,
    bytes: &[u8],
    name: &str,
    finish: &MutationRequest,
) -> kr_protocol::ids::ActorId {
    use std::os::unix::fs::MetadataExt as _;

    let mut store = kr_transfer::Store::open(
        kr_transfer::StagingArea::store_path(&host.temp.environment()),
        host.environment_id,
    )
    .expect("opens the transfer journal");
    let actor_id = store
        .upload(transfer_id)
        .expect("reads the upload")
        .expect("the upload is there")
        .actor_id;
    let staged = host
        .controller
        .transfer()
        .service()
        .staging()
        .incomplete()
        .display_path()
        .join(
            kr_transfer::StorageName::derive(transfer_id, name)
                .incomplete()
                .expect("the payload's staged name")
                .as_str(),
        );
    let metadata = std::fs::metadata(&staged).expect("the staged payload is there");
    let recorded_at_ms = kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get());
    let claim = kr_transfer::store::RetainedAction {
        payload_digest: kr_protocol::digest::mutation_digest(finish, &actor_id)
            .expect("digests the mutation"),
        actor_id,
        action_id: finish.action_id.get(),
        method: Method::UploadFinish.as_str().to_owned(),
        subject: Some(transfer_id),
        result: None,
        failure: None,
        recorded_at_ms,
    };
    let owner = claim.actor_id.clone();
    store
        .begin_publish(
            transfer_id,
            &kr_transfer::store::Publication {
                content_digest: digest(bytes),
                payload_identity: kr_transfer::ObjectIdentity {
                    device: metadata.dev(),
                    file_id: metadata.ino(),
                },
                preview: None,
                preview_unavailable: None,
            },
            recorded_at_ms,
            Some(&claim),
        )
        .expect("records the publication and its claim");
    owner
}

/// KR-REQ-14.12, KR-REQ-24.09: an exact repeat of a finish whose publication was begun and never
/// recorded is settled, on whichever connection carries it.
///
/// The first finish committed its claim and no handle was recorded for it. The repeat is the
/// original request, window included, so on a new connection its window is one that connection
/// never issued; the effect it asks for is already claimed, and the caller is owed the handle and
/// not a refusal about a window. An action that claimed nothing gets no such allowance: the same
/// repeat of a finish this daemon never admitted is refused.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_exact_repeat_of_an_unfinished_finish_is_settled_on_a_new_connection() {
    let host = host().await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let bytes = pattern(4096);
    let (transfer_id, finish) =
        upload_ready_to_finish(&host, &mut control, &mut chunks, &bytes, "claimed.bin").await;
    leave_a_publication_unrecorded(&host, transfer_id, &bytes, "claimed.bin", &finish);
    // A finish this daemon never admitted, composed on the same connection, for a second upload.
    let other = pattern(2048);
    let (_, never_admitted) =
        upload_ready_to_finish(&host, &mut control, &mut chunks, &other, "other.bin").await;

    drop(control);
    let mut resumed = client(&host).await;
    let again: UploadFinishResult = typed(
        &resumed
            .repeat(&finish)
            .await
            .expect("the call reaches the daemon")
            .expect("the repeat settles the publication"),
    );
    assert_eq!(again.handle.transfer_id, transfer_id);
    assert_eq!(again.handle.content_digest, digest(&bytes));
    let status: UploadStatusResult = typed(
        &resumed
            .request(Method::UploadStatus, &UploadStatusParams { transfer_id })
            .await
            .expect("the call reaches the daemon")
            .expect("upload.status succeeds"),
    );
    assert_eq!(status.state, UploadState::Published);
    // Settled once: a further repeat is answered from the record, with the same handle.
    let settled: UploadFinishResult = typed(
        &resumed
            .repeat(&finish)
            .await
            .expect("the call reaches the daemon")
            .expect("a further repeat is answered"),
    );
    assert_eq!(settled, again);

    let refusal = failure(
        resumed
            .repeat(&never_admitted)
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
}

/// KR-REQ-14.12, KR-REQ-24.09: an exact repeat that found its action's claim open and had it settled
/// by another copy before it began is answered with what that copy recorded, not refused for its
/// window.
///
/// A claim moves from open to settled and never back. The repeat on a new connection looks for a
/// retained answer, finds the claim open, and stops there; another copy then settles it; the repeat
/// goes on and is refused for a window it never had to have.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_whose_claim_was_settled_while_it_waited_is_answered_with_the_record() {
    let host = host().await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let bytes = pattern(4096);
    let (transfer_id, finish) =
        upload_ready_to_finish(&host, &mut control, &mut chunks, &bytes, "settled.bin").await;
    let owner = leave_a_publication_unrecorded(&host, transfer_id, &bytes, "settled.bin", &finish);

    drop(control);
    let mut resumed = client(&host).await;
    let (arrived, go) = host.controller.pause_retained_lookup();
    let repeated = finish.clone();
    let repeating = tokio::spawn(async move { resumed.repeat(&repeated).await });
    arrived.await.expect("the repeat has looked for an answer");

    // Another copy of the action settles the claim before the repeat goes on.
    let service = Arc::clone(host.controller.transfer().service());
    let digest = kr_protocol::digest::mutation_digest(&finish, &owner).expect("digests it");
    let action_id = finish.action_id.get();
    let settled = tokio::task::spawn_blocking(move || {
        service.upload_finish(
            &owner,
            &UploadFinishParams {
                transfer_id,
                declared_byte_len: U64::new(4096),
                declared_digest: Digest256::from_bytes(kr_cbor::sha256(&pattern(4096))),
            },
            Some(&kr_transfer::service::Action {
                actor_id: owner.clone(),
                action_id,
                method: Method::UploadFinish.as_str().to_owned(),
                payload_digest: digest,
                admission: kr_transfer::service::Admission::none(),
            }),
        )
    })
    .await
    .expect("the task ran")
    .expect("the other copy settles the claim");
    let _ = go.send(());

    let answered: UploadFinishResult = typed(
        &repeating
            .await
            .expect("the repeat ran")
            .expect("the call reaches the daemon")
            .expect("the repeat is answered with what was recorded"),
    );
    assert_eq!(answered, settled);
}

/// KR-REQ-14.07: one action identifier used for two different payloads is a reused identifier,
/// not a retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_action_identifier_with_two_payloads_is_refused() {
    let host = host().await;
    let mut control = client(&host).await;
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let first: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                action_id,
                ActionTarget::environment(host.environment_id),
                &begin_params(&host, &pattern(64), "first.bin"),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.begin succeeds"),
    );
    let refusal = failure(
        control
            .mutate(
                Method::UploadBegin,
                action_id,
                ActionTarget::environment(host.environment_id),
                &begin_params(&host, &pattern(128), "second.bin"),
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refusal.code, ErrorCode::IdConflict);
    // The first reservation is untouched by the refusal.
    let status: UploadStatusResult = typed(
        &control
            .request(
                Method::UploadStatus,
                &UploadStatusParams {
                    transfer_id: first.transfer_id,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.status succeeds"),
    );
    assert_eq!(status.state, UploadState::Receiving);
}

/// KR-REQ-14.07: a full chunk needs the attachment endpoint, because it does not fit a control
/// frame at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_chunk_does_not_fit_a_control_frame() {
    let host = host().await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let bytes = pattern(UPLOAD_CHUNK_LEN);
    let begun: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &begin_params(&host, &bytes, "notes.bin"),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.begin succeeds"),
    );
    let (chunk, payload) = chunk_of(&bytes, 0);

    // The same mutation, framed for a control stream, is refused as too large before it is sent.
    let params = kr_protocol::transfer::UploadChunkParams {
        transfer_id: begun.transfer_id,
        chunk,
        bytes: payload.clone(),
    };
    let mutation = control
        .compose(
            Method::UploadChunk,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("composes the mutation");
    let frame = kr_protocol::envelope::ControlFrame::Mutation(Box::new(mutation));
    assert!(
        kr_protocol::frame::FrameCodec::new(StreamKind::Control)
            .encode_message(&frame)
            .is_err(),
        "a full chunk cannot travel on a control stream"
    );
    kr_protocol::frame::FrameCodec::new(StreamKind::AttachmentChunks)
        .encode_message(&frame)
        .expect("it fits an attachment frame");

    // And on the endpoint framed for it, the host accepts it.
    let accepted = chunks
        .send_chunk(
            &ActionTarget::environment(host.environment_id),
            begun.transfer_id,
            params.chunk,
            payload,
        )
        .await
        .expect("upload.chunk succeeds on the attachment endpoint");
    assert_eq!(
        accepted.received_byte_len,
        U64::new(UPLOAD_CHUNK_LEN as u64)
    );
}

/// KR-REQ-14.07: a transfer refusal reaches the caller under the code the service decided.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transfer_refusal_keeps_the_code_the_service_decided() {
    let host = host().await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let bytes = pattern(4096);
    let begun: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &begin_params(&host, &bytes, "notes.bin"),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.begin succeeds"),
    );

    // A chunk whose bytes do not match its own digest is an integrity failure, not a bad argument.
    let (chunk, _) = chunk_of(&bytes, 0);
    let refusal = chunks
        .send_chunk(
            &ActionTarget::environment(host.environment_id),
            begun.transfer_id,
            chunk,
            Bytes::new(vec![0; bytes.len()]),
        )
        .await
        .expect_err("the host refuses the chunk");
    assert_eq!(refusal.code(), ErrorCode::AttachmentIntegrity);

    // A file above the environment's per-file limit is a quota failure.
    host.controller
        .transfer()
        .service()
        .set_limits(kr_transfer::Limits {
            max_file_len: 8,
            ..kr_transfer::Limits::default()
        })
        .expect("writes the limits");
    let over = failure(
        control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &begin_params(&host, &pattern(64), "big.bin"),
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(over.code, ErrorCode::QuotaExceeded);

    // A transfer identifier that names nothing is an invalid argument, and never says whether
    // something with that identifier exists elsewhere.
    let unknown = failure(
        control
            .request(
                Method::UploadStatus,
                &UploadStatusParams {
                    transfer_id: TransferId::new(kr_ipc::new_uuid()),
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(unknown.code, ErrorCode::InvalidArgument);

    // A source that no snapshot exists for is refused rather than silently replaced.
    let gone = failure(
        control
            .request(
                Method::DownloadBegin,
                &DownloadBeginParams {
                    environment_id: host.environment_id,
                    resume_transfer_id: Nullable::some(TransferId::new(kr_ipc::new_uuid())),
                    source: Nullable::null(),
                    device_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(gone.code, ErrorCode::InvalidArgument);
}

/// KR-REQ-14.01, KR-REQ-23.41: the envelope and the parameters have to name the same subject, and
/// the daemon refuses another environment before the service is reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_envelope_that_disagrees_with_its_parameters_is_refused() {
    let host = host().await;
    let mut control = client(&host).await;
    let bytes = pattern(64);

    // A target naming a session the parameters do not.
    let mismatch = failure(
        control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget {
                    environment_id: host.environment_id,
                    session_id: Nullable::some(SessionId::new(kr_ipc::new_uuid())),
                    session_epoch: Nullable::some(SessionEpoch::V1),
                    application_instance_id: Nullable::null(),
                    agent_binding_revision: Nullable::null(),
                },
                &begin_params(&host, &bytes, "notes.bin"),
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(mismatch.code, ErrorCode::InvalidArgument);

    // A target naming another environment is refused by the daemon's own envelope check.
    let elsewhere = failure(
        control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(EnvironmentId::new(kr_ipc::new_uuid())),
                &begin_params(&host, &bytes, "notes.bin"),
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(elsewhere.code, ErrorCode::InvalidArgument);
}

/// KR-REQ-23.41: a draft is created under the caller's own authority, at its own revision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_is_created_through_the_daemon_and_carries_its_revision() {
    let host = host().await;
    let mut control = client(&host).await;
    let created: DraftCreateResult = typed(
        &control
            .mutate(
                Method::DraftCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &DraftCreateParams {
                    environment_id: host.environment_id,
                    device_id: Nullable::null(),
                    session_id: Nullable::null(),
                    application_instance_id: Nullable::null(),
                    text: "have a look".to_owned(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("draft.create succeeds"),
    );
    assert_eq!(created.draft.environment_id, host.environment_id);
    assert_eq!(created.draft.revision.get(), 1);
    assert!(created.draft.attachments.is_empty());
}

/// A target that names `session` and, inside it, `application`.
fn target_in(
    host: &Host,
    session: SessionId,
    application: Option<ApplicationInstanceId>,
) -> ActionTarget {
    ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(session),
        session_epoch: Nullable::some(SessionEpoch::V1),
        application_instance_id: Nullable(application),
        agent_binding_revision: Nullable(application.map(|_| AgentBindingRevision::new(1))),
    }
}

/// Asks the daemon for a draft in `session` whose parameters name `carried` and whose target names
/// `named`.
async fn a_draft_made_naming(
    host: &Host,
    control: &mut LocalClient,
    session: SessionId,
    carried: Option<ApplicationInstanceId>,
    named: Option<ApplicationInstanceId>,
) -> std::result::Result<ParamsValue, ProtocolError> {
    control
        .mutate(
            Method::DraftCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target_in(host, session, named),
            &DraftCreateParams {
                environment_id: host.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable(carried),
                text: "have a look".to_owned(),
            },
        )
        .await
        .expect("the call reaches the daemon")
}

/// Asks the daemon to replace `draft`'s text under `action`, with a target that names `named`.
async fn a_draft_updated_naming(
    host: &Host,
    control: &mut LocalClient,
    action: ActionId,
    draft: &kr_protocol::transfer::DraftRecord,
    named: Option<ApplicationInstanceId>,
) -> std::result::Result<ParamsValue, ProtocolError> {
    let session = draft.session_id.0.expect("a draft of a session");
    control
        .mutate(
            Method::DraftUpdate,
            action,
            target_in(host, session, named),
            &DraftUpdateParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                text: "changed".to_owned(),
            },
        )
        .await
        .expect("the call reaches the daemon")
}

/// KR-REQ-23.41: a `draft.create` names in its target the application its parameters name, as it
/// names the session: both absent, or the same. A create whose target and parameters differ in the
/// application is refused; one that agrees is served, and the draft keeps the application.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_through_the_daemon_names_in_its_target_the_application_its_parameters_name() {
    let host = host().await;
    let mut control = client(&host).await;
    let session = SessionId::new(kr_ipc::new_uuid());
    let first = ApplicationInstanceId::new(kr_ipc::new_uuid());
    let second = ApplicationInstanceId::new(kr_ipc::new_uuid());

    for (carried, named) in [
        (Some(first), None),
        (None, Some(first)),
        (Some(first), Some(second)),
    ] {
        let refused =
            failure(a_draft_made_naming(&host, &mut control, session, carried, named).await);
        assert_eq!(
            refused.code,
            ErrorCode::InvalidArgument,
            "a create whose parameters name {carried:?} and whose target names {named:?}"
        );
    }

    let made: DraftCreateResult = typed(
        &a_draft_made_naming(&host, &mut control, session, Some(first), Some(first))
            .await
            .expect("a create whose target names the application its parameters name succeeds"),
    );
    assert_eq!(made.draft.application_instance_id.0, Some(first));
    assert_eq!(made.draft.session_id.0, Some(session));
    let plain: DraftCreateResult = typed(
        &a_draft_made_naming(&host, &mut control, session, None, None)
            .await
            .expect("a create that names no application succeeds"),
    );
    assert_eq!(plain.draft.application_instance_id.0, None);
}

/// KR-REQ-23.41: a draft made for an application is updated through the daemon by a request whose
/// target names that application, and by no other. An update that names another application, or
/// none, is refused, and so is one that names an application for a draft that has none; each
/// leaves the draft at its revision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_for_an_application_is_updated_through_the_daemon_only_by_a_request_that_names_it()
{
    let host = host().await;
    let mut control = client(&host).await;
    let session = SessionId::new(kr_ipc::new_uuid());
    let application = ApplicationInstanceId::new(kr_ipc::new_uuid());
    let other = ApplicationInstanceId::new(kr_ipc::new_uuid());
    let with: DraftCreateResult = typed(
        &a_draft_made_naming(
            &host,
            &mut control,
            session,
            Some(application),
            Some(application),
        )
        .await
        .expect("a draft for an application"),
    );
    let without: DraftCreateResult = typed(
        &a_draft_made_naming(&host, &mut control, session, None, None)
            .await
            .expect("a draft for no application"),
    );

    for (draft, named) in [
        (&with.draft, None),
        (&with.draft, Some(other)),
        (&without.draft, Some(application)),
    ] {
        let refused = failure(
            a_draft_updated_naming(
                &host,
                &mut control,
                ActionId::new(kr_ipc::new_uuid()),
                draft,
                named,
            )
            .await,
        );
        assert_eq!(
            refused.code,
            ErrorCode::InvalidArgument,
            "an update of a draft for {:?} whose target names {named:?}",
            draft.application_instance_id.0
        );
    }

    // The refusals moved nothing: the first update that is served is at the first revision.
    let served: DraftUpdateResult = typed(
        &a_draft_updated_naming(
            &host,
            &mut control,
            ActionId::new(kr_ipc::new_uuid()),
            &with.draft,
            Some(application),
        )
        .await
        .expect("an update that names the draft's application is served"),
    );
    assert_eq!(served.draft.revision.get(), 2);
    assert_eq!(served.draft.application_instance_id.0, Some(application));
    let served: DraftUpdateResult = typed(
        &a_draft_updated_naming(
            &host,
            &mut control,
            ActionId::new(kr_ipc::new_uuid()),
            &without.draft,
            None,
        )
        .await
        .expect("an update of a draft for no application that names none is served"),
    );
    assert_eq!(served.draft.revision.get(), 2);
}

/// KR-REQ-23.41 and KR-REQ-09.09: an exact repeat of an update of a draft for an application is
/// answered from the service's record: it is given the first answer, and the draft stays at the
/// revision the first update made, so the next update at that revision is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_update_of_a_draft_for_an_application_is_answered_from_its_record() {
    let host = host().await;
    let mut control = client(&host).await;
    let session = SessionId::new(kr_ipc::new_uuid());
    let application = ApplicationInstanceId::new(kr_ipc::new_uuid());
    let made: DraftCreateResult = typed(
        &a_draft_made_naming(
            &host,
            &mut control,
            session,
            Some(application),
            Some(application),
        )
        .await
        .expect("a draft for an application"),
    );
    let action = ActionId::new(kr_ipc::new_uuid());

    let first: DraftUpdateResult = typed(
        &a_draft_updated_naming(&host, &mut control, action, &made.draft, Some(application))
            .await
            .expect("the update is served"),
    );
    let repeat: DraftUpdateResult = typed(
        &a_draft_updated_naming(&host, &mut control, action, &made.draft, Some(application))
            .await
            .expect("the repeat is answered from the record"),
    );
    assert_eq!(first.draft.revision.get(), 2);
    assert_eq!(repeat, first, "the repeat is given the first answer");

    let next: DraftUpdateResult = typed(
        &a_draft_updated_naming(
            &host,
            &mut control,
            ActionId::new(kr_ipc::new_uuid()),
            &first.draft,
            Some(application),
        )
        .await
        .expect("the next update at the revision the first made is served"),
    );
    assert_eq!(next.draft.revision.get(), 3, "the repeat moved nothing");
}

/// Publishes `bytes` the way a client does, over the daemon's two endpoints, and returns the
/// completed attachment.
async fn published_through_the_daemon(
    host: &Host,
    control: &mut LocalClient,
    chunks: &mut ChunkChannel,
    bytes: &[u8],
) -> kr_protocol::transfer::AttachmentHandle {
    let begun: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &begin_params(host, bytes, "notes.bin"),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.begin succeeds"),
    );
    for index in 0..begun.layout.chunk_count.get() {
        let (chunk, payload) = chunk_of(bytes, index);
        chunks
            .send_chunk(
                &ActionTarget::environment(host.environment_id),
                begun.transfer_id,
                chunk,
                payload,
            )
            .await
            .expect("upload.chunk succeeds on the attachment endpoint");
    }
    let finished: UploadFinishResult = typed(
        &control
            .mutate(
                Method::UploadFinish,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &UploadFinishParams {
                    transfer_id: begun.transfer_id,
                    declared_byte_len: U64::new(bytes.len() as u64),
                    declared_digest: digest(bytes),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.finish succeeds"),
    );
    finished.handle
}

/// A draft the caller made through the daemon, naming no session.
async fn a_draft_through_the_daemon(
    host: &Host,
    control: &mut LocalClient,
) -> kr_protocol::transfer::DraftRecord {
    let created: DraftCreateResult = typed(
        &control
            .mutate(
                Method::DraftCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &DraftCreateParams {
                    environment_id: host.environment_id,
                    device_id: Nullable::null(),
                    session_id: Nullable::null(),
                    application_instance_id: Nullable::null(),
                    text: "have a look".to_owned(),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("draft.create succeeds"),
    );
    created.draft
}

/// Asks the daemon to bind `handle` to `draft` by `method`, as a client does, under `action`.
async fn bound_as(
    host: &Host,
    control: &mut LocalClient,
    action: ActionId,
    draft: &kr_protocol::transfer::DraftRecord,
    handle: &kr_protocol::transfer::AttachmentHandle,
    method: kr_protocol::transfer::InsertionMethod,
) -> std::result::Result<kr_protocol::transfer::AgentDraftAddAttachmentResult, ProtocolError> {
    control
        .mutate(
            Method::AgentDraftAddAttachment,
            action,
            ActionTarget::environment(host.environment_id),
            &kr_protocol::transfer::AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                transfer_id: handle.transfer_id,
                contribution: kr_protocol::transfer::AttachmentContribution {
                    operation_id: "attach".to_owned(),
                    accepted_media_types: vec![handle.declared_media_type.clone()],
                    max_byte_len: U64::new(1024),
                    max_count: U64::new(2),
                    insertion_method: method,
                    external_destination: Nullable::null(),
                    model_media_capability: false,
                },
            },
        )
        .await
        .expect("the call reaches the daemon")
        .map(|value| typed(&value))
}

/// Asks the daemon to bind `handle` to `draft` by `method`, under an action of its own.
async fn bound_through_the_daemon(
    host: &Host,
    control: &mut LocalClient,
    draft: &kr_protocol::transfer::DraftRecord,
    handle: &kr_protocol::transfer::AttachmentHandle,
    method: kr_protocol::transfer::InsertionMethod,
) -> std::result::Result<kr_protocol::transfer::AgentDraftAddAttachmentResult, ProtocolError> {
    bound_as(
        host,
        control,
        ActionId::new(kr_ipc::new_uuid()),
        draft,
        handle,
        method,
    )
    .await
}

/// KR-REQ-13.14, KR-REQ-23.41: a caller with the rights binds a completed environment-local
/// transfer to a draft for a manual terminal workflow with no declaration from an integration, and
/// the reply carries the read grant whose path the person is shown: the file at that path is the
/// file that was sent, and the grant still has time to run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_manual_terminal_workflow_is_bound_after_a_completed_transfer_with_no_declaration() {
    let host = host().await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let bytes = pattern(64);
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &bytes).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;

    let bound = bound_through_the_daemon(
        &host,
        &mut control,
        &draft,
        &handle,
        kr_protocol::transfer::InsertionMethod::ManualTerminalWorkflow,
    )
    .await
    .expect("a manual terminal workflow binds");

    assert_eq!(
        bound.attachment.insertion_method,
        kr_protocol::transfer::InsertionMethod::ManualTerminalWorkflow
    );
    assert_eq!(
        bound.attachment.state,
        kr_protocol::transfer::InsertionState::Recorded
    );
    let grant = bound
        .attachment
        .read_grant
        .0
        .expect("the person is given the path the file can be read at");
    assert_eq!(grant.transfer_id, handle.transfer_id);
    assert_eq!(
        grant.insertion_method,
        kr_protocol::transfer::InsertionMethod::ManualTerminalWorkflow
    );
    assert!(grant.expires_at_ms.get() > kr_ipc::now_ms().get());
    assert_eq!(
        std::fs::read(&grant.host_path).expect("the file is at the path the person is shown"),
        bytes
    );
}

/// KR-REQ-13.14, KR-REQ-23.41: the manual path binds only a transfer that has completed: an upload
/// that was begun and not finished is refused by the transfer service, as a transfer in a state
/// that admits no binding.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_manual_terminal_workflow_is_not_bound_before_the_transfer_has_completed() {
    let host = host().await;
    let mut control = client(&host).await;
    let bytes = pattern(64);
    let begun: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &begin_params(&host, &bytes, "notes.bin"),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.begin succeeds"),
    );
    let draft = a_draft_through_the_daemon(&host, &mut control).await;
    let mut unfinished = published_handle_stub(&host, &bytes);
    unfinished.transfer_id = begun.transfer_id;

    let refusal = bound_through_the_daemon(
        &host,
        &mut control,
        &draft,
        &unfinished,
        kr_protocol::transfer::InsertionMethod::ManualTerminalWorkflow,
    )
    .await
    .expect_err("an unfinished upload is not bound");

    assert_eq!(refusal.code, ErrorCode::ResourceUnavailable, "{refusal:?}");
    assert!(
        refusal.message.contains("published"),
        "the refusal says the attachment is not published yet: {refusal:?}"
    );
}

/// The handle of a file as `upload.finish` would publish it, for naming an upload that has not
/// been finished.
fn published_handle_stub(host: &Host, bytes: &[u8]) -> kr_protocol::transfer::AttachmentHandle {
    kr_protocol::transfer::AttachmentHandle {
        environment_id: host.environment_id,
        transfer_id: TransferId::new(kr_ipc::new_uuid()),
        session_id: Nullable::null(),
        byte_len: U64::new(bytes.len() as u64),
        content_digest: digest(bytes),
        declared_media_type: "application/octet-stream".to_owned(),
        original_file_name: "notes.bin".to_owned(),
        preview: Nullable::null(),
        presented_as_image: false,
        published_at_ms: kr_protocol::scalars::TimestampMs::new(0),
        expires_at_ms: kr_protocol::scalars::TimestampMs::new(0),
        submitted: false,
    }
}

/// KR-REQ-13.14, KR-REQ-23.41: an insertion path the session's integration did not declare is
/// refused with a stated error, and nothing is bound: the draft is at the revision it was.
///
/// This environment has no installed integration, so none declares one of these two paths and
/// every request for one is refused. The daemon keeps the refusal: the same action asked again is
/// answered the same way, and the same action identifier with another payload is a conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_insertion_path_no_integration_declared_is_refused_and_binds_nothing() {
    use kr_protocol::transfer::InsertionMethod;

    let host = host().await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;

    // Both are asked before either is judged, and their codes are compared as one list, so a wrong
    // answer for the first path does not hide the second's.
    let mut answers = Vec::new();
    for method in [
        InsertionMethod::TypedSubmission,
        InsertionMethod::VerifiedComposerInsertion,
    ] {
        let action = ActionId::new(kr_ipc::new_uuid());
        let first = bound_as(&host, &mut control, action, &draft, &handle, method).await;
        let again = bound_as(&host, &mut control, action, &draft, &handle, method).await;
        answers.push((method, action, first, again));
    }
    let codes: Vec<_> = answers
        .iter()
        .map(|(method, _, first, _)| (*method, first.as_ref().err().map(|error| error.code)))
        .collect();
    assert_eq!(
        codes,
        vec![
            (
                InsertionMethod::TypedSubmission,
                Some(ErrorCode::UnsupportedCapability)
            ),
            (
                InsertionMethod::VerifiedComposerInsertion,
                Some(ErrorCode::UnsupportedCapability)
            ),
        ]
    );
    for (method, action, first, again) in answers {
        let refusal = first.expect_err("the path was not declared");
        assert!(
            refusal.message.contains(method.as_str()),
            "the refusal names the path: {}",
            refusal.message
        );
        let repeated = again.expect_err("the same action is refused the same way");
        assert_eq!(repeated.code, refusal.code, "{method:?}");
        assert_eq!(repeated.message, refusal.message, "{method:?}");
        // The action identifier belongs to the payload that was refused.
        let conflict = bound_as(
            &host,
            &mut control,
            action,
            &draft,
            &handle,
            InsertionMethod::ManualTerminalWorkflow,
        )
        .await
        .expect_err("the identifier carried another payload");
        assert_eq!(conflict.code, ErrorCode::IdConflict, "{method:?}");
    }

    // Nothing was bound: the draft is still at the revision the refusals were asked at.
    bound_through_the_daemon(
        &host,
        &mut control,
        &draft,
        &handle,
        InsertionMethod::ManualTerminalWorkflow,
    )
    .await
    .expect("the draft is as it was, so the manual path binds at its first revision");
}

#[cfg(unix)]
mod declared_package;

/// Starts a daemon whose environment has the package of `shape` installed and enabled.
#[cfg(unix)]
async fn host_declaring(
    shape: &kr_worker::broker::connectors::fixture::Shape,
) -> (Host, declared_package::Installed) {
    let temp = kr_ipc::testing::TempHost::create();
    let installed = declared_package::install(&temp, shape).await;
    (host_on(temp).await, installed)
}

/// What the installed package declares for the files of a prompt, offered for `handle` by
/// `method`: the contribution a client sends, which a case changes one member of at a time.
#[cfg(unix)]
fn declared_contribution(
    handle: &kr_protocol::transfer::AttachmentHandle,
    method: kr_protocol::transfer::InsertionMethod,
) -> kr_protocol::transfer::AttachmentContribution {
    kr_protocol::transfer::AttachmentContribution {
        operation_id: "prompt_submit".to_owned(),
        accepted_media_types: vec![handle.declared_media_type.clone()],
        max_byte_len: U64::new(1024),
        max_count: U64::new(2),
        insertion_method: method,
        external_destination: Nullable::null(),
        model_media_capability: false,
    }
}

/// Asks the daemon to bind `handle` to `draft` under `action` with `contribution`, as a client does.
#[cfg(unix)]
async fn bound_with(
    control: &mut LocalClient,
    host: &Host,
    action: ActionId,
    draft: &kr_protocol::transfer::DraftRecord,
    handle: &kr_protocol::transfer::AttachmentHandle,
    contribution: kr_protocol::transfer::AttachmentContribution,
) -> std::result::Result<kr_protocol::transfer::AgentDraftAddAttachmentResult, ProtocolError> {
    control
        .mutate(
            Method::AgentDraftAddAttachment,
            action,
            ActionTarget::environment(host.environment_id),
            &kr_protocol::transfer::AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                transfer_id: handle.transfer_id,
                contribution,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .map(|value| typed(&value))
}

/// KR-REQ-12.29, KR-REQ-23.41: a contribution that an installed integration declares for the files
/// of a prompt binds as a typed submission. The reply carries no grant: the grant over the file is
/// issued when a worker claims the binding.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_contribution_an_installed_integration_declared_binds_as_a_typed_submission() {
    use kr_protocol::transfer::{InsertionMethod, InsertionState};

    let (host, _installed) =
        host_declaring(&kr_worker::broker::connectors::fixture::Shape::codex_backend_attaching())
            .await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;

    let answer = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &draft,
        &handle,
        declared_contribution(&handle, InsertionMethod::TypedSubmission),
    )
    .await;

    assert_eq!(
        answer.as_ref().err().map(|error| error.code),
        None,
        "the declared contribution binds: {answer:?}"
    );
    let bound = answer.expect("bound");
    assert_eq!(
        bound.attachment.insertion_method,
        InsertionMethod::TypedSubmission
    );
    assert_eq!(bound.attachment.state, InsertionState::Recorded);
    assert!(
        bound.attachment.read_grant.0.is_none(),
        "the grant is issued when a worker claims the binding, not when it is made"
    );
}

/// KR-REQ-12.29, KR-REQ-23.41: a contribution that differs from what the installed integration
/// declared in one member is refused as an undeclared path and binds nothing: the media types, the
/// largest file, the count, the destination and the operation each decide. The control is the
/// declared contribution itself, which binds at the revision the refusals were asked at.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_contribution_that_differs_from_the_declaration_is_refused_and_binds_nothing() {
    use kr_protocol::transfer::InsertionMethod;

    let (host, _installed) =
        host_declaring(&kr_worker::broker::connectors::fixture::Shape::codex_backend_attaching())
            .await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;
    let declared = declared_contribution(&handle, InsertionMethod::TypedSubmission);
    let mut more_types = declared.clone();
    more_types
        .accepted_media_types
        .push("text/plain".to_owned());
    let mut other_type = declared.clone();
    other_type.accepted_media_types = vec!["text/plain".to_owned()];
    let mut larger = declared.clone();
    larger.max_byte_len = U64::new(2048);
    let mut smaller = declared.clone();
    smaller.max_byte_len = U64::new(512);
    let mut more = declared.clone();
    more.max_count = U64::new(3);
    let mut fewer = declared.clone();
    fewer.max_count = U64::new(1);
    let mut elsewhere = declared.clone();
    elsewhere.external_destination =
        Nullable::some("a service outside this environment".to_owned());
    let mut another_operation = declared.clone();
    another_operation.operation_id = "attach".to_owned();

    let mut answers = Vec::new();
    for (label, contribution) in [
        ("more types", more_types),
        ("another type", other_type),
        ("a larger file", larger),
        ("a smaller file", smaller),
        ("more files", more),
        ("fewer files", fewer),
        ("a destination", elsewhere),
        ("another operation", another_operation),
        ("the declaration", declared),
    ] {
        let answer = bound_with(
            &mut control,
            &host,
            ActionId::new(kr_ipc::new_uuid()),
            &draft,
            &handle,
            contribution,
        )
        .await;
        answers.push((label, answer.err().map(|error| error.code)));
    }

    assert_eq!(
        answers,
        vec![
            ("more types", Some(ErrorCode::UnsupportedCapability)),
            ("another type", Some(ErrorCode::UnsupportedCapability)),
            ("a larger file", Some(ErrorCode::UnsupportedCapability)),
            ("a smaller file", Some(ErrorCode::UnsupportedCapability)),
            ("more files", Some(ErrorCode::UnsupportedCapability)),
            ("fewer files", Some(ErrorCode::UnsupportedCapability)),
            ("a destination", Some(ErrorCode::UnsupportedCapability)),
            ("another operation", Some(ErrorCode::UnsupportedCapability)),
            ("the declaration", None),
        ]
    );
}

/// KR-REQ-12.29: the media types of a contribution are compared with the declaration as sets of
/// lower-case names, so the case a client writes them in and a type it names twice change nothing.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_media_types_of_a_contribution_are_matched_as_lower_case_sets() {
    use kr_protocol::transfer::InsertionMethod;

    let (host, _installed) =
        host_declaring(&kr_worker::broker::connectors::fixture::Shape::codex_backend_attaching())
            .await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let upper = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let twice = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(65)).await;
    let first = a_draft_through_the_daemon(&host, &mut control).await;
    let second = a_draft_through_the_daemon(&host, &mut control).await;
    let mut in_upper_case = declared_contribution(&upper, InsertionMethod::TypedSubmission);
    in_upper_case.accepted_media_types = vec![upper.declared_media_type.to_ascii_uppercase()];
    let mut named_twice = declared_contribution(&twice, InsertionMethod::TypedSubmission);
    named_twice.accepted_media_types = vec![
        twice.declared_media_type.clone(),
        twice.declared_media_type.to_ascii_uppercase(),
    ];

    let upper_case = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &first,
        &upper,
        in_upper_case,
    )
    .await;
    let duplicated = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &second,
        &twice,
        named_twice,
    )
    .await;

    assert_eq!(
        (
            upper_case.as_ref().err().map(|error| error.code),
            duplicated.as_ref().err().map(|error| error.code),
        ),
        (None, None),
        "{upper_case:?} {duplicated:?}"
    );
}

/// KR-REQ-12.29, KR-REQ-23.41: a package that declares the files of a prompt does not make a
/// verified composer insertion declared, which stays refused with the path named, and a manual
/// terminal workflow binds beside it as it does with no package. The control is the typed
/// submission the package declares.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_declaring_package_leaves_the_composer_refused_and_the_manual_path_bound() {
    use kr_protocol::transfer::InsertionMethod;

    let (host, _installed) =
        host_declaring(&kr_worker::broker::connectors::fixture::Shape::codex_backend_attaching())
            .await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let another =
        published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(65)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;
    let second = a_draft_through_the_daemon(&host, &mut control).await;

    let composer = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &draft,
        &handle,
        declared_contribution(&handle, InsertionMethod::VerifiedComposerInsertion),
    )
    .await;
    let manual = bound_through_the_daemon(
        &host,
        &mut control,
        &draft,
        &handle,
        InsertionMethod::ManualTerminalWorkflow,
    )
    .await;
    let typed_submission = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &second,
        &another,
        declared_contribution(&another, InsertionMethod::TypedSubmission),
    )
    .await;

    assert_eq!(
        (
            composer.as_ref().err().map(|error| error.code),
            manual.as_ref().err().map(|error| error.code),
            typed_submission.as_ref().err().map(|error| error.code),
        ),
        (Some(ErrorCode::UnsupportedCapability), None, None),
        "{composer:?} {manual:?} {typed_submission:?}"
    );
    assert!(
        composer
            .expect_err("the composer is refused")
            .message
            .contains(InsertionMethod::VerifiedComposerInsertion.as_str()),
        "the refusal names the path"
    );
}

/// KR-REQ-12.29: an image type the package declares is bound only by a contribution that says the
/// selected model has a media capability for it, which the daemon reads as an implication: a
/// contribution that names an image type without the capability is refused as undeclared, and one
/// with it is not refused by the admission (the transfer service then decides the file itself).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_image_type_is_declared_only_with_a_model_media_capability() {
    use kr_protocol::transfer::InsertionMethod;

    let shape = kr_worker::broker::connectors::fixture::Shape {
        attachments: Some(serde_json::json!({
            "accepted_media_types": ["image/png"],
            "max_bytes": "1024",
            "max_count": 2,
            "insertion": "upstream_upload",
            "external_destination": null
        })),
        ..kr_worker::broker::connectors::fixture::Shape::codex_backend_attaching()
    };
    let (host, _installed) = host_declaring(&shape).await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;
    let mut without = declared_contribution(&handle, InsertionMethod::TypedSubmission);
    without.accepted_media_types = vec!["image/png".to_owned()];
    let mut with = without.clone();
    with.model_media_capability = true;

    let refused = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &draft,
        &handle,
        without,
    )
    .await;
    let admitted = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &draft,
        &handle,
        with,
    )
    .await;

    assert_eq!(
        (
            refused.err().map(|error| error.code),
            admitted.err().map(|error| error.code),
        ),
        (
            Some(ErrorCode::UnsupportedCapability),
            Some(ErrorCode::InvalidArgument)
        ),
        "the file is not an image, so the transfer service refuses it once the admission lets it by"
    );
}

/// KR-REQ-12.29, KR-REQ-23.41: a binding that was made is answered from its record after its
/// declaration no longer stands. The package that declared the path is disabled through the
/// catalogue's method; the same action asked again is answered as it was, and a new action for
/// another file is refused as an undeclared path.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_completed_typed_binding_is_answered_from_its_record_after_the_declaration_ends() {
    use kr_protocol::transfer::InsertionMethod;

    let (host, _installed) =
        host_declaring(&kr_worker::broker::connectors::fixture::Shape::codex_backend_attaching())
            .await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let another =
        published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(65)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;
    let action = ActionId::new(kr_ipc::new_uuid());

    let first = bound_with(
        &mut control,
        &host,
        action,
        &draft,
        &handle,
        declared_contribution(&handle, InsertionMethod::TypedSubmission),
    )
    .await;
    let disabled = control
        .mutate(
            Method::PluginDisable,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &kr_protocol::catalogue::PluginEnableParams {
                environment_id: host.environment_id,
                plugin_id: declared_package::plugin(),
            },
        )
        .await
        .expect("the call reaches the daemon");
    let repeat = bound_with(
        &mut control,
        &host,
        action,
        &draft,
        &handle,
        declared_contribution(&handle, InsertionMethod::TypedSubmission),
    )
    .await;
    let bound = first.as_ref().expect("the declared contribution binds");
    let next = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &bound.draft,
        &another,
        declared_contribution(&another, InsertionMethod::TypedSubmission),
    )
    .await;

    assert_eq!(
        (
            disabled.as_ref().err().map(|error| error.code),
            repeat.as_ref().err().map(|error| error.code),
            next.as_ref().err().map(|error| error.code),
        ),
        (None, None, Some(ErrorCode::UnsupportedCapability)),
        "{disabled:?} {repeat:?} {next:?}"
    );
    assert_eq!(
        repeat.expect("answered from its record").draft,
        bound.draft,
        "the repeat is the answer the action was given"
    );
}

/// KR-REQ-12.29: a package that the admissions in force name and that the daemon cannot read leaves
/// the declaration not known, which is a refusal of this attempt alone: it is not retained, so the
/// same action asked again once the package can be read binds.
///
/// The admissions are computed first, by a read of the plugin list, so that the table of the
/// package is gone after they were and before the daemon reads the package for the first time.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_package_the_daemon_cannot_read_leaves_the_declaration_not_known_and_unretained() {
    use kr_protocol::transfer::InsertionMethod;

    let temp = kr_ipc::testing::TempHost::create();
    let _installed = declared_package::install(
        &temp,
        &kr_worker::broker::connectors::fixture::Shape::codex_backend_attaching(),
    )
    .await;
    let catalogue = temp.environment().state_dir().join("catalogue");
    let host = host_on(temp).await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;
    let action = ActionId::new(kr_ipc::new_uuid());
    let listed = control
        .request(
            Method::PluginList,
            &kr_protocol::catalogue::PluginListParams {
                environment_id: host.environment_id,
            },
        )
        .await
        .expect("the call reaches the daemon");
    let aside = declared_package::put_aside(&catalogue, &declared_package::plugin());

    let unknown = bound_with(
        &mut control,
        &host,
        action,
        &draft,
        &handle,
        declared_contribution(&handle, InsertionMethod::TypedSubmission),
    )
    .await;
    aside.restore();
    let again = bound_with(
        &mut control,
        &host,
        action,
        &draft,
        &handle,
        declared_contribution(&handle, InsertionMethod::TypedSubmission),
    )
    .await;

    assert_eq!(
        (
            listed.as_ref().err().map(|error| error.code),
            unknown.as_ref().err().map(|error| error.code),
            again.as_ref().err().map(|error| error.code),
        ),
        (None, Some(ErrorCode::ResourceUnavailable), None),
        "{listed:?} {unknown:?} {again:?}"
    );
}

/// A package whose catalogue's index the daemon cannot read is held back by the admissions in
/// force, and no other package declares the path: the declaration is not known, which is a refusal
/// of this attempt alone and is not retained, so the same action asked again once the index can be
/// read binds. No snapshot is computed before the index is moved aside, so the admissions the bind
/// meets are the ones made without it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_index_the_daemon_cannot_read_leaves_the_declaration_not_known_and_unretained() {
    use kr_protocol::transfer::InsertionMethod;

    let temp = kr_ipc::testing::TempHost::create();
    let _installed = declared_package::install(
        &temp,
        &kr_worker::broker::connectors::fixture::Shape::codex_backend_attaching(),
    )
    .await;
    let catalogue = temp.environment().state_dir().join("catalogue");
    let host = host_on(temp).await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;
    let action = ActionId::new(kr_ipc::new_uuid());
    let aside = declared_package::put_indexes_aside(&catalogue);

    let unknown = bound_with(
        &mut control,
        &host,
        action,
        &draft,
        &handle,
        declared_contribution(&handle, InsertionMethod::TypedSubmission),
    )
    .await;
    aside.restore();
    let again = bound_with(
        &mut control,
        &host,
        action,
        &draft,
        &handle,
        declared_contribution(&handle, InsertionMethod::TypedSubmission),
    )
    .await;

    assert_eq!(
        (
            unknown.as_ref().err().map(|error| error.code),
            again.as_ref().err().map(|error| error.code),
        ),
        (Some(ErrorCode::ResourceUnavailable), None),
        "{unknown:?} {again:?}"
    );
}

/// Starts a daemon whose environment has the package of `first` installed and enabled, and the
/// package of `second`, which names another package, beside it.
#[cfg(unix)]
async fn host_declaring_beside(
    first: &kr_worker::broker::connectors::fixture::Shape,
    second: &kr_worker::broker::connectors::fixture::Shape,
) -> (Host, [declared_package::Installed; 2]) {
    let temp = kr_ipc::testing::TempHost::create();
    let installed = declared_package::install_both(&temp, first, second).await;
    (host_on(temp).await, installed)
}

/// KR-REQ-12.29, KR-REQ-07.45: two admitted packages that integrate one command are both left out
/// of what a worker reads, so neither declares a path, and that is known: it is not a package that
/// could not be read. A typed submission that one of them declares is refused as an undeclared path
/// with the retry that names a configuration change, and the refusal is kept: it is still the
/// answer to the same action once the conflict is gone, and a new action for the same contribution
/// binds then.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_packages_that_integrate_one_command_leave_the_path_undeclared_and_the_refusal_kept() {
    use kr_protocol::error::RetryCategory;
    use kr_protocol::transfer::InsertionMethod;
    use kr_worker::broker::connectors::fixture::Shape;

    let twin = Shape {
        plugin_name: "codex-twin",
        display_name: "Codex CLI twin",
        ..Shape::codex_backend_answering()
    };
    let (host, _installed) = host_declaring_beside(&Shape::codex_backend_attaching(), &twin).await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;
    let action = ActionId::new(kr_ipc::new_uuid());
    let declared = declared_contribution(&handle, InsertionMethod::TypedSubmission);

    let first = bound_with(
        &mut control,
        &host,
        action,
        &draft,
        &handle,
        declared.clone(),
    )
    .await;
    // The conflict ends: the package that only integrates the command is disabled.
    let disabled = control
        .mutate(
            Method::PluginDisable,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &kr_protocol::catalogue::PluginEnableParams {
                environment_id: host.environment_id,
                plugin_id: declared_package::plugin_of(&twin),
            },
        )
        .await
        .expect("the call reaches the daemon");
    let repeat = bound_with(
        &mut control,
        &host,
        action,
        &draft,
        &handle,
        declared.clone(),
    )
    .await;
    let next = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &draft,
        &handle,
        declared,
    )
    .await;

    assert_eq!(
        (
            first.as_ref().err().map(|error| (error.code, error.retry)),
            disabled.as_ref().err().map(|error| error.code),
            repeat.as_ref().err().map(|error| error.code),
            next.as_ref().err().map(|error| error.code),
        ),
        (
            Some((
                ErrorCode::UnsupportedCapability,
                RetryCategory::ConfigurationChange
            )),
            None,
            Some(ErrorCode::UnsupportedCapability),
            None
        ),
        "{first:?} {disabled:?} {repeat:?} {next:?}"
    );
    assert_eq!(
        repeat.expect_err("answered from the record").message,
        first.expect_err("refused").message,
        "the repeat is the answer the action was given"
    );
}

/// How long a case that waits for the admissions' bound may take in all: past it the case fails by
/// its own assertion and does not hang.
#[cfg(unix)]
const CASE_BOUND: std::time::Duration = std::time::Duration::from_secs(90);

/// The wait for a held package check to be reached.
#[cfg(unix)]
const REACHED_WITHIN: std::time::Duration = std::time::Duration::from_secs(30);

/// Holds the package check of the first admissions snapshot that reaches one, on its blocking
/// thread, until the returned sender is dropped or sends. Returns the end that hears the check
/// arrive and the sender that lets it go. Every later check goes through.
#[cfg(unix)]
fn hold_the_first_package_check(
    host: &Host,
) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    use kr_controller::catalogue::TestingPoint;
    use std::sync::PoisonError;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (reached, heard) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (reached, released) = (
        std::sync::Mutex::new(reached),
        std::sync::Mutex::new(released),
    );
    let first = AtomicBool::new(true);
    host.controller.catalogue().at_testing_point(move |point| {
        if point == TestingPoint::PackageChecks && first.swap(false, Ordering::SeqCst) {
            let _ = reached
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send(());
            let _ = released
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .recv_timeout(std::time::Duration::from_secs(60));
        }
    });
    (heard, release)
}

/// The actor that owns `draft_id`, read from the transfer journal beside the running daemon.
#[cfg(unix)]
fn owner_of(host: &Host, draft_id: kr_protocol::ids::DraftId) -> kr_protocol::ids::ActorId {
    the_draft_in_the_journal(host, draft_id).actor_id
}

/// `draft_id` as the transfer journal holds it, read beside the running daemon.
#[cfg(unix)]
fn the_draft_in_the_journal(
    host: &Host,
    draft_id: kr_protocol::ids::DraftId,
) -> kr_transfer::store::DraftRow {
    kr_transfer::Store::open(
        kr_transfer::StagingArea::store_path(&host.temp.environment()),
        host.environment_id,
    )
    .expect("opens the transfer journal")
    .draft(draft_id)
    .expect("reads the draft")
    .expect("the draft is there")
}

/// The binding of `handle` to `draft` for the files of a prompt, with the contribution the
/// installed package declares: the parameters of the action the next cases perform.
#[cfg(unix)]
fn declared_binding(
    draft: &kr_protocol::transfer::DraftRecord,
    handle: &kr_protocol::transfer::AttachmentHandle,
) -> kr_protocol::transfer::AgentDraftAddAttachmentParams {
    kr_protocol::transfer::AgentDraftAddAttachmentParams {
        draft_id: draft.draft_id,
        expected_revision: draft.revision,
        transfer_id: handle.transfer_id,
        contribution: declared_contribution(
            handle,
            kr_protocol::transfer::InsertionMethod::TypedSubmission,
        ),
    }
}

/// KR-REQ-12.29, KR-REQ-23.41: a package whose manifest inserts attachments by the composer, with a
/// table that routes the files of a prompt, does not declare a typed submission: the contribution
/// that equals everything else the package states is refused as an undeclared path.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_package_that_inserts_by_the_composer_does_not_declare_a_typed_submission() {
    use kr_protocol::transfer::InsertionMethod;
    use kr_worker::broker::connectors::fixture::Shape;

    let shape = Shape {
        attachments: Some(serde_json::json!({
            "accepted_media_types": ["application/octet-stream"],
            "max_bytes": "1024",
            "max_count": 2,
            "insertion": "native_composer",
            "external_destination": null
        })),
        ..Shape::codex_backend_attaching()
    };
    let (host, _installed) = host_declaring(&shape).await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;

    let answer = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &draft,
        &handle,
        declared_contribution(&handle, InsertionMethod::TypedSubmission),
    )
    .await;

    assert_eq!(
        answer.as_ref().err().map(|error| error.code),
        Some(ErrorCode::UnsupportedCapability),
        "a package that inserts by the composer declares no upload to the upstream: {answer:?}"
    );
}

/// KR-REQ-12.29: one admitted package declares the contribution and another cannot be read: the
/// binding is admitted, because the package that declares it settles the question, whatever order
/// the packages are read in. The admissions are computed first, by a read of the plugin list, so
/// that the table of the other package is gone after they were and before the daemon reads the
/// packages for the first time.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_package_that_declares_the_contribution_binds_while_another_cannot_be_read() {
    use kr_worker::broker::connectors::fixture::Shape;

    // A package of another name that integrates another command, so that the two are not in
    // conflict and the second is only unreadable.
    let mut integration = Shape::codex_backend()
        .integration
        .expect("the package integrates a command");
    integration["command"] = "codexspare".into();
    let spare = Shape {
        plugin_name: "codex-spare",
        display_name: "Codex CLI spare",
        executable: "codexspare",
        integration: Some(integration),
        ..Shape::codex_backend_answering()
    };
    let temp = kr_ipc::testing::TempHost::create();
    let _installed =
        declared_package::install_both(&temp, &Shape::codex_backend_attaching(), &spare).await;
    let catalogue = temp.environment().state_dir().join("catalogue");
    let host = host_on(temp).await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;
    let listed = control
        .request(
            Method::PluginList,
            &kr_protocol::catalogue::PluginListParams {
                environment_id: host.environment_id,
            },
        )
        .await
        .expect("the call reaches the daemon");
    let aside = declared_package::put_aside(&catalogue, &declared_package::plugin_of(&spare));

    let answer = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &draft,
        &handle,
        declared_contribution(
            &handle,
            kr_protocol::transfer::InsertionMethod::TypedSubmission,
        ),
    )
    .await;
    aside.restore();

    assert_eq!(
        (
            listed.as_ref().err().map(|error| error.code),
            answer.as_ref().err().map(|error| error.code),
        ),
        (None, None),
        "{listed:?} {answer:?}"
    );
}

/// KR-REQ-12.29: admissions that are not computed within the bound refuse the attempt and leave
/// nothing behind. A package check is held beyond the bound of the wait for the admissions: the
/// bind is refused as unavailable, nothing is retained for the action and the draft is as it was,
/// and the same action asked again once the check is let go binds.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admissions_that_are_not_computed_in_time_refuse_the_attempt_and_leave_nothing_retained() {
    use kr_protocol::transfer::AgentDraftAddAttachmentResult;
    use kr_worker::broker::connectors::fixture::Shape;

    let ran = tokio::time::timeout(CASE_BOUND, async {
        let (host, _installed) = host_declaring(&Shape::codex_backend_attaching()).await;
        let mut control = client(&host).await;
        let mut chunks = channel(&host).await;
        let handle =
            published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
        let draft = a_draft_through_the_daemon(&host, &mut control).await;
        let actor = owner_of(&host, draft.draft_id);
        let action = ActionId::new(kr_ipc::new_uuid());
        let mutation = control
            .compose(
                Method::AgentDraftAddAttachment,
                action,
                ActionTarget::environment(host.environment_id),
                &declared_binding(&draft, &handle),
            )
            .await
            .expect("composes the mutation");
        let digest = kr_protocol::digest::mutation_digest(&mutation, &actor).expect("digests it");
        let service = Arc::clone(host.controller.transfer().service());
        let retained = || {
            service
                .retained_action(
                    &actor,
                    action.get(),
                    Method::AgentDraftAddAttachment.as_str(),
                    digest,
                )
                .expect("reads the record")
        };
        let (reached, release) = hold_the_first_package_check(&host);

        let refused = control
            .repeat(&mutation)
            .await
            .expect("the call reaches the daemon");
        let holding = tokio::task::spawn_blocking(move || reached.recv_timeout(REACHED_WITHIN))
            .await
            .expect("the wait ran");

        assert!(
            holding.is_ok(),
            "the bind waited for the admissions, whose package check is the one that was held"
        );
        assert_eq!(
            refused.as_ref().err().map(|error| error.code),
            Some(ErrorCode::ResourceUnavailable),
            "{refused:?}"
        );
        assert!(
            retained().is_none(),
            "nothing is retained for the action while its refusal stands"
        );
        assert_eq!(
            the_draft_in_the_journal(&host, draft.draft_id).revision,
            draft.revision,
            "the draft is as it was"
        );

        drop(release);
        let again = control
            .repeat(&mutation)
            .await
            .expect("the call reaches the daemon");
        assert_eq!(
            again.as_ref().err().map(|error| error.code),
            None,
            "the same action binds once the check is let go: {again:?}"
        );
        let bound: AgentDraftAddAttachmentResult = typed(&again.expect("bound"));
        assert!(
            bound.draft.revision.get() > draft.revision.get(),
            "the bind took a revision"
        );
        assert!(retained().is_some(), "the binding is retained as made");
    })
    .await;
    assert!(
        ran.is_ok(),
        "the case did not end within its bound of {CASE_BOUND:?}"
    );
}

/// KR-REQ-12.29, KR-REQ-24.09: two copies of one action pass the door before either has a record,
/// and the copy whose declaration is not known at the bound is answered with the record the other
/// copy made: the daemon looks for the record before it asks whether the path is declared, so
/// what the other copy did stands for it, and it keeps nothing of its own.
///
/// The first copy waits for the admissions, whose package check is held beyond the bound of that
/// wait. The other copy completes the same action through the transfer service, as a copy that
/// arrived another way would have: a copy of the mutation over a second connection is refused for
/// its window while the first is carried out, so it cannot be the one that completes.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_could_not_learn_the_declaration_is_answered_with_the_record_another_copy_made()
{
    use kr_protocol::transfer::AgentDraftAddAttachmentResult;
    use kr_worker::broker::connectors::fixture::Shape;

    let ran = tokio::time::timeout(CASE_BOUND, async {
        let (host, _installed) = host_declaring(&Shape::codex_backend_attaching()).await;
        let mut first = client(&host).await;
        let mut chunks = channel(&host).await;
        let handle =
            published_through_the_daemon(&host, &mut first, &mut chunks, &pattern(64)).await;
        let draft = a_draft_through_the_daemon(&host, &mut first).await;
        let actor = owner_of(&host, draft.draft_id);
        let action = ActionId::new(kr_ipc::new_uuid());
        let params = declared_binding(&draft, &handle);
        let mutation = first
            .compose(
                Method::AgentDraftAddAttachment,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("composes the mutation");
        let digest = kr_protocol::digest::mutation_digest(&mutation, &actor).expect("digests it");
        let service = Arc::clone(host.controller.transfer().service());
        let retained = || {
            service
                .retained_action(
                    &actor,
                    action.get(),
                    Method::AgentDraftAddAttachment.as_str(),
                    digest,
                )
                .expect("reads the record")
        };
        let (reached, release) = hold_the_first_package_check(&host);

        let held = {
            let copy = mutation.clone();
            tokio::spawn(async move { first.repeat(&copy).await })
        };
        let holding = tokio::task::spawn_blocking(move || reached.recv_timeout(REACHED_WITHIN))
            .await
            .expect("the wait ran");
        assert!(
            holding.is_ok(),
            "the first copy reached the package check of its admissions"
        );
        assert!(
            retained().is_none(),
            "no copy has a record while the first waits"
        );

        let completed = {
            let (service, actor, params) = (Arc::clone(&service), actor.clone(), params.clone());
            tokio::task::spawn_blocking(move || {
                service.draft_add_attachment(
                    &actor,
                    &params,
                    Some(&kr_transfer::service::Action {
                        actor_id: actor.clone(),
                        action_id: action.get(),
                        method: Method::AgentDraftAddAttachment.as_str().to_owned(),
                        payload_digest: digest,
                        admission: kr_transfer::service::Admission::none(),
                    }),
                    None,
                )
            })
            .await
            .expect("the task ran")
            .expect("the other copy binds")
        };
        let record = retained();
        let answer = held
            .await
            .expect("the first copy ran")
            .expect("the call reaches the daemon");

        assert_eq!(
            answer.as_ref().err().map(|error| error.code),
            None,
            "the first copy is answered with the record of the other: {answer:?}"
        );
        let answered: AgentDraftAddAttachmentResult = typed(&answer.expect("answered"));
        assert_eq!(
            answered, completed,
            "the answer is the record the other copy made"
        );
        assert!(record.is_some(), "the other copy's record stands");
        assert_eq!(
            retained(),
            record,
            "the first copy retained nothing of its own"
        );
        drop(release);
    })
    .await;
    assert!(
        ran.is_ok(),
        "the case did not end within its bound of {CASE_BOUND:?}"
    );
}

/// KR-REQ-12.29: a contribution that names no image type may state a model media capability and
/// binds: the daemon reads the capability as an implication of naming an image type, not as an
/// equivalence with it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_contribution_that_names_no_image_type_may_state_the_model_media_capability() {
    use kr_protocol::transfer::InsertionMethod;

    let (host, _installed) =
        host_declaring(&kr_worker::broker::connectors::fixture::Shape::codex_backend_attaching())
            .await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let handle = published_through_the_daemon(&host, &mut control, &mut chunks, &pattern(64)).await;
    let draft = a_draft_through_the_daemon(&host, &mut control).await;
    let mut stating = declared_contribution(&handle, InsertionMethod::TypedSubmission);
    stating.model_media_capability = true;

    let answer = bound_with(
        &mut control,
        &host,
        ActionId::new(kr_ipc::new_uuid()),
        &draft,
        &handle,
        stating,
    )
    .await;

    assert_eq!(
        answer.as_ref().err().map(|error| error.code),
        None,
        "{answer:?}"
    );
}

/// KR-REQ-24.09: the daemon's own expiry sweep runs against the archive's view of its sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_sweeps_under_the_archives_view_of_its_sessions() {
    let host = host().await;
    let retention = {
        // Read the way the daemon reads it, on a blocking task: the registry's lock is a
        // task-aware one and its blocking form is only correct off the reactor.
        let controller = Arc::clone(&host.controller);
        tokio::task::spawn_blocking(move || controller.archive_retention())
            .await
            .expect("the task ran")
            .expect("reads the archive")
    };
    assert!(
        retention.is_empty(),
        "this environment has created no sessions"
    );
    let sweep = host
        .controller
        .transfer()
        .sweep(&Arc::downgrade(&host.controller))
        .await
        .expect("the sweep runs");
    assert_eq!(sweep.expired_uploads, 0);
    assert_eq!(sweep.expired_attachments, 0);
    assert_eq!(sweep.expired_snapshots, 0);
}

/// A sweep waiting for its blocking thread keeps nothing of the daemon, and with it the
/// environment's lock, once the daemon's owner has let it go; when its turn comes, it finds the
/// daemon gone and does nothing.
///
/// The runtime here has one blocking thread, which this test takes. A sweep is queued as it is
/// asked for, so from then on it waits for that thread.
#[test]
fn a_sweep_waiting_to_run_does_not_keep_its_daemon() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let temp = kr_ipc::testing::TempHost::create();
        let environment = temp.environment();
        let environment_id = temp.environment_id();
        let controller = start_controller(&environment, environment_id).await;

        // The runtime's one blocking thread, taken until this test lets it go.
        let (taken, taking) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let occupied = tokio::task::spawn_blocking(move || {
            let _ = taken.send(());
            let _ = held.recv();
        });
        taking.await.expect("the blocking thread is taken");

        // Queued as it is asked for: from here the sweep waits for the thread.
        let daemon = Arc::downgrade(&controller);
        let swept = controller.transfer().sweep(&daemon);

        drop(controller);
        // The daemon's own passes hold it for a moment each time they run, and it goes when the
        // last of them lets go. A pass that waits for the thread this test holds keeps nothing of
        // the daemon, so it goes while that thread is still taken. The bound ends a wait that
        // never ends; it is not a time the daemon is held to.
        let dropped = std::time::Instant::now();
        while daemon.strong_count() > 0 {
            assert!(
                dropped.elapsed() < std::time::Duration::from_secs(120),
                "a sweep waiting for its thread keeps nothing of the daemon, and neither does \
                 any other task of it: it is still held {} time(s)",
                daemon.strong_count()
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        // Its turn comes after the daemon has gone: it does nothing, and says why.
        let _ = release.send(());
        occupied.await.expect("the blocking thread is let go");
        let refused = swept
            .await
            .expect_err("a sweep whose daemon has gone does nothing");
        assert_eq!(refused.code, ErrorCode::ResourceUnavailable);

        // Another daemon takes the environment. The daemon's last reference may have gone on
        // another thread, which lets the environment go only once it has closed the daemon's
        // stores, so the start waits for that, within a bound.
        drop(start_controller(&environment, environment_id).await);
    });
}

fn failure(outcome: std::result::Result<ParamsValue, ProtocolError>) -> ProtocolError {
    match outcome {
        Ok(value) => panic!("expected a refusal, got {value:?}"),
        Err(error) => error,
    }
}

/// KR-REQ-23.41: the admission a transfer mutation runs under is checked again at dispatch, so an
/// action whose accepted deadline has passed writes nothing.
///
/// The deadline is the earliest of the window's expiry and the lifetime the caller asked for, so a
/// caller that asks for no lifetime at all is admitted by the envelope check and then refused by
/// the barrier in front of the write. That is the ordering under test: the envelope accepted it,
/// and the last check before the effect did not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_action_whose_admitted_deadline_passed_is_refused_before_it_writes() {
    let host = host().await;
    let mut control = client(&host).await;
    let bytes = pattern(64);
    let mut mutation = control
        .compose(
            Method::UploadBegin,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &begin_params(&host, &bytes, "notes.bin"),
        )
        .await
        .expect("composes the mutation");
    mutation.requested_ttl_ms = kr_protocol::scalars::DurationMs::new(0);

    let refusal = failure(
        control
            .repeat(&mutation)
            .await
            .expect("the call reaches the daemon"),
    );

    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(
        refusal.message.contains("deadline"),
        "the refusal says what ran out: {}",
        refusal.message
    );
    // Nothing was reserved: the environment has no staged bytes at all.
    assert_eq!(
        host.controller
            .transfer()
            .service()
            .staged_byte_len()
            .expect("reads the staged total"),
        0
    );
}

mod fence_support;
mod restamp_support;
mod teardown;

/// KR-REQ-09.09, 09.12 and 26.16: a withdrawal whose fence could not be raised stops a transfer
/// mutation. The daemon admits `draft.create` on its own socket; the transfer service asks the
/// check every service asks from inside its work, once it has looked for a retained record and
/// immediately before it acts, and the refusal is the fence's own.
///
/// A draft and the record of the action that created it are committed together, so an action that
/// wrote nothing has no record: the same action asked again is refused again rather than answered
/// with a draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transfer_writes_nothing_while_a_fence_is_owed() {
    let host = host().await;
    let mut control = client(&host).await;
    let registry = fence_support::owe_a_fence(&host.controller, &host.temp.environment()).await;
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let params = DraftCreateParams {
        environment_id: host.environment_id,
        device_id: Nullable::null(),
        session_id: Nullable::null(),
        application_instance_id: Nullable::null(),
        text: "admitted while a fence is owed".to_owned(),
    };
    for attempt in ["the first submission", "the same action again"] {
        let refusal = failure(
            control
                .mutate(
                    Method::DraftCreate,
                    action_id,
                    ActionTarget::environment(host.environment_id),
                    &params,
                )
                .await
                .expect("the call reaches the daemon"),
        );
        assert_eq!(
            refusal.code,
            ErrorCode::PermissionDenied,
            "{attempt}: {refusal:?}"
        );
        assert!(
            refusal.message.contains("could not be raised"),
            "{attempt}: {refusal:?}"
        );
    }
    fence_support::clear_the_fault(&registry);
    host.stop().await;
}

/// KR-REQ-23.41: a mutation whose envelope names a different session from the transfer it acts on
/// is refused, whoever owns the transfer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mutation_that_names_another_session_than_its_transfer_is_refused() {
    let host = host().await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let bytes = pattern(64);
    let session = SessionId::new(kr_ipc::new_uuid());
    let elsewhere = SessionId::new(kr_ipc::new_uuid());
    let target = ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(session),
        session_epoch: Nullable::some(SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let mut params = begin_params(&host, &bytes, "notes.bin");
    params.session_id = Nullable::some(session);
    let begun: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.begin succeeds"),
    );
    let (chunk, payload) = chunk_of(&bytes, 0);
    chunks
        .send_chunk(&target, begun.transfer_id, chunk, payload)
        .await
        .expect("the chunk is accepted under the session that owns the transfer");

    // The same transfer, named by a request whose envelope points at another session.
    let refusal = failure(
        control
            .mutate(
                Method::UploadFinish,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget {
                    session_id: Nullable::some(elsewhere),
                    ..target.clone()
                },
                &UploadFinishParams {
                    transfer_id: begun.transfer_id,
                    declared_byte_len: U64::new(bytes.len() as u64),
                    declared_digest: digest(&bytes),
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refusal.code, ErrorCode::InvalidArgument);
    assert!(
        refusal.message.contains("session"),
        "the refusal names the disagreement: {}",
        refusal.message
    );

    // A target that names no session at all is refused too: an object that belongs to a session is
    // acted on by a request that names that session, or the receipt names something the effect
    // never touched.
    let refusal = failure(
        control
            .mutate(
                Method::UploadFinish,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &UploadFinishParams {
                    transfer_id: begun.transfer_id,
                    declared_byte_len: U64::new(bytes.len() as u64),
                    declared_digest: digest(&bytes),
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refusal.code, ErrorCode::InvalidArgument);
    assert!(
        refusal.message.contains("session"),
        "the refusal says what the target left out: {}",
        refusal.message
    );

    // The transfer is untouched, and the same call under its own session publishes it.
    let finished: UploadFinishResult = typed(
        &control
            .mutate(
                Method::UploadFinish,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &UploadFinishParams {
                    transfer_id: begun.transfer_id,
                    declared_byte_len: U64::new(bytes.len() as u64),
                    declared_digest: digest(&bytes),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.finish succeeds under the session that owns it"),
    );
    assert_eq!(finished.handle.content_digest, digest(&bytes));
    assert_eq!(finished.handle.session_id, Nullable::some(session));
}

/// KR-REQ-14.12, KR-REQ-24.09: a daemon that ends mid-upload leaves a transfer its replacement
/// resumes from the verified chunk bitmap, under the same identifier.
///
/// The daemon is ended the way its process ending would end it: both endpoints are released, the
/// controller is dropped with its journal connection, and a replacement opens the same environment
/// and binds the same addresses.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_daemon_resumes_an_upload_from_its_bitmap() {
    let first = host().await;
    // Two chunks, of which exactly one arrives before the daemon ends.
    let bytes = pattern(UPLOAD_CHUNK_LEN + 4096);
    let transfer_id: TransferId;
    let temp = {
        let mut control = client(&first).await;
        let mut chunks = channel(&first).await;
        let begun: UploadBeginResult = typed(
            &control
                .mutate(
                    Method::UploadBegin,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(first.environment_id),
                    &begin_params(&first, &bytes, "notes.bin"),
                )
                .await
                .expect("the call reaches the daemon")
                .expect("upload.begin succeeds"),
        );
        transfer_id = begun.transfer_id;
        assert_eq!(begun.layout.chunk_count, U64::new(2));
        let (chunk, payload) = chunk_of(&bytes, 0);
        chunks
            .send_chunk(
                &ActionTarget::environment(first.environment_id),
                transfer_id,
                chunk,
                payload,
            )
            .await
            .expect("the first chunk is accepted");
        drop(control);
        drop(chunks);
        first.stop().await
    };

    let second = host_on(temp).await;
    let mut control = client(&second).await;
    let mut chunks = channel(&second).await;

    let status: UploadStatusResult = typed(
        &control
            .request(Method::UploadStatus, &UploadStatusParams { transfer_id })
            .await
            .expect("the call reaches the replacement daemon")
            .expect("upload.status succeeds"),
    );
    assert_eq!(status.state, UploadState::Receiving);
    let bitmap = ChunkBitmap::decode(&status.received_chunks, status.layout.chunk_count.get())
        .expect("a bitmap for this layout");
    assert_eq!(
        bitmap.missing(),
        vec![1],
        "the chunk that arrived is recorded and the other one is not"
    );

    for index in bitmap.missing() {
        let (chunk, payload) = chunk_of(&bytes, index);
        chunks
            .send_chunk(
                &ActionTarget::environment(second.environment_id),
                transfer_id,
                chunk,
                payload,
            )
            .await
            .expect("the remaining chunk is accepted by the replacement");
    }

    let finished: UploadFinishResult = typed(
        &control
            .mutate(
                Method::UploadFinish,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(second.environment_id),
                &UploadFinishParams {
                    transfer_id,
                    declared_byte_len: U64::new(bytes.len() as u64),
                    declared_digest: digest(&bytes),
                },
            )
            .await
            .expect("the call reaches the replacement daemon")
            .expect("upload.finish succeeds"),
    );
    assert_eq!(finished.handle.transfer_id, transfer_id);
    assert_eq!(finished.handle.content_digest, digest(&bytes));
    assert_eq!(finished.handle.byte_len, U64::new(bytes.len() as u64));
}

/// Publishes `bytes` for `session_id` and binds them to a new draft for it, as an insertion no
/// upstream evidence has confirmed. Returns the draft and the file's handle.
fn offer(
    service: &kr_transfer::TransferService,
    host: &Host,
    session_id: SessionId,
    bytes: &[u8],
) -> (
    kr_protocol::transfer::DraftRecord,
    kr_protocol::transfer::AttachmentHandle,
) {
    let actor = test_actor();
    let handle = publish_for(service, host, session_id, bytes);
    let draft = service
        .draft_create(
            &actor,
            &DraftCreateParams {
                environment_id: host.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(session_id),
                application_instance_id: Nullable::null(),
                text: "have a look at this".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect("creates the draft")
        .draft;
    let bound = bind(service, &draft, &handle).expect("binds the attachment");
    assert_eq!(
        bound.attachment.state,
        kr_protocol::transfer::InsertionState::Recorded
    );
    (bound.draft, handle)
}

fn test_actor() -> kr_protocol::ids::ActorId {
    kr_protocol::ids::ActorId::new("local:transfer-test").expect("a principal")
}

fn publish_for(
    service: &kr_transfer::TransferService,
    host: &Host,
    session_id: SessionId,
    bytes: &[u8],
) -> kr_protocol::transfer::AttachmentHandle {
    let actor = test_actor();
    let begun = service
        .upload_begin(
            &actor,
            &UploadBeginParams {
                session_id: Nullable::some(session_id),
                ..begin_params(host, bytes, "notes.bin")
            },
            None,
            None,
        )
        .expect("reserves the upload");
    let (chunk, payload) = chunk_of(bytes, 0);
    service
        .upload_chunk(
            &actor,
            &kr_protocol::transfer::UploadChunkParams {
                transfer_id: begun.transfer_id,
                chunk,
                bytes: payload,
            },
            None,
        )
        .expect("takes the chunk");
    service
        .upload_finish(
            &actor,
            &UploadFinishParams {
                transfer_id: begun.transfer_id,
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest(bytes),
            },
            None,
        )
        .expect("publishes the attachment")
        .handle
}

/// Binds a published file to a draft as a verified composer insertion, through the transfer service.
///
/// The daemon binds that path only for an integration that declared it, so these tests make the
/// binding the declaring integration will make.
fn bind(
    service: &kr_transfer::TransferService,
    draft: &kr_protocol::transfer::DraftRecord,
    handle: &kr_protocol::transfer::AttachmentHandle,
) -> kr_transfer::Result<kr_protocol::transfer::AgentDraftAddAttachmentResult> {
    service.draft_add_attachment(
        &test_actor(),
        &kr_protocol::transfer::AgentDraftAddAttachmentParams {
            draft_id: draft.draft_id,
            expected_revision: draft.revision,
            transfer_id: handle.transfer_id,
            contribution: kr_protocol::transfer::AttachmentContribution {
                operation_id: "attach".to_owned(),
                accepted_media_types: vec![handle.declared_media_type.clone()],
                max_byte_len: U64::new(1024),
                max_count: U64::new(2),
                insertion_method: kr_protocol::transfer::InsertionMethod::VerifiedComposerInsertion,
                external_destination: Nullable::null(),
                model_media_capability: false,
            },
        },
        None,
        None,
    )
}

/// Records a closure for `session_id` in the registry the daemon of `environment` uses, as the end
/// of its worker leaves it before anything else acts on it.
fn record_a_closure(
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: EnvironmentId,
    session_id: SessionId,
) {
    kr_controller::registry::Registry::open(environment.registry_database(), environment_id)
        .expect("opens the daemon's registry")
        .record_closure(&kr_protocol::session::ClosureRecord {
            session_id,
            session_epoch: SessionEpoch::V1,
            reason: kr_protocol::session::ClosureReason::WorkerCrash,
            root_exit_code: Nullable::null(),
            root_signal: Nullable::null(),
            terminated: Vec::new(),
            surviving: Vec::new(),
            ownership_coverage: kr_protocol::session::OwnershipCoverage::Incomplete,
            durability: kr_protocol::session::Durability::Durable,
            closed_at_ms: kr_ipc::now_ms(),
        })
        .expect("records the closure");
}

/// KR-REQ-24.09: a daemon that stopped after it recorded a session's closure and before it ended
/// the insertions its agent never confirmed has them ended once its replacement has started: the
/// insertion is failed, and a binding for the session is refused, whether or not a draft named the
/// session when the closure was recorded. Another session's insertion stays. The start's own step
/// does this before the daemon serves, and the first sweep, which runs the same step, would do it
/// at once after, so the test cannot tell the two apart; the order is the code's, in `start.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_that_stopped_after_recording_a_closure_ends_its_insertions_when_the_next_starts()
{
    let first = host().await;
    let environment_id = first.environment_id;
    let (ended, unnamed, kept) = (
        SessionId::new(kr_ipc::new_uuid()),
        SessionId::new(kr_ipc::new_uuid()),
        SessionId::new(kr_ipc::new_uuid()),
    );
    let service = first.controller.transfer().service();
    let (ended_draft, ended_handle) = offer(service, &first, ended, &pattern(512));
    let (kept_draft, _) = offer(service, &first, kept, &pattern(513));

    // The daemon ends with two closures in its registry that it did not act on.
    let temp = first.stop().await;
    record_a_closure(&temp.environment(), environment_id, ended);
    record_a_closure(&temp.environment(), environment_id, unnamed);

    let second = host_on(temp).await;
    let service = second.controller.transfer().service();
    let actor = test_actor();
    let ended_now = service
        .draft(&actor, ended_draft.draft_id)
        .expect("reads the draft");
    assert_eq!(
        ended_now.attachments[0].state,
        kr_protocol::transfer::InsertionState::Failed,
        "{ended_now:?}"
    );
    assert_eq!(
        ended_now.attachments[0].handle, ended_handle,
        "the file is what it was"
    );

    // A session no draft named when its closure was recorded refuses a draft for it, and the
    // binding of an upload that belongs to it, all the same.
    let draft_for_unnamed = |service: &Arc<kr_transfer::TransferService>, session_id| {
        service.draft_create(
            &actor,
            &DraftCreateParams {
                environment_id,
                device_id: Nullable::null(),
                session_id,
                application_instance_id: Nullable::null(),
                text: "too late".to_owned(),
            },
            None,
            None,
            None,
        )
    };
    let refusal = draft_for_unnamed(service, Nullable::some(unnamed))
        .expect_err("a draft for a closed session");
    assert_eq!(refusal.code(), ErrorCode::SessionClosed, "{refusal:?}");
    let draft = draft_for_unnamed(service, Nullable::null())
        .expect("creates a draft that targets no session")
        .draft;
    let late = publish_for(service, &second, unnamed, &pattern(514));
    let refusal = bind(service, &draft, &late).expect_err("a binding for a closed session");
    assert_eq!(refusal.code(), ErrorCode::SessionClosed, "{refusal:?}");

    let held = service
        .draft(&actor, kept_draft.draft_id)
        .expect("reads the draft");
    assert_eq!(
        held.attachments[0].state,
        kr_protocol::transfer::InsertionState::Recorded,
        "a session with no closure keeps its insertion: {held:?}"
    );
}

/// KR-REQ-24.09: a closure written beneath a running daemon, which is what a hook whose write failed
/// leaves, is acted on by the transfer sweep: the insertion is failed, and a session no draft named
/// refuses a binding all the same, so a failed write does not leave the session open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sweep_ends_the_insertions_of_a_session_closed_beneath_a_running_daemon() {
    let host = host().await;
    let (session, unnamed) = (
        SessionId::new(kr_ipc::new_uuid()),
        SessionId::new(kr_ipc::new_uuid()),
    );
    let service = host.controller.transfer().service();
    let (draft, _) = offer(service, &host, session, &pattern(512));

    record_a_closure(&host.temp.environment(), host.environment_id, session);
    record_a_closure(&host.temp.environment(), host.environment_id, unnamed);
    host.controller
        .transfer()
        .sweep(&Arc::downgrade(&host.controller))
        .await
        .expect("the sweep runs");

    let ended = service
        .draft(&test_actor(), draft.draft_id)
        .expect("reads the draft");
    assert_eq!(
        ended.attachments[0].state,
        kr_protocol::transfer::InsertionState::Failed,
        "{ended:?}"
    );
    let draft_for_unnamed = |session_id| {
        service.draft_create(
            &test_actor(),
            &DraftCreateParams {
                environment_id: host.environment_id,
                device_id: Nullable::null(),
                session_id,
                application_instance_id: Nullable::null(),
                text: "too late".to_owned(),
            },
            None,
            None,
            None,
        )
    };
    let refusal =
        draft_for_unnamed(Nullable::some(unnamed)).expect_err("a draft for a closed session");
    assert_eq!(refusal.code(), ErrorCode::SessionClosed, "{refusal:?}");
    let other = draft_for_unnamed(Nullable::null())
        .expect("creates a draft that targets no session")
        .draft;
    let late = publish_for(service, &host, unnamed, &pattern(514));
    let refusal = bind(service, &other, &late).expect_err("a binding for a closed session");
    assert_eq!(refusal.code(), ErrorCode::SessionClosed, "{refusal:?}");
}

/// A closure's write that waits for a thread holds nothing of the daemon, as a sweep that waits
/// holds nothing, and writes nothing when its turn comes after the daemon has gone: the journal
/// still holds the binding as recorded and no ended session, until the next start, which ends the
/// insertions of every closure its registry holds, ends the insertion.
///
/// The runtime here has one blocking thread, which this test takes. The write is queued as it is
/// asked for, so from then on it waits for that thread.
#[test]
fn a_closures_write_waiting_to_run_does_not_keep_its_daemon() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let first = host().await;
        let environment_id = first.environment_id;
        let session = SessionId::new(kr_ipc::new_uuid());
        let (draft, _) = offer(
            first.controller.transfer().service(),
            &first,
            session,
            &pattern(512),
        );

        // The runtime's one blocking thread, taken until this test lets it go.
        let (taken, taking) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let occupied = tokio::task::spawn_blocking(move || {
            let _ = taken.send(());
            let _ = held.recv();
        });
        taking.await.expect("the blocking thread is taken");

        // The closure is recorded and its write queued, as a closure's end does them: from here
        // the write waits for the thread.
        record_a_closure(&first.temp.environment(), environment_id, session);
        let daemon = Arc::downgrade(&first.controller);
        let ending = first.controller.transfer().session_ended(&daemon, session);

        let temp = first.stop().await;
        let dropped = std::time::Instant::now();
        while daemon.strong_count() > 0 && dropped.elapsed() < std::time::Duration::from_secs(5) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            daemon.strong_count(),
            0,
            "a write waiting for its thread keeps nothing of the daemon"
        );

        // Its turn comes after the daemon has gone: it does nothing, and says nothing is wrong.
        let _ = release.send(());
        occupied.await.expect("the blocking thread is let go");
        ending
            .await
            .expect("a write whose daemon has gone does nothing");

        // It wrote nothing: the binding is as it was and no session is recorded as ended.
        {
            let journal = rusqlite::Connection::open(kr_transfer::StagingArea::store_path(
                &temp.environment(),
            ))
            .expect("opens the journal");
            let state: String = journal
                .query_row("SELECT state FROM draft_attachments", [], |row| row.get(0))
                .expect("reads the binding");
            assert_eq!(state, "recorded", "a write with no daemon wrote nothing");
            let ended: i64 = journal
                .query_row("SELECT COUNT(*) FROM ended_sessions", [], |row| row.get(0))
                .expect("reads the ended sessions");
            assert_eq!(ended, 0, "a write with no daemon recorded no session");
        }

        // The next start ends the insertion: by its own step or by the first sweep, which runs
        // the same step, and this test does not tell which.
        let second = host_on(temp).await;
        let ended = second
            .controller
            .transfer()
            .service()
            .draft(&test_actor(), draft.draft_id)
            .expect("reads the draft");
        assert_eq!(
            ended.attachments[0].state,
            kr_protocol::transfer::InsertionState::Failed,
            "{ended:?}"
        );
    });
}

/// KR-REQ-14.07: each endpoint carries the methods its frame bound is for, and nothing else.
///
/// The attachment endpoint exists because a 1 MiB chunk does not fit a control frame. Letting it
/// carry ordinary requests as well would make it a second admission with a larger bound, so the
/// two endpoints carry disjoint sets of methods and say so when a caller uses the wrong one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_endpoint_carries_only_the_methods_its_frame_bound_is_for() {
    let host = host().await;
    let mut control = client(&host).await;
    let bytes = pattern(64);
    let begun: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &begin_params(&host, &bytes, "notes.bin"),
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.begin succeeds"),
    );

    // A chunk on the control endpoint is refused, small enough to fit the frame or not.
    let (chunk, payload) = chunk_of(&bytes, 0);
    let refusal = failure(
        control
            .mutate(
                Method::UploadChunk,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &kr_protocol::transfer::UploadChunkParams {
                    transfer_id: begun.transfer_id,
                    chunk,
                    bytes: payload,
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(
        refusal.message.contains("attachment-chunk endpoint"),
        "the refusal names the endpoint that carries it: {}",
        refusal.message
    );

    // And an ordinary request on the attachment endpoint is refused there.
    let mut wrong = LocalClient::connect(&host.chunks, LocalClientKind::Cli, build())
        .await
        .expect("connects to the attachment-chunk endpoint");
    let refusal = failure(
        wrong
            .request(
                Method::UploadStatus,
                &UploadStatusParams {
                    transfer_id: begun.transfer_id,
                },
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains("control endpoint"));

    // The upload itself is untouched by either refusal: no chunk arrived and it is still receiving.
    let status: UploadStatusResult = typed(
        &control
            .request(
                Method::UploadStatus,
                &UploadStatusParams {
                    transfer_id: begun.transfer_id,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("upload.status succeeds"),
    );
    assert_eq!(status.state, UploadState::Receiving);
    let bitmap = ChunkBitmap::decode(&status.received_chunks, status.layout.chunk_count.get())
        .expect("a bitmap for this layout");
    assert_eq!(bitmap.missing(), vec![0]);
}

/// KR-REQ-14.12, KR-REQ-24.09: a daemon killed outright mid-upload leaves a transfer its
/// replacement resumes from the verified chunk bitmap, with every byte counted exactly once.
///
/// This one runs the daemon as a real process and ends it with `SIGKILL`: no unwinding, no
/// destructors, no flush of anything the journal had not already committed. The binary is copied
/// out of the source tree and every directory it touches is a temporary one, so the daemon opens
/// nothing in the tree.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_killed_mid_upload_is_replaced_and_the_upload_resumes() {
    // A tree that is kept, rather than removed from under it, where a daemon this test started
    // cannot be established as ended.
    let host = teardown::Tree::create();
    let environment = host.environment();
    let environment_id = host.environment_id();
    let program = host.root().join("kr-controller");
    // Started once here, where nothing is timed, so the operating system's check of a new
    // executable is not paid inside the wait for the daemon.
    kr_ipc::testing::place_and_start_once(
        std::path::Path::new(env!("CARGO_BIN_EXE_kr-controller")),
        &program,
        &["--version"],
    );
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let chunk_address = chunk_endpoint(&environment).expect("an addressable chunk endpoint");
    let bytes = pattern(UPLOAD_CHUNK_LEN + 4096);
    let declared = bytes.len() as u64;

    // Both guards clean up on the way out, including the way out an assertion takes.
    let mut first = start_daemon(&program, &host);
    wait_for_daemon(&endpoint).await;
    let transfer_id: TransferId;
    {
        let mut control = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects to the daemon this test started");
        let mut chunks = ChunkChannel::connect(&chunk_address, build())
            .await
            .expect("connects to its attachment endpoint");
        let begun: UploadBeginResult = typed(
            &control
                .mutate(
                    Method::UploadBegin,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(environment_id),
                    &UploadBeginParams {
                        environment_id,
                        session_id: Nullable::null(),
                        device_id: Nullable::null(),
                        declared_byte_len: U64::new(declared),
                        declared_digest: digest(&bytes),
                        declared_media_type: "application/octet-stream".to_owned(),
                        original_file_name: "notes.bin".to_owned(),
                    },
                )
                .await
                .expect("the call reaches the daemon")
                .expect("upload.begin succeeds"),
        );
        transfer_id = begun.transfer_id;
        assert_eq!(begun.layout.chunk_count, U64::new(2));
        let (chunk, payload) = chunk_of(&bytes, 0);
        chunks
            .send_chunk(
                &ActionTarget::environment(environment_id),
                transfer_id,
                chunk,
                payload,
            )
            .await
            .expect("the first chunk is accepted");
    }

    // The daemon dies where it stands.
    first
        .stop()
        .unwrap_or_else(|error| panic!("the first daemon ends where it stands: {error}"));

    let mut second = start_daemon(&program, &host);
    wait_for_daemon(&endpoint).await;
    let mut control = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects to the replacement");
    let mut chunks = ChunkChannel::connect(&chunk_address, build())
        .await
        .expect("connects to the replacement's attachment endpoint");

    let status: UploadStatusResult = typed(
        &control
            .request(Method::UploadStatus, &UploadStatusParams { transfer_id })
            .await
            .expect("the call reaches the replacement")
            .expect("upload.status succeeds"),
    );
    assert_eq!(status.state, UploadState::Receiving);
    assert_eq!(
        status.received_byte_len,
        U64::new(UPLOAD_CHUNK_LEN as u64),
        "the chunk that arrived is counted once, and the one that did not is not counted"
    );
    let bitmap = ChunkBitmap::decode(&status.received_chunks, status.layout.chunk_count.get())
        .expect("a bitmap for this layout");
    assert_eq!(bitmap.missing(), vec![1]);

    for index in bitmap.missing() {
        let (chunk, payload) = chunk_of(&bytes, index);
        let accepted = chunks
            .send_chunk(
                &ActionTarget::environment(environment_id),
                transfer_id,
                chunk,
                payload,
            )
            .await
            .expect("the remaining chunk is accepted");
        assert!(
            !accepted.duplicate,
            "the chunk that never arrived is not a duplicate"
        );
    }

    // Nothing serves an upload that is not published, however complete its chunks are.
    let refusal = failure(
        control
            .request(
                Method::DownloadBegin,
                &DownloadBeginParams {
                    environment_id,
                    resume_transfer_id: Nullable::null(),
                    source: Nullable::some(DownloadSource::Attachment { transfer_id }),
                    device_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the replacement"),
    );
    assert_eq!(
        refusal.code,
        ErrorCode::ResourceUnavailable,
        "an unpublished upload serves nothing: {}",
        refusal.message
    );

    let finished: UploadFinishResult = typed(
        &control
            .mutate(
                Method::UploadFinish,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &UploadFinishParams {
                    transfer_id,
                    declared_byte_len: U64::new(declared),
                    declared_digest: digest(&bytes),
                },
            )
            .await
            .expect("the call reaches the replacement")
            .expect("upload.finish succeeds"),
    );
    assert!(!finished.already_published);
    assert_eq!(finished.handle.transfer_id, transfer_id);
    assert_eq!(finished.handle.content_digest, digest(&bytes));
    assert_eq!(finished.handle.byte_len, U64::new(declared));

    // Nothing was double-counted: a second reservation reports the environment's staged total, and
    // it is this attachment's bytes plus the new reservation, once each.
    let next: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &UploadBeginParams {
                    environment_id,
                    session_id: Nullable::null(),
                    device_id: Nullable::null(),
                    declared_byte_len: U64::new(1),
                    declared_digest: digest(&[0]),
                    declared_media_type: "application/octet-stream".to_owned(),
                    original_file_name: "one.bin".to_owned(),
                },
            )
            .await
            .expect("the call reaches the replacement")
            .expect("upload.begin succeeds"),
    );
    assert_eq!(next.staged_byte_len, U64::new(declared + 1));

    // And the published attachment serves exactly the bytes that were uploaded.
    let download: DownloadBeginResult = typed(
        &control
            .request(
                Method::DownloadBegin,
                &DownloadBeginParams {
                    environment_id,
                    resume_transfer_id: Nullable::null(),
                    source: Nullable::some(DownloadSource::Attachment {
                        transfer_id: finished.handle.transfer_id,
                    }),
                    device_id: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the replacement")
            .expect("download.begin succeeds"),
    );
    assert_eq!(download.byte_len, U64::new(declared));
    assert_eq!(download.content_digest, digest(&bytes));
    let mut served = Vec::new();
    for index in 0..download.layout.chunk_count.get() {
        let chunk = chunks
            .read_chunk(download.transfer_id, index)
            .await
            .expect("the replacement serves the attachment's chunks");
        assert_eq!(chunk.chunk.digest, digest(chunk.bytes.as_slice()));
        served.extend_from_slice(chunk.bytes.as_slice());
    }
    assert_eq!(
        served, bytes,
        "the bytes that come back are the bytes that went in, across the kill"
    );

    drop(control);
    drop(chunks);
    second
        .stop()
        .unwrap_or_else(|error| panic!("the replacement daemon ends: {error}"));
    keys_are_this_test_s(
        &environment,
        environment_id,
        &host.root().join("daemon.log"),
    );
}

/// How long a killed daemon is given to be collected.
#[cfg(unix)]
const COLLECT_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

/// A daemon this test started, ended when it goes out of scope however that happens.
///
/// Its process handle is kept until the daemon is established as ended. A kill that failed, or a
/// daemon that was not collected in time, leaves the handle here and keeps the host tree, so the
/// directories a daemon that may still be running reads are never removed from under it.
#[cfg(unix)]
struct Daemon {
    child: Option<std::process::Child>,
    tree: teardown::Holder,
}

#[cfg(unix)]
impl Daemon {
    /// Ends it now, without giving it a chance to tidy up, and says whether it was seen to end.
    fn stop(&mut self) -> Result<(), String> {
        let Some(child) = self.child.as_mut() else {
            return Ok(());
        };
        // This test's own child, which it has not collected, so the handle's number is still its.
        child
            .kill()
            .map_err(|error| format!("the daemon could not be killed: {error}"))?;
        let deadline = std::time::Instant::now() + COLLECT_BOUND;
        let ended = loop {
            match child.try_wait() {
                Ok(Some(_)) => break Ok(()),
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Ok(None) => {
                    break Err(format!(
                        "the daemon had not ended {COLLECT_BOUND:?} after it was killed"
                    ));
                }
                Err(error) => break Err(format!("the daemon could not be waited for: {error}")),
            }
        };
        if ended.is_ok() {
            self.child = None;
        }
        ended
    }
}

#[cfg(unix)]
impl Drop for Daemon {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            self.tree.hold(format!(
                "the daemon this test started could not be established as ended: {error}"
            ));
        }
    }
}

/// Asserts the daemon kept its device keys where this test told it to.
///
/// A daemon started with `--secret-store file` writes them into this environment's own `secrets`
/// directory, which goes when the temporary host does. That is what keeps a test run out of the
/// person's own credential store, and this is the check that says it happened rather than the flag
/// on the command line saying it was asked for. The daemon's own log is checked too, because the
/// line it prints is what a run's evidence rests on when nobody is reading the directory.
#[cfg(unix)]
fn keys_are_this_test_s(
    environment: &kr_ipc::paths::EnvironmentPaths,
    environment_id: EnvironmentId,
    log: &std::path::Path,
) {
    let scope = environment_id.to_string();
    for purpose in kr_protocol::pairing::KeyPurpose::ALL {
        let name = kr_crypto::store::SecretName::device_key(&scope, purpose)
            .expect("a name this store takes");
        let path = name
            .as_str()
            .split('/')
            .fold(environment.secrets_dir(), |path, part| path.join(part));
        assert!(
            path.is_file(),
            "the daemon's {purpose:?} key is not at {}, so it went to a store this test does not own",
            path.display()
        );
    }
    // The daemon names the directory as it resolved it, which is not always how this test spells
    // it: a daemon given relative directories resolves them against the working directory the
    // kernel reports, and on macOS that has already followed the link at `/var`. So the two names
    // are compared as directories rather than as text.
    // The suffix is removed rather than split on, because a directory's own name may contain the
    // text the suffix starts with.
    let said = std::fs::read_to_string(log).unwrap_or_default();
    let named = said
        .lines()
        .find_map(|line| {
            line.strip_prefix("kr-controller: keys in the 0700 fallback directory at ")
        })
        .and_then(|rest| {
            rest.strip_suffix(" (protected only by OS account isolation and disk encryption)")
        })
        .unwrap_or_else(|| {
            panic!("the daemon's log does not say where its keys went; it says: {said}")
        });
    assert_eq!(
        std::fs::canonicalize(named).expect("the directory the daemon named"),
        std::fs::canonicalize(environment.secrets_dir()).expect("this test's secrets directory"),
        "the daemon named a directory other than this test's own"
    );
}

/// Starts the copied daemon on this test's own directories, with no worker program.
#[cfg(unix)]
fn start_daemon(program: &std::path::Path, host: &teardown::Tree) -> Daemon {
    start_daemon_with(program, host, false)
}

/// Starts the copied daemon, naming its directories relatively when `relative` is set.
///
/// A daemon is ordinarily given absolute directories, and an installation that gives it relative
/// ones is giving them against the directory it is started in. Everything the daemon derives from
/// them travels: the endpoints it binds, the roots it hands a worker it starts, and the endpoint
/// identity a worker signs and this daemon later compares. All of that has to name the same
/// directories as the ones this test derives from its own absolute root.
#[cfg(unix)]
fn start_daemon_with(program: &std::path::Path, host: &teardown::Tree, relative: bool) -> Daemon {
    let logs = host.root().join("daemon.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&logs)
        .expect("opens the daemon's log");
    let (runtime_dir, state_dir) = if relative {
        (std::path::PathBuf::from("r"), std::path::PathBuf::from("s"))
    } else {
        (host.root().join("r"), host.root().join("s"))
    };
    let daemon = std::process::Command::new(program)
        .arg("--runtime-dir")
        .arg(runtime_dir)
        .arg("--state-dir")
        .arg(state_dir)
        // This test creates no sessions, and a worker that cannot be found is refused rather than
        // started.
        .arg("--worker")
        .arg(host.root().join("no-such-worker"))
        // Its device keys belong to this run: they go in this environment's own secrets directory
        // and leave with the temporary host, rather than into the person's credential store.
        .arg("--secret-store")
        .arg("file")
        // Never this test's own directory: a process that holds a directory open keeps it from
        // being unmounted or removed.
        .current_dir(host.root())
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone().expect("duplicates the log"))
        .stderr(log)
        .spawn()
        .map(|child| Daemon {
            child: Some(child),
            tree: host.holder(),
        })
        .expect("starts the daemon");
    runs_where_this_test_put_it(&daemon, host);
    daemon
}

/// Asserts that the daemon this test started runs where this test put it.
///
/// Read from the process table, because what is being checked is what the operating system
/// actually gave the process: a launch that quietly inherited a directory looks exactly like one
/// that was given the right one until the kernel is asked.
#[cfg(unix)]
fn runs_where_this_test_put_it(daemon: &Daemon, host: &kr_ipc::testing::TempHost) {
    let child = daemon
        .child
        .as_ref()
        .expect("the daemon this test has just started");
    let expected = std::fs::canonicalize(host.root()).expect("this test's own directory exists");
    let workspace = workspace_root();
    assert!(
        !expected.starts_with(&workspace),
        "this test's directories are not inside the workspace: {}",
        expected.display()
    );
    let actual = working_directory_of(child.id());
    assert_eq!(
        std::fs::canonicalize(&actual).unwrap_or(actual),
        expected,
        "the daemon runs in the directory this test configured"
    );
}

/// Returns the working directory the operating system gave a running process.
///
/// Linux and macOS answer that for another process, and a refusal to answer fails here. So does a
/// platform this suite knows no way to ask, because a comparison that could not be made is not one
/// that passed.
#[cfg(unix)]
fn working_directory_of(pid: u32) -> std::path::PathBuf {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_else(|error| {
            panic!("the working directory of process {pid} could not be read: {error}")
        })
    }
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/usr/sbin/lsof")
            .args(["-a", "-d", "cwd", "-p", &pid.to_string(), "-Fn"])
            .output()
            .unwrap_or_else(|error| panic!("the process table could not be read: {error}"));
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix('n').map(std::path::PathBuf::from))
            .unwrap_or_else(|| {
                panic!("the process table named no working directory for process {pid}")
            })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        panic!(
            "this suite knows no way to ask this platform for the working directory of process \
             {pid}, so the check that the daemon runs where this test put it cannot run here"
        )
    }
}

/// Returns the workspace this test was built from.
#[cfg(unix)]
fn workspace_root() -> std::path::PathBuf {
    let mut root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // `<workspace>/crates/<crate>`.
    root.pop();
    root.pop();
    std::fs::canonicalize(&root).unwrap_or(root)
}

/// How long a freshly started daemon is given to answer.
///
/// A daemon coming up opens its journals, reads its secrets and binds both of its endpoints, and on
/// a heavily loaded machine that has taken over half a minute.
/// What the wait below asserts is that the daemon comes up at all, so its bound is generous: a run
/// that reaches it is saying the daemon never answered, not that the machine was busy.
#[cfg(unix)]
const DAEMON_START_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

/// Waits for a daemon to answer on its control endpoint.
///
/// A liveness wait, not a measurement. The poll is fast so a daemon that is up is used at once, the
/// deadline is [`DAEMON_START_DEADLINE`], and the message says how long it actually waited.
#[cfg(unix)]
async fn wait_for_daemon(endpoint: &kr_ipc::paths::Endpoint) {
    let started = std::time::Instant::now();
    loop {
        let remaining = DAEMON_START_DEADLINE.saturating_sub(started.elapsed());
        assert!(
            !remaining.is_zero(),
            "the daemon did not answer on {} in {:.1?}",
            endpoint.as_text(),
            started.elapsed()
        );
        // Bounded by what is left of the deadline. The handshake has no timeout of its own, so a
        // daemon that binds its endpoint and then stops answering would hold this wait open for
        // ever rather than reaching the check above.
        if let Ok(Ok(_answered)) = tokio::time::timeout(
            remaining,
            LocalClient::connect(endpoint, LocalClientKind::Cli, build()),
        )
        .await
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A daemon given relative directories names the same places as one given absolute ones.
///
/// It is started in a directory of its own with `--runtime-dir r --state-dir s`. This test knows
/// only the absolute root, and derives the endpoint, the environment identity and the registry
/// from it. If the daemon resolved those names anywhere but where it was started, it would bind a
/// different socket and this test would never reach it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_given_relative_directories_binds_the_endpoints_this_test_derives() {
    // A tree that is kept, rather than removed from under it, where a daemon this test started
    // cannot be established as ended.
    let host = teardown::Tree::create();
    let environment = host.environment();
    let environment_id = host.environment_id();
    let program = host.root().join("kr-controller");
    // Started once here, where nothing is timed, so the operating system's check of a new
    // executable is not paid inside the wait for the daemon.
    kr_ipc::testing::place_and_start_once(
        std::path::Path::new(env!("CARGO_BIN_EXE_kr-controller")),
        &program,
        &["--version"],
    );
    let endpoint = environment.controller_endpoint().expect("an endpoint");

    let mut daemon = start_daemon_with(&program, &host, true);
    wait_for_daemon(&endpoint).await;
    let mut control = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects to the daemon this test started");
    let info: kr_protocol::hostinfo::HostInfoResult = typed(
        &control
            .request(Method::HostInfo, &())
            .await
            .expect("the call reaches the daemon")
            .expect("host.info succeeds"),
    );
    assert_eq!(
        info.environment_id, environment_id,
        "the daemon opened this test's own environment"
    );
    // And the directories it reports are the absolute ones this test knows, not the two words it
    // was given. Compared as directories rather than as text: a temporary root reached through a
    // symbolic link is one directory under two names, and what is under test is which directory
    // the daemon resolved to.
    let environments: kr_protocol::hostinfo::EnvironmentListResult = typed(
        &control
            .request(Method::EnvironmentList, &())
            .await
            .expect("the call reaches the daemon")
            .expect("environment.list succeeds"),
    );
    let listed = environments
        .environments
        .first()
        .expect("the daemon lists the environment it owns");
    let same = |reported: &str, derived: &std::path::Path| {
        let reported = std::path::PathBuf::from(reported);
        assert!(reported.is_absolute(), "{} is absolute", reported.display());
        assert_eq!(
            std::fs::canonicalize(&reported).expect("the daemon's directory exists"),
            std::fs::canonicalize(derived).expect("this test's directory exists"),
            "{} and {} are one directory",
            reported.display(),
            derived.display()
        );
    };
    same(&listed.runtime_directory, environment.runtime_dir());
    same(&listed.state_directory, environment.state_dir());

    drop(control);
    daemon
        .stop()
        .unwrap_or_else(|error| panic!("the daemon ends: {error}"));
    keys_are_this_test_s(
        &environment,
        environment_id,
        &host.root().join("daemon.log"),
    );
}

/// What a transfer mutation that has passed the daemon's own check meets once it is inside the
/// service: the admission it arrived under lapses in the place the service takes its own lock and
/// opens its own transaction, which the daemon's check cannot cover.
#[derive(Clone, Copy, Debug)]
enum Lapse {
    /// This host comes to owe a fence it could not raise.
    AFence,
    /// The authority the mutation arrived under is withdrawn.
    TheRegistration,
}

impl Lapse {
    /// Brings the lapse about, returning what has to be undone when the test ends.
    async fn happens(self, host: &Host) -> Option<rusqlite::Connection> {
        match self {
            Self::AFence => {
                Some(fence_support::owe_a_fence(&host.controller, &host.temp.environment()).await)
            }
            Self::TheRegistration => {
                host.controller
                    .revoke_authority()
                    .await
                    .expect("the authority is withdrawn");
                None
            }
        }
    }
}

/// Sends one mutation, stops it where it has passed the daemon's own check and not yet entered the
/// service, lets `lapse` happen there, lets the mutation go on, and returns the answer it got.
async fn mutated_through_a_lapse(
    host: &Host,
    control: &mut LocalClient,
    lapse: Lapse,
    method: Method,
    params: &(impl serde::Serialize + Sync),
) -> (std::result::Result<ParamsValue, ProtocolError>, ActionId) {
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let (arrived, release) = host.controller.transfer().pause_after_the_outer_check();
    let (answer, registry) = tokio::join!(
        control.mutate(
            method,
            action_id,
            ActionTarget::environment(host.environment_id),
            params
        ),
        async {
            tokio::task::spawn_blocking(move || {
                arrived.recv_timeout(std::time::Duration::from_secs(30))
            })
            .await
            .expect("the waiting thread finishes")
            .expect("the mutation reaches the place it is stopped at");
            let registry = lapse.happens(host).await;
            release.send(()).expect("the mutation goes on");
            registry
        }
    );
    if let Some(registry) = registry {
        fence_support::clear_the_fault(&registry);
    }
    (answer.expect("the call reaches the daemon"), action_id)
}

/// KR-REQ-09.09, 09.12 and 26.16: the transfer service asks the admission again where it begins a
/// new effect, under its own lock, so a mutation whose admission lapses after the daemon's check and
/// before the service's lock writes nothing. A draft is the effect here: neither a fence this host
/// comes to owe nor a registration withdrawn in that interval lets it be created, and the refusal
/// is not kept as the action's answer.
/// KR-REQ-02.08, the part that is about current state: the service decides again, under its own
/// lock and from what the host holds then, whether the admission a mutation carries still stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_whose_admission_lapses_before_the_services_lock_is_not_created() {
    for lapse in [Lapse::AFence, Lapse::TheRegistration] {
        let host = host().await;
        let mut control = client(&host).await;
        let params = DraftCreateParams {
            environment_id: host.environment_id,
            device_id: Nullable::null(),
            session_id: Nullable::null(),
            application_instance_id: Nullable::null(),
            text: "admitted, then lapsed".to_owned(),
        };
        let (answer, _action) =
            mutated_through_a_lapse(&host, &mut control, lapse, Method::DraftCreate, &params).await;
        let refusal = failure(answer);
        assert_eq!(
            refusal.code,
            ErrorCode::PermissionDenied,
            "{lapse:?}: {refusal:?}"
        );
        // The draft was not written, and nothing was kept for the action: the journal holds no
        // draft and no retained answer, so the same action under an admission that stands is a
        // first admission.
        let journal = rusqlite::Connection::open(kr_transfer::staging::StagingArea::store_path(
            &host.temp.environment(),
        ))
        .expect("opens the transfer journal");
        let held = |table: &str| -> i64 {
            journal
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .expect("counts the rows")
        };
        assert_eq!(held("drafts"), 0, "{lapse:?}: no draft was written");
        assert_eq!(
            held("actions"),
            0,
            "{lapse:?}: nothing was kept for the action"
        );
        drop(journal);
        host.stop().await;
    }
}

/// KR-REQ-09.09, 09.12 and 26.16: the same for the first write of an upload, which is a file in the
/// staging area: a mutation whose admission lapses between the daemon's check and the service's lock
/// reserves nothing and leaves no staged file. The control: the same upload under an admission that
/// stands is reserved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_whose_admission_lapses_before_the_services_lock_reserves_nothing() {
    for lapse in [Lapse::AFence, Lapse::TheRegistration] {
        let host = host().await;
        let mut control = client(&host).await;
        let bytes = pattern(64);
        let (answer, _action) = mutated_through_a_lapse(
            &host,
            &mut control,
            lapse,
            Method::UploadBegin,
            &begin_params(&host, &bytes, "notes.bin"),
        )
        .await;
        let refusal = failure(answer);
        assert_eq!(
            refusal.code,
            ErrorCode::PermissionDenied,
            "{lapse:?}: {refusal:?}"
        );
        let service = host.controller.transfer().service();
        assert_eq!(
            service.staged_byte_len().expect("reads the staged total"),
            0,
            "{lapse:?}: nothing is reserved"
        );
        host.stop().await;
    }

    // The control: nothing lapses, and the upload is reserved.
    let host = host().await;
    let mut control = client(&host).await;
    let bytes = pattern(64);
    let begun = control
        .mutate(
            Method::UploadBegin,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &begin_params(&host, &bytes, "notes.bin"),
        )
        .await
        .expect("the call reaches the daemon")
        .expect("an upload under an admission that stands is reserved");
    let begun: UploadBeginResult = typed(&begun);
    assert_eq!(
        host.controller
            .transfer()
            .service()
            .staged_byte_len()
            .expect("reads the staged total"),
        begun.staged_byte_len.get()
    );
    host.stop().await;
}

/// A second connection to the transfer store, for a case that puts a fault in it.
fn beside_the_store(host: &Host) -> rusqlite::Connection {
    let store = kr_transfer::staging::StagingArea::store_path(&host.temp.environment());
    let connection = rusqlite::Connection::open(store).expect("opens the transfer store");
    connection
        .busy_timeout(std::time::Duration::from_secs(10))
        .expect("waits for the daemon's own writes");
    connection
}

/// KR-REQ-09.09: a transfer action whose record of actions cannot be read is told that what became
/// of it is not known, and not a transient word, which says nothing took effect: a repeat of an
/// action that ran cannot be told from a first action when the record cannot be read. Once the
/// record can be read the action is performed once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transfer_action_whose_record_cannot_be_read_is_told_the_outcome_is_unknown() {
    let host = host().await;
    let mut control = client(&host).await;
    let action = ActionId::new(kr_ipc::new_uuid());
    let params = begin_params(&host, &pattern(64), "kept.bin");
    let store = beside_the_store(&host);
    store
        .execute_batch("ALTER TABLE actions RENAME TO actions_aside;")
        .expect("the records cannot be read");
    let told = failure(
        control
            .mutate(
                Method::UploadBegin,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    store
        .execute_batch("ALTER TABLE actions_aside RENAME TO actions;")
        .expect("the records can be read again");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");

    let first = control
        .mutate(
            Method::UploadBegin,
            action,
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect("upload.begin is performed once the record can be read");

    // A result the store reads and cannot decode is the same: the action was performed, and what it
    // came to is not known.
    let kept: Vec<u8> = store
        .query_row(
            "SELECT result FROM actions WHERE method = 'upload.begin'",
            [],
            |row| row.get(0),
        )
        .expect("the action's result");
    store
        .execute("UPDATE actions SET result = x'ff'", [])
        .expect("the result cannot be decoded");
    let undecoded = failure(
        control
            .mutate(
                Method::UploadBegin,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    store
        .execute("UPDATE actions SET result = ?1", [&kept])
        .expect("the result can be decoded again");
    assert_eq!(undecoded.code, ErrorCode::OutcomeUnknown, "{undecoded:?}");
    let again = control
        .mutate(
            Method::UploadBegin,
            action,
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the repeat is answered once the result can be decoded");
    assert_eq!(again, first, "the action was performed once");
    host.stop().await;
}

/// KR-REQ-09.09: the same where the service looks again for the record, after the door found none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transfer_action_whose_record_cannot_be_read_by_the_service_is_told_the_outcome_is_unknown()
 {
    let host = host().await;
    let mut control = client(&host).await;
    let environment_id = host.environment_id;
    let params = begin_params(&host, &pattern(64), "kept.bin");
    let store = beside_the_store(&host);

    let (arrived, go) = host.controller.pause_retained_lookup();
    let sending = tokio::spawn(async move {
        control
            .mutate(
                Method::UploadBegin,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &params,
            )
            .await
    });
    arrived.await.expect("the mutation has looked for a record");
    store
        .execute_batch("ALTER TABLE actions RENAME TO actions_aside;")
        .expect("the records cannot be read");
    let _ = go.send(());
    let told = sending.await.expect("the mutation ran");
    store
        .execute_batch("ALTER TABLE actions_aside RENAME TO actions;")
        .expect("the records can be read again");
    let told = failure(told.expect("the call reaches the daemon"));
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    host.stop().await;
}

/// KR-REQ-09.09, KR-REQ-14.12: an exact repeat of an unfinished finish that arrives on a new
/// connection, with no usable window, and whose claim cannot be read when the host asks whether it
/// is open, is told that what became of the action is not known. Its claim is open, so the
/// publication may have run or may yet be finished; the window refusal is the host's word that
/// nothing was done, and a later read that finds the record readable again does not make it true.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_whose_open_claim_cannot_be_read_is_told_the_outcome_is_unknown() {
    let host = host().await;
    let mut control = client(&host).await;
    let mut chunks = channel(&host).await;
    let bytes = pattern(4096);
    let (transfer_id, finish) =
        upload_ready_to_finish(&host, &mut control, &mut chunks, &bytes, "unread.bin").await;
    leave_a_publication_unrecorded(&host, transfer_id, &bytes, "unread.bin", &finish);
    let store = beside_the_store(&host);

    drop(control);
    let mut resumed = client(&host).await;
    let (looked, go) = host.controller.pause_retained_lookup();
    let (asked, read_again) = host
        .controller
        .transfer()
        .pause_after_the_claim_is_asked_about();
    let repeated = finish.clone();
    let repeating = tokio::spawn(async move { resumed.repeat(&repeated).await });

    // The door finds the claim open. The record cannot be read when the repeat then asks whether
    // the claim is open, and can be read again when it looks for the record a second time.
    looked.await.expect("the repeat has looked for an answer");
    store
        .execute_batch("ALTER TABLE actions RENAME TO actions_aside;")
        .expect("the claim cannot be read");
    let _ = go.send(());
    tokio::task::spawn_blocking(move || asked.recv_timeout(std::time::Duration::from_secs(30)))
        .await
        .expect("the waiting thread finishes")
        .expect("the repeat has asked whether its claim is open");
    store
        .execute_batch("ALTER TABLE actions_aside RENAME TO actions;")
        .expect("the claim can be read again");
    read_again.send(()).expect("the repeat goes on");
    let told = failure(
        repeating
            .await
            .expect("the repeat ran")
            .expect("the call reaches the daemon"),
    );
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");

    // The claim is still open: once it can be read, the same repeat settles the publication.
    let mut again = client(&host).await;
    let settled: UploadFinishResult = typed(
        &again
            .repeat(&finish)
            .await
            .expect("the call reaches the daemon")
            .expect("the repeat settles the publication"),
    );
    assert_eq!(settled.handle.transfer_id, transfer_id);
    host.stop().await;
}

/// KR-REQ-09.09: a transfer action that was carried out, and whose record cannot be written or read
/// back after it, is told that what became of it is not known. An upload that is begun has reserved
/// its bytes and kept its receipt in one commit; a transient word would say nothing took effect.
/// The action is performed once: asked again, it is answered with the record it kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transfer_action_carried_out_whose_record_cannot_be_written_is_told_the_outcome_is_unknown()
 {
    let host = host().await;
    let mut control = client(&host).await;
    let action = ActionId::new(kr_ipc::new_uuid());
    let params = begin_params(&host, &pattern(64), "kept.bin");
    let store = beside_the_store(&host);
    // The commit that begins the upload keeps its receipt. The write after it, which covers the
    // actions that keep none of their own, meets that receipt and cannot be written.
    store
        .execute_batch(
            "CREATE TRIGGER the_record_cannot_be_written_twice BEFORE INSERT ON actions
             WHEN EXISTS (SELECT 1 FROM actions
                           WHERE actor_id = NEW.actor_id AND action_id = NEW.action_id)
             BEGIN SELECT RAISE(ABORT, 'the record cannot be written'); END;",
        )
        .expect("the second write of a record fails");
    let told = failure(
        control
            .mutate(
                Method::UploadBegin,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    store
        .execute_batch("DROP TRIGGER the_record_cannot_be_written_twice;")
        .expect("the record can be written again");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");

    let begun: UploadBeginResult = typed(
        &control
            .mutate(
                Method::UploadBegin,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the repeat is answered with the record the action kept"),
    );
    assert_eq!(
        host.controller
            .transfer()
            .service()
            .staged_byte_len()
            .expect("reads the staged total"),
        begun.staged_byte_len.get(),
        "the upload was begun once"
    );
    host.stop().await;
}

/// KR-REQ-09.09: a transfer action the service refused, whose refusal cannot be recorded, is not
/// told as the store's transient word. The refusal may be a word about what another copy of the
/// action did, and nothing can vouch for it when no record can be read, so the caller is told that
/// what became of the action is not known. The refusal was not kept, so the same action asked
/// again once the store can be written is decided again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transfer_refusal_that_cannot_be_recorded_is_told_the_outcome_is_unknown() {
    let host = host().await;
    let mut control = client(&host).await;
    let action = ActionId::new(kr_ipc::new_uuid());
    let params = begin_params(&host, &pattern(64), "big.bin");
    host.controller
        .transfer()
        .service()
        .set_limits(kr_transfer::Limits {
            max_file_len: 8,
            ..kr_transfer::Limits::default()
        })
        .expect("writes the limits");
    // The service refuses the file for its size before it writes anything, and the record of that
    // refusal is the first write of the action.
    let store = beside_the_store(&host);
    store
        .execute_batch(
            "CREATE TRIGGER no_record_can_be_written BEFORE INSERT ON actions
             BEGIN SELECT RAISE(ABORT, 'the record cannot be written'); END;",
        )
        .expect("no record of an action can be written");
    let told = failure(
        control
            .mutate(
                Method::UploadBegin,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    store
        .execute_batch("DROP TRIGGER no_record_can_be_written;")
        .expect("records can be written again");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");

    let again = failure(
        control
            .mutate(
                Method::UploadBegin,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(
        again.code,
        ErrorCode::QuotaExceeded,
        "the refusal was not kept, so it is decided again: {again:?}"
    );
    host.stop().await;
}

/// A copy of a refused upload whose first copy's record is put aside, stopped where it has passed
/// the daemon's own check. Another copy's record is back by the time the copy's own refusal is to
/// be written, `unwritable` says whether a record can be written then, and the host owes a fence.
/// Returns what the copy is told.
async fn a_copy_that_finds_a_record_where_it_records_its_refusal(
    unwritable: bool,
) -> ProtocolError {
    let host = host().await;
    let mut control = client(&host).await;
    host.controller
        .transfer()
        .service()
        .set_limits(kr_transfer::Limits {
            max_file_len: 8,
            ..kr_transfer::Limits::default()
        })
        .expect("writes the limits");
    let mutation = control
        .compose(
            Method::UploadBegin,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &begin_params(&host, &pattern(64), "big.bin"),
        )
        .await
        .expect("the mutation is composed");

    // The first copy is refused for the size of its file, and the refusal is recorded. Its record
    // is then put aside, so that the copy under test finds none at the door and meets it only
    // when its own refusal is recorded.
    let recorded = failure(
        control
            .repeat(&mutation)
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(recorded.code, ErrorCode::QuotaExceeded, "{recorded:?}");
    let store = beside_the_store(&host);
    store
        .execute_batch("CREATE TABLE actions_aside AS SELECT * FROM actions; DELETE FROM actions;")
        .expect("the record is put aside");

    let (arrived, release) = host.controller.transfer().pause_after_the_outer_check();
    let (answer, registry) = tokio::join!(control.repeat(&mutation), async {
        tokio::task::spawn_blocking(move || {
            arrived.recv_timeout(std::time::Duration::from_secs(30))
        })
        .await
        .expect("the waiting thread finishes")
        .expect("the copy reaches the place it is stopped at");
        store
            .execute_batch("INSERT INTO actions SELECT * FROM actions_aside;")
            .expect("the other copy's record is back");
        if unwritable {
            store
                .execute_batch(
                    "CREATE TRIGGER no_record_can_be_written BEFORE INSERT ON actions
                     BEGIN SELECT RAISE(ABORT, 'the record cannot be written'); END;",
                )
                .expect("no record can be written");
        }
        let registry = Lapse::AFence.happens(&host).await;
        release.send(()).expect("the copy goes on");
        registry
    });
    if let Some(registry) = registry {
        fence_support::clear_the_fault(&registry);
    }
    let told = failure(answer.expect("the call reaches the daemon"));
    host.stop().await;
    told
}

/// KR-REQ-09.09: a refusal that cannot be recorded, and that finds the record another copy of the
/// action left, gives that record back only under the check any retained answer is owed. A host
/// that comes to owe a fence after the copy passed its own check does not disclose a result under
/// authority that has gone: the caller at this machine is told that what became of the action is not
/// shown, and not the refusal of the authority, which is a definite word and says the action did
/// not happen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_found_when_a_refusal_cannot_be_recorded_is_not_given_while_a_fence_is_owed() {
    let told = a_copy_that_finds_a_record_where_it_records_its_refusal(true).await;
    assert_eq!(
        told.code,
        ErrorCode::OutcomeUnknown,
        "the record is not given while a fence is owed: {told:?}"
    );
}

/// KR-REQ-09.09: the same for the record another copy left when the copy's own refusal is recorded
/// without a fault. The write meets the other copy's row, and the answer is that row, given under
/// the same check and told as not shown while a fence is owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_another_copy_left_is_not_given_while_a_fence_is_owed() {
    let told = a_copy_that_finds_a_record_where_it_records_its_refusal(false).await;
    assert_eq!(
        told.code,
        ErrorCode::OutcomeUnknown,
        "the record is not given while a fence is owed: {told:?}"
    );
}

/// KR-REQ-09.09: a refusal that a check of the request alone decided, before anything was done, is
/// told as itself when the host cannot record it. Every exact copy of the request fails the same
/// check whatever another copy did, so the host knows nothing ran, and the caller is not told the
/// outcome is unknown. Asked again once a record can be written, the request is refused the same
/// way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_the_request_alone_decided_is_told_as_itself_though_it_cannot_be_recorded() {
    let host = host().await;
    let mut control = client(&host).await;
    let action = ActionId::new(kr_ipc::new_uuid());
    let mut params = begin_params(&host, &pattern(64), "kept.bin");
    params.declared_media_type = String::new();
    let store = beside_the_store(&host);
    store
        .execute_batch(
            "CREATE TRIGGER no_record_can_be_written BEFORE INSERT ON actions
             BEGIN SELECT RAISE(ABORT, 'the record cannot be written'); END;",
        )
        .expect("no record of an action can be written");
    let told = failure(
        control
            .mutate(
                Method::UploadBegin,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    store
        .execute_batch("DROP TRIGGER no_record_can_be_written;")
        .expect("records can be written again");
    assert_eq!(told.code, ErrorCode::InvalidArgument, "{told:?}");

    let again = failure(
        control
            .mutate(
                Method::UploadBegin,
                action,
                ActionTarget::environment(host.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(again.code, ErrorCode::InvalidArgument, "{again:?}");
    host.stop().await;
}

/// KR-REQ-09.09: a copy of a transfer action that arrives on another connection before the first
/// attempt has reached the transfer service is told that the attempt has not finished, and not
/// refused for a window that connection never issued. The first attempt goes on to carry the action
/// out, so a definite refusal would be taken for the host's word that nothing was done. A first
/// action under the same window, which no attempt holds, is refused as ever, and once the first
/// attempt has ended the copy is given what it recorded.
///
/// The first attempt is stopped after the daemon has admitted it and before the transfer service is
/// asked, and the case lets it go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_arrives_before_the_first_attempt_has_reached_the_service_is_told_the_outcome_is_unknown()
 {
    let host = host().await;
    let mut first = client(&host).await;
    let bytes = pattern(64);
    let params = begin_params(&host, &bytes, "held.bin");
    let original = first
        .compose(
            Method::UploadBegin,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the mutation is composed");
    let (arrived, go) = host.controller.pause_before_a_door_effect();
    let running = {
        let original = original.clone();
        tokio::spawn(async move { first.repeat(&original).await })
    };
    arrived
        .await
        .expect("the first attempt has been admitted and has not reached the service");

    let mut second = client(&host).await;
    let told = failure(
        second
            .repeat(&original)
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");

    // A first action under a window this connection never issued, which no attempt holds, is
    // refused for its window as it always was.
    let mut third = client(&host).await;
    let fresh = third
        .compose(
            Method::UploadBegin,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &begin_params(&host, &bytes, "fresh.bin"),
        )
        .await
        .expect("the mutation is composed");
    let refused = failure(
        second
            .repeat(&fresh)
            .await
            .expect("the call reaches the daemon"),
    );
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");

    // The first attempt goes on and begins the upload once; the copy, asked again, is given the
    // record the attempt left.
    go.send(()).expect("the first attempt is waiting");
    let begun = running
        .await
        .expect("the first attempt ran")
        .expect("the call reaches the daemon")
        .expect("upload.begin succeeds");
    let given = second
        .repeat(&original)
        .await
        .expect("the call reaches the daemon")
        .expect("the copy is given the record");
    assert_eq!(given, begun, "the action was carried out once");
    host.stop().await;
}

/// KR-REQ-09.09: a copy of a transfer action that its window refuses, and that found another arrival
/// which may carry the action out, is told what the host holds when that arrival ends having done
/// nothing. The arrival was the first attempt, refused at the last admission before its effect, so
/// the action never ran and no claim was written: the copy is refused for its window as a first
/// action would be, and not told that the outcome is not known.
///
/// The first attempt is stopped after the daemon has admitted it, and the copy after it has looked
/// for a claim and found none while the first attempt held the action. The host then owes a fence,
/// which refuses the first attempt where it is asked, and the case lets both go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_is_refused_for_its_window_when_the_attempt_it_found_is_refused_before_any_effect() {
    let host = host().await;
    let mut first = client(&host).await;
    let bytes = pattern(64);
    let params = begin_params(&host, &bytes, "held.bin");
    let original = first
        .compose(
            Method::UploadBegin,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the mutation is composed");
    let (arrived, let_it_go_on) = host.controller.pause_before_a_door_effect();
    let (looked, let_the_copy_go_on) = host.controller.pause_after_a_copy_looked_for_a_claim();
    let running = {
        let original = original.clone();
        tokio::spawn(async move { first.repeat(&original).await })
    };
    arrived
        .await
        .expect("the first attempt has been admitted and has not reached the service");

    let mut second = client(&host).await;
    let copy = tokio::spawn(async move { second.repeat(&original).await });
    looked
        .await
        .expect("the copy has looked for a claim and found none");

    host.controller.hold_fence(true);
    let_it_go_on.send(()).expect("the first attempt is waiting");
    let refused = failure(
        running
            .await
            .expect("the first attempt ran")
            .expect("the call reaches the daemon"),
    );
    host.controller.hold_fence(false);
    assert_eq!(
        refused.code,
        ErrorCode::PermissionDenied,
        "the first attempt is refused where its admission is asked: {refused:?}"
    );

    let_the_copy_go_on.send(()).expect("the copy is waiting");
    let told = failure(
        copy.await
            .expect("the copy ran")
            .expect("the call reaches the daemon"),
    );
    assert_eq!(
        told.code,
        ErrorCode::PermissionDenied,
        "nothing ran, so the copy is refused for its window: {told:?}"
    );
    host.stop().await;
}

/// KR-REQ-09.09: a copy of a transfer action that its window refuses, and that found no claim while
/// another arrival may carry the action out, is given the record that arrival left when it has
/// ended by the time the copy asks again. The first attempt carried the action out and settled its
/// claim after the copy looked for it, so the copy reads the claim once more, and is neither told
/// that the outcome is not known nor refused for its window.
///
/// The copy is stopped after it has looked for a claim and found none, and the first attempt runs
/// to its end before the case lets the copy go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_found_no_claim_is_given_the_record_the_first_attempt_left_meanwhile() {
    let host = host().await;
    let mut first = client(&host).await;
    let bytes = pattern(64);
    let params = begin_params(&host, &bytes, "held.bin");
    let original = first
        .compose(
            Method::UploadBegin,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the mutation is composed");
    let (arrived, let_it_go_on) = host.controller.pause_before_a_door_effect();
    let (looked, let_the_copy_go_on) = host.controller.pause_after_a_copy_looked_for_a_claim();
    let running = {
        let original = original.clone();
        tokio::spawn(async move { first.repeat(&original).await })
    };
    arrived
        .await
        .expect("the first attempt has been admitted and has not reached the service");

    let mut second = client(&host).await;
    let copy = tokio::spawn(async move { second.repeat(&original).await });
    looked
        .await
        .expect("the copy has looked for a claim and found none");

    let_it_go_on.send(()).expect("the first attempt is waiting");
    let begun = running
        .await
        .expect("the first attempt ran")
        .expect("the call reaches the daemon")
        .expect("upload.begin succeeds");
    let_the_copy_go_on.send(()).expect("the copy is waiting");
    let given = copy
        .await
        .expect("the copy ran")
        .expect("the call reaches the daemon")
        .expect("the copy is given the record the first attempt left");
    assert_eq!(given, begun, "the action was carried out once");
    host.stop().await;
}

/// What lands after a copy of a transfer action has looked for a claim and before it is told.
#[derive(Clone, Copy)]
enum AtThePause {
    /// This host comes to owe a fence it could not raise.
    AFence,
    /// Another device's authority is revoked: the copy's connection stands with no fence owed and
    /// its registration is stamped with the revision of the revocation.
    AnotherDevicesRevocation,
}

impl AtThePause {
    /// Brings it about.
    async fn lands(self, host: &Host) {
        match self {
            Self::AFence => host.controller.hold_fence(true),
            Self::AnotherDevicesRevocation => {
                restamp_support::another_devices_authority_is_revoked(
                    &host.controller,
                    host.environment_id,
                )
                .await;
            }
        }
    }
}

/// KR-REQ-09.09: the record a copy of a transfer action is given, read after it found no claim, is
/// told under the strict check at the door. A fence this host comes to owe after the copy looked and
/// before it is told keeps the record from the caller, who is told that what became of the action is
/// not shown; the action stands, and the same copy asked again once the fence is let go is given the
/// record. The control is `a_copy_that_found_no_claim_is_given_the_record_the_first_attempt_left_meanwhile`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_a_copy_is_given_after_it_found_no_claim_is_not_shown_when_a_fence_lands_at_the_pause()
 {
    the_record_a_copy_is_given_at_the_pause(AtThePause::AFence).await;
}

/// KR-REQ-09.09: the same copy and record, with another device's revocation landing at the pause in
/// place of a fence. The copy's connection stands and no fence is owed, so only the revision the copy
/// was admitted under has changed: a first answer is told, and a copy is not shown (a fence withholds
/// a result whichever it is, so this is the case that tells the two apart). The same copy asked
/// again on that connection is admitted under the new revision and given the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_a_copy_is_given_after_it_found_no_claim_is_not_shown_when_another_devices_authority_is_revoked_at_the_pause()
 {
    the_record_a_copy_is_given_at_the_pause(AtThePause::AnotherDevicesRevocation).await;
}

/// The case of the two above: a copy that found no claim, while the first attempt goes on and
/// leaves its record, with `landing` happening before the copy is told.
async fn the_record_a_copy_is_given_at_the_pause(landing: AtThePause) {
    let host = host().await;
    let mut first = client(&host).await;
    let bytes = pattern(64);
    let params = begin_params(&host, &bytes, "held.bin");
    let original = first
        .compose(
            Method::UploadBegin,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the mutation is composed");
    let (arrived, let_it_go_on) = host.controller.pause_before_a_door_effect();
    let (looked, let_the_copy_go_on) = host.controller.pause_after_a_copy_looked_for_a_claim();
    let running = {
        let original = original.clone();
        tokio::spawn(async move { first.repeat(&original).await })
    };
    arrived
        .await
        .expect("the first attempt has been admitted and has not reached the service");

    let mut second = client(&host).await;
    let copy_original = original.clone();
    let copy = tokio::spawn(async move {
        let told = second.repeat(&copy_original).await;
        (second, told)
    });
    looked
        .await
        .expect("the copy has looked for a claim and found none");

    let_it_go_on.send(()).expect("the first attempt is waiting");
    let begun = running
        .await
        .expect("the first attempt ran")
        .expect("the call reaches the daemon")
        .expect("upload.begin succeeds");
    landing.lands(&host).await;
    let_the_copy_go_on.send(()).expect("the copy is waiting");
    let (mut second, told) = copy.await.expect("the copy ran");
    let told = failure(told.expect("the call reaches the daemon"));
    host.controller.hold_fence(false);
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    assert!(
        told.message.contains("may have been carried out"),
        "the record is not shown: {told:?}"
    );

    let given = second
        .repeat(&original)
        .await
        .expect("the call reaches the daemon")
        .expect("the copy asked again is given the record");
    assert_eq!(given, begun, "the action was carried out once");
    host.stop().await;
}

/// KR-REQ-09.09: a copy of a transfer action that finds the first attempt still carrying the action
/// out is told that the attempt has not finished, a record of that attempt's claim, under the strict
/// check at the door. A fence this host comes to owe after the copy looked for a claim and before it
/// is told gives the caller the word that what became of the action is not shown, in place of the
/// host's own account of the attempt; the first attempt goes on and carries the action out once.
/// The control is
/// `a_copy_that_arrives_before_the_first_attempt_has_reached_the_service_is_told_the_outcome_is_unknown`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_attempt_a_copy_finds_still_running_is_not_shown_when_a_fence_lands_at_the_pause() {
    the_attempt_a_copy_finds_still_running_at_the_pause(AtThePause::AFence).await;
}

/// KR-REQ-09.09: the same copy and attempt, with another device's revocation landing at the pause in
/// place of a fence. The connection stands and no fence is owed, so the host's account of the
/// attempt, which is a record of its claim, is withheld by the revision the copy was admitted under
/// alone, and the word it is told is the one that says what became of the action is not shown. The
/// host's own account says the attempt has not finished: the text is what tells the two apart,
/// since both are `OUTCOME_UNKNOWN`. The revocation also moves the revision the first attempt itself
/// was admitted under, so its service refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_attempt_a_copy_finds_still_running_is_not_shown_when_another_devices_authority_is_revoked_at_the_pause()
 {
    the_attempt_a_copy_finds_still_running_at_the_pause(AtThePause::AnotherDevicesRevocation).await;
}

/// The case of the two above: a copy that finds the first attempt still carrying the action out,
/// with `landing` happening before the copy is told.
async fn the_attempt_a_copy_finds_still_running_at_the_pause(landing: AtThePause) {
    let host = host().await;
    let mut first = client(&host).await;
    let bytes = pattern(64);
    let params = begin_params(&host, &bytes, "held.bin");
    let original = first
        .compose(
            Method::UploadBegin,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the mutation is composed");
    let (arrived, let_it_go_on) = host.controller.pause_before_a_door_effect();
    let (looked, let_the_copy_go_on) = host.controller.pause_after_a_copy_looked_for_a_claim();
    let running = {
        let original = original.clone();
        tokio::spawn(async move { first.repeat(&original).await })
    };
    arrived
        .await
        .expect("the first attempt has been admitted and has not reached the service");

    let mut second = client(&host).await;
    let copy = tokio::spawn(async move {
        let told = second.repeat(&original).await;
        (second, told)
    });
    looked
        .await
        .expect("the copy has looked for a claim and found none");

    landing.lands(&host).await;
    let_the_copy_go_on.send(()).expect("the copy is waiting");
    let (mut second, told) = copy.await.expect("the copy ran");
    let told = failure(told.expect("the call reaches the daemon"));
    host.controller.hold_fence(false);
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    assert!(
        told.message.contains("may have been carried out"),
        "the host's account of the attempt is not shown: {told:?}"
    );
    assert!(
        !told.message.contains("has not finished"),
        "the host's account of the attempt is not shown: {told:?}"
    );

    let_it_go_on.send(()).expect("the first attempt is waiting");
    let first = running
        .await
        .expect("the first attempt ran")
        .expect("the call reaches the daemon");
    match landing {
        AtThePause::AFence => {
            first.expect("upload.begin succeeds");
        }
        AtThePause::AnotherDevicesRevocation => {
            // The revocation moved the revision the first attempt was admitted under, so the
            // service refuses it.
            let refused = failure(first);
            assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
            // The connection the copy was told on stands and no fence is owed: a new action on it
            // is admitted under the revision now in force and begins the upload.
            second
                .mutate(
                    Method::UploadBegin,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(host.environment_id),
                    &params,
                )
                .await
                .expect("the call reaches the daemon")
                .expect("a new action on the connection that stood is answered");
        }
    }
    host.stop().await;
}
