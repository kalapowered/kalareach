//! The daemon's three calls about an offered file, and the connection of their own that carries
//! them.
//!
//! What is proved here is the worker's side of the wire: a call is refused on every connection
//! that is not the offer connection, the offer connection carries the three calls and
//! nothing else, and a worker that does not offer files answers each call as one it does not
//! serve. The daemon's side is the daemon's own suite.

use std::sync::Arc;
use std::time::Duration;

use kr_ipc::client::BoundLink;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::envelope::{ControlFrame, Outcome};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    AuthorityRevision, BuildId, ControllerGeneration, EnvironmentId, OfferId, RequestId,
    SessionEpoch, SessionId,
};
use kr_protocol::local::ControllerConnectionRole;
use kr_protocol::offer::{
    OfferCloseReason, OfferCloseRequest, OfferConfirmRequest, OfferSourceRequest,
};
use kr_protocol::scalars::Uuid;
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_protocol::worker::{AuthorityRevisionNotice, RevisionReach};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{LATER_CONNECTION_HOLDS_AUTHORITY, ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

/// How long an answer may take.
const LIVENESS: Duration = Duration::from_secs(30);

struct Host {
    _service: Arc<WorkerService>,
    _runtime: Arc<SessionRuntime>,
    session_id: SessionId,
    endpoint: kr_ipc::paths::Endpoint,
    controller: Arc<ControllerIdentity>,
    boot: kr_protocol::identity::BootIdentity,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// A headless session whose root shell sleeps, and its worker serving the local endpoint.
async fn host() -> Host {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id: EnvironmentId = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process,
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    let store =
        kr_crypto::store::open_store_in(&environment.secrets_dir()).expect("a secret store");
    let controller = Arc::new(
        ControllerIdentity::initialise(store.store.as_ref(), environment_id)
            .expect("a controller identity"),
    );
    let journal_path = environment.journal_database(session_id);
    if let Some(parent) = journal_path.parent() {
        std::fs::create_dir_all(parent).expect("the journal directory");
    }
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script("exec sleep 300"),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(journal_path.clone()),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    let endpoint = environment
        .worker_endpoint(DisplayNumber::new(1))
        .expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let service = Arc::new(
        WorkerService::new(
            Arc::clone(&runtime),
            identity,
            endpoint.clone(),
            ServiceBinding {
                environment_id,
                boot_identity: boot.clone(),
                controller_public_key: *controller.public_key(),
                controller_generation: ControllerGeneration::new(1),
                journal_path: Some(journal_path),
                build_id: build(),
            },
        )
        .expect("a worker service"),
    );
    tokio::spawn(Arc::clone(&service).serve(listener));
    Host {
        _temp: temp,
        _service: service,
        _runtime: runtime,
        session_id,
        endpoint,
        controller,
        boot,
    }
}

/// Runs one whole operation of a case under `LIVENESS`, so a worker that stops answering at any
/// step of it ends the case at that limit and not at the runner's.
async fn within<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(LIVENESS, work).await.expect(what)
}

/// A connection of the daemon's, declared for `role` and speaking for generation one.
async fn daemon(host: &Host, role: ControllerConnectionRole) -> BoundLink {
    within(
        "the daemon's connection to the worker is made in time",
        async {
            let mut client = BoundLink::connect(&host.endpoint, build())
                .await
                .expect("connects");
            client
                .send(&ControlFrame::ControllerRole(role))
                .await
                .expect("declares the role");
            match client.recv().await.expect("the worker answers") {
                ControlFrame::ControllerRole(declared) => assert_eq!(declared, role),
                other => panic!("the worker answered {other:?}"),
            }
            let identity = Arc::clone(&host.controller);
            let boot = host.boot.clone();
            client
                .present_generation(move |nonce| {
                    identity
                        .generation_token(ControllerGeneration::new(1), &boot, nonce)
                        .map_err(kr_ipc::IpcError::from)
                })
                .await
                .expect("the worker accepts the generation");
            client
        },
    )
    .await
}

/// The three calls, each with the request identifier that its answer must carry.
fn the_three_calls(host: &Host, first_id: u64) -> [(&'static str, ControlFrame); 3] {
    let offer_id = OfferId::new(Uuid::from_bytes([7; 16]));
    [
        (
            "offer.source",
            ControlFrame::OfferSource(OfferSourceRequest {
                request_id: RequestId::new(first_id),
                offer_id,
                session_id: host.session_id,
            }),
        ),
        (
            "offer.confirm",
            ControlFrame::OfferConfirm(OfferConfirmRequest {
                request_id: RequestId::new(first_id + 1),
                offer_id,
            }),
        ),
        (
            "offer.close",
            ControlFrame::OfferClose(OfferCloseRequest {
                request_id: RequestId::new(first_id + 2),
                offer_id,
                reason: OfferCloseReason::Acknowledged,
            }),
        ),
    ]
}

/// Writes one frame and returns the refusal that answers it: the request identifier it names, the
/// code and the words.
async fn refusal(link: &mut BoundLink, frame: ControlFrame) -> (RequestId, ErrorCode, String) {
    within("the worker answers in time", async {
        link.send(&frame).await.expect("writes the frame");
        loop {
            match link.recv().await.expect("the worker answers") {
                ControlFrame::Response(response) => match response.outcome {
                    Outcome::Error(error) => {
                        return (response.request_id, error.code, error.message);
                    }
                    other => panic!("the worker answered {other:?}"),
                },
                ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
                // An attention connection's worker states its privacy fence before anything else.
                ControlFrame::AttentionBarrier(_) => {}
                other => panic!("the worker answered {other:?}"),
            }
        }
    })
    .await
}

/// A call is served on the offer connection alone: on every other connection it is refused with
/// the identifier of the request it answers. The authority connection and the proxy refuse it by
/// name; the attention, descriptions and checks connections refuse it with the sentence of their
/// own role, which says what the connection carries.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_offer_call_is_refused_on_every_connection_that_is_not_the_offer_connection() {
    let host = host().await;
    for role in [
        ControllerConnectionRole::Authority,
        ControllerConnectionRole::Proxy,
        ControllerConnectionRole::Attention,
        ControllerConnectionRole::Descriptions,
        ControllerConnectionRole::Checks,
    ] {
        let mut link = daemon(&host, role).await;
        for (index, (name, frame)) in the_three_calls(&host, 10).into_iter().enumerate() {
            let (id, code, words) = refusal(&mut link, frame).await;
            assert_eq!(id, RequestId::new(10 + index as u64), "{role:?} {name}");
            assert_eq!(code, ErrorCode::PermissionDenied, "{role:?} {name}");
            assert!(
                words.starts_with(name) || words.contains("carries"),
                "{role:?} {name}: {words}"
            );
        }
    }
}

/// The offer connection takes the three calls and nothing else; each call is answered, by name, as
/// one this worker does not serve, and the connection stays usable after a refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_offer_connection_refuses_each_call_by_name_and_everything_else_as_not_its_business() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Offer).await;
    for (name, frame) in the_three_calls(&host, 20) {
        let id = match &frame {
            ControlFrame::OfferSource(request) => request.request_id,
            ControlFrame::OfferConfirm(request) => request.request_id,
            ControlFrame::OfferClose(request) => request.request_id,
            other => panic!("{other:?}"),
        };
        let (answered, code, words) = refusal(&mut link, frame).await;
        assert_eq!(answered, id, "{name}");
        assert_eq!(code, ErrorCode::UnsupportedCapability, "{name}");
        assert!(words.starts_with(name), "{name}: {words}");
    }
    // Nothing else is served on it, and the refusal names the request it answers.
    let (id, code, _) = refusal(
        &mut link,
        ControlFrame::Request(kr_protocol::envelope::Request {
            request_id: RequestId::new(30),
            method: kr_protocol::method::Method::SessionRead.into(),
            method_version: kr_protocol::method::MethodVersion::V1,
            params: kr_protocol::envelope::ParamsValue::from_typed(
                &kr_protocol::session::SessionReadParams {
                    session_id: host.session_id,
                },
            )
            .expect("encodes"),
        }),
    )
    .await;
    assert_eq!(id, RequestId::new(30));
    assert_eq!(code, ErrorCode::PermissionDenied);
}

