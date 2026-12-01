//! The voice service of a host whose route to its services is closed.
//!
//! A host whose configuration names a voice broker, or a provider of the owner's own key, that its
//! closed route leaves unreached says so and says why; a host that names none keeps the sentence
//! of a host with no voice service.

use kr_protocol::hostinfo::configuration::{ConfigurationDocument, OwnVoiceProvider};
use kr_protocol::ids::{DeviceId, SessionId};
use kr_protocol::scalars::{CanonicalSet, Nullable, Uuid};
use kr_protocol::voice::{
    VoiceGrantParams, VoicePrepareParams, VoicePrepareProvider, VoicePrepareResult,
    VoiceStartParams,
};

use super::Controller;
use super::a_transfer_on_a_closed_route::{a_script, no_proxy, started_following};
use super::a_voice_grant_on_the_floor::paired;

/// What a device is told when the host has no voice service, and what it is told while the
/// closed route leaves the one the configuration names unreached.
const NO_SERVICE: &str = "this host has no voice service configured. A provider credential of \
                          your own, or the agent already running in the session, both still work.";
const UNREACHED: &str = "this host's voice service is not reached, because this host's route to \
                         its services is closed (a proxy auto-configuration script is set in \
                         this Mac's network settings, which this host does not run), so it \
                         starts no call until it starts again with a setting it can use. The \
                         agent already running in the session still works.";

/// A paired device with a standing voice grant on `controller`, and the preparation of a call
/// under it.
async fn a_device_and_its_preparation(
    controller: &Controller,
) -> (DeviceId, SessionId, VoicePrepareResult) {
    let device = paired(controller, 1, None).device_id;
    let session_id = SessionId::new(Uuid::from_bytes([0xa0; 16]));
    let coordinator = controller.voice().coordinator();
    coordinator
        .grant(
            &VoiceGrantParams {
                device_id: device,
                session_ids: [session_id].into_iter().collect(),
                actions: Nullable::null(),
            },
            controller.policy().authority_revision(),
            kr_ipc::now_ms().get(),
            &kr_voice::Unbounded,
        )
        .await
        .expect("a standing voice grant");
    let prepared = coordinator
        .prepare(
            device,
            &VoicePrepareParams {
                session_ids: [session_id].into_iter().collect(),
                selected: CanonicalSet::new(),
            },
        )
        .await
        .expect("a preparation");
    (device, session_id, prepared)
}

/// What the preparation and the start of a managed call say to a device with a voice grant, on a
/// closed host over `document`.
async fn what_a_closed_host_says_of_its_voice_service(
    document: ConfigurationDocument,
) -> (String, String, String) {
    let (_temp, controller) = started_following(a_script(), document).await;
    let (device, session_id, prepared) = a_device_and_its_preparation(&controller).await;
    let coordinator = controller.voice().coordinator();
    let started = coordinator
        .start(
            device,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            &VoiceStartParams {
                session_ids: [session_id].into_iter().collect(),
                offer_sdp: "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n".to_owned(),
                duration_seconds: 600,
                reasoning_budget_minor: Nullable::null(),
                prepared: prepared.prepared,
                expected_rate_version: Nullable::null(),
            },
            controller.policy().authority_revision(),
            kr_ipc::now_ms().get(),
            &kr_voice::Unbounded,
        )
        .await
        .expect_err("a host with no voice service starts no managed call");
    let VoicePrepareProvider::Unavailable { message } = prepared.provider else {
        panic!("a host with no voice service offers no provider");
    };
    (
        message,
        started.to_string(),
        controller.voice().broker_origin().to_owned(),
    )
}

/// KR-REQ-10.02: a voice broker that the document names and a closed route leaves unreached is
/// refused with the reason of the closure, and the host names none to a device; with no broker
/// named, the host says what a host with no voice service says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_broker_a_closed_route_leaves_unreached_is_refused_for_the_closure() {
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    document.network.platform_proxy = Nullable::some(true);
    document.voice.broker_origin = Nullable::some("https://broker.example".to_owned());
    let (prepared, started, advertised) =
        what_a_closed_host_says_of_its_voice_service(document).await;
    let capitalised = format!("T{}", &UNREACHED[1..]);
    assert_eq!(prepared, capitalised, "the preparation says why");
    assert_eq!(started, UNREACHED, "the start says why");
    assert_eq!(advertised, "", "the host names no broker to a device");

    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    document.network.platform_proxy = Nullable::some(true);
    let (prepared, started, _) = what_a_closed_host_says_of_its_voice_service(document).await;
    assert_eq!(
        prepared,
        format!("T{}", &NO_SERVICE[1..]),
        "no broker is named"
    );
    assert_eq!(started, NO_SERVICE, "no broker is named");
}

/// KR-REQ-10.02: a provider of the owner's own key that the document names is not attached while
/// the route is closed, since nothing may reach it around the proxy the machine requires: the
/// host says the reason of the closure, as for a broker. The same document over an open route
/// attaches the provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_own_key_provider_a_closed_route_leaves_unreached_is_refused_for_the_closure() {
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    document.network.platform_proxy = Nullable::some(true);
    document.own_voice.provider = Nullable::some(OwnVoiceProvider::OpenaiLive);
    let (prepared, started, _) =
        what_a_closed_host_says_of_its_voice_service(document.clone()).await;
    assert_eq!(
        prepared,
        format!("T{}", &UNREACHED[1..]),
        "the preparation says why"
    );
    assert_eq!(started, UNREACHED, "the start says why");

    // The control: a machine that names no proxy leaves the route open, and the provider the
    // document names is attached, so the preparation does not say that no service is configured.
    let (_temp, controller) = started_following(no_proxy(), document).await;
    let (_, _, prepared) = a_device_and_its_preparation(&controller).await;
    match prepared.provider {
        VoicePrepareProvider::Unavailable { message } => assert!(
            !message.contains("no voice service configured") && !message.contains("not reached"),
            "an open route attaches the provider: {message}"
        ),
        VoicePrepareProvider::OwnKey { .. } => {}
        other => panic!("an own-key provider was not offered: {other:?}"),
    }
}