/// The reach a worker gives a caller is the reach its frame said, held to a paired device that names
/// itself: a frame that says the link form alone never reaches a file item, one that says nothing
/// reaches none (the frame of a daemon built before files were offered), and a caller that is no
/// named paired device reaches none whatever the frame says.
#[test]
fn a_caller_is_given_only_the_reach_its_frame_said_and_only_when_it_is_a_named_device() {
    use kr_protocol::actor::{ActorEnvelope, ActorIngress};
    use kr_protocol::ids::{ActorId, ConnectionId, DeviceId};
    use kr_protocol::question::ItemReach;
    use kr_protocol::scalars::{CanonicalSet, Nullable};
    use kr_worker::service::Caller;

    let envelope = |ingress: ActorIngress, device: bool| ActorEnvelope {
        actor_id: ActorId::new("device:test").expect("a principal"),
        ingress,
        device_id: if device {
            Nullable::some(DeviceId::new(Uuid::from_bytes([2; 16])))
        } else {
            Nullable::null()
        },
        grant_id: Nullable::null(),
        grant_revision: Nullable::null(),
        controller_generation: ControllerGeneration::new(1),
        connection_id: ConnectionId::new(Uuid::from_bytes([3; 16])),
    };
    let said = |link: bool, file: bool| ItemReach { link, file };
    let reached = |ingress: ActorIngress, device: bool, said: ItemReach| {
        Caller::forwarded(&envelope(ingress, device), &CanonicalSet::new())
            .reading_items(said)
            .item_reach
    };
    let paired = ActorIngress::PairedDevice;
    // A frame that says nothing: the frame of an older daemon.
    assert_eq!(reached(paired, true, ItemReach::NONE), ItemReach::NONE);
    // The link form alone: a file item is never reached.
    assert_eq!(reached(paired, true, said(true, false)), said(true, false));
    // The file form alone, and both.
    assert_eq!(reached(paired, true, said(false, true)), said(false, true));
    assert_eq!(reached(paired, true, said(true, true)), said(true, true));
    // A paired device that does not name itself, and a local caller, reach nothing.
    assert_eq!(reached(paired, false, said(true, true)), ItemReach::NONE);
    assert_eq!(
        reached(ActorIngress::LocalIpc, true, said(true, true)),
        ItemReach::NONE
    );
}

/// Writes one call to a connection that a newer one replaced, and returns how the worker ended it:
/// `None` when the connection is closed, or the refusal that answered it, with the request number
/// it carries. A frame that is a response of any other kind, or a frame that is no response, is
/// a failure of the case.
async fn fenced_or_closed(
    link: &mut BoundLink,
    frame: ControlFrame,
) -> Option<(RequestId, ProtocolError)> {
    within("the replaced connection answers or ends", async {
        if link.send(&frame).await.is_err() {
            return None;
        }
        loop {
            match link.recv().await {
                Ok(ControlFrame::Response(response)) => match response.outcome {
                    Outcome::Error(error) => return Some((response.request_id, error)),
                    Outcome::Ok(_) => panic!("the replaced connection was served"),
                },
                Ok(ControlFrame::Notification(_) | ControlFrame::Event(_)) => {}
                Ok(other) => panic!("the replaced connection answered {other:?}"),
                Err(_) => return None,
            }
        }
    })
    .await
}

/// A newer offer connection replaces the one before it, whose next call is refused as one that
/// no longer holds the authority (or whose connection ends), and the authority connection is not
/// displaced: a statement that only it may make still passes the check of its binding.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_newer_offer_connection_replaces_the_one_before_it_and_displaces_no_other() {
    let host = host().await;
    let mut authority = daemon(&host, ControllerConnectionRole::Authority).await;
    let mut older = daemon(&host, ControllerConnectionRole::Offer).await;
    let mut newer = daemon(&host, ControllerConnectionRole::Offer).await;
    let call = |id: u64| the_three_calls(&host, id)[0].1.clone();
    let (_, code, _) = refusal(&mut newer, call(40)).await;
    assert_eq!(
        code,
        ErrorCode::UnsupportedCapability,
        "the newer connection holds the role"
    );
    // The older one is fenced: its connection ends, or its call is refused with its own request
    // number as the call of a link that a later connection displaced.
    if let Some((id, error)) = fenced_or_closed(&mut older, call(41)).await {
        assert_eq!(id, RequestId::new(41));
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert!(error.link_fenced, "{error:?}");
        assert_eq!(error.message, LATER_CONNECTION_HOLDS_AUTHORITY);
    }
    // The authority connection still holds its binding: an announcement that only it may make
    // passes that check and is refused for the environment it names, not as a displaced link.
    let (_, code, words) = refusal(
        &mut authority,
        ControlFrame::AuthorityRevision(AuthorityRevisionNotice {
            environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
            revision: AuthorityRevision::new(2),
            reach: RevisionReach::Host,
            evidence_from: 0,
        }),
    )
    .await;
    assert_eq!(code, ErrorCode::PermissionDenied);
    assert_ne!(words, LATER_CONNECTION_HOLDS_AUTHORITY);
    assert!(words.contains("another environment"), "{words}");
}
