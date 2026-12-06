//! A transfer of control asked of a host that is not on the network because its route to its
//! services is closed.
//!
//! A transfer needs an owner device's confirmation, and a host that is not on the network has none
//! to ask. What it says depends on why: a closed route says so, and says what the configuration
//! selects of a network; an open host that selects none keeps its own sentence.

use std::sync::Arc;

use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::ids::SessionId;
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, Uuid};
use kr_transport::clock::ManualClock;

use super::a_transfer_left_unanswered::{owner_share, transfer_request};
use super::a_transfer_whose_giver_keeps_control::paired_with_all_keys;
use super::a_voice_grant_on_the_floor::paired;
use super::authority_changes::AuthorityCaller;
use super::the_fence_at_every_effect::{admitted, carried};
use super::{Clocks, Controller, WallClock};
use crate::service::net::platform_proxy::{MacOsSettings, PlatformSettings, Raw, Reading};

/// The proxy settings of a machine, scripted as the plain data a real store gives.
struct Machine(Raw);

impl PlatformSettings for Machine {
    fn read(&self) -> Reading {
        Reading::Read(self.0.clone())
    }
}

/// A Mac with a proxy auto-configuration script set, which this host does not run.
pub(super) fn a_script() -> Raw {
    Raw::MacOs(MacOsSettings {
        pac_enable: Some(1),
        ..MacOsSettings::default()
    })
}

/// A Mac that names no proxy.
pub(super) fn no_proxy() -> Raw {
    Raw::MacOs(MacOsSettings::default())
}

/// A host that follows its machine's proxy settings, reads `machine`, and starts over `document`.
pub(super) async fn started_following(
    machine: Raw,
    document: ConfigurationDocument,
) -> (kr_ipc::testing::TempHost, Arc<Controller>) {
    let temp = kr_ipc::testing::TempHost::create();
    let path = kr_worker::config::document_path(&temp.environment());
    std::fs::create_dir_all(path.parent().expect("the state directory")).expect("created");
    kr_ipc::paths::write_owner_only_file(
        &path,
        kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
    )
    .expect("the document");
    let controller: Arc<Controller> = crate::testing::with_platform_settings(
        Arc::new(Machine(machine)),
        Controller::start_on_clocks(
            super::a_floor_owed_its_record::setup(&temp),
            Clocks {
                continuous: Arc::new(ManualClock::new()),
                wall: WallClock::system(),
            },
        ),
    )
    .await
    .expect("the daemon starts");
    (temp, controller)
}

/// The refusal a transfer of control meets on a host that follows its machine's proxy settings,
/// reads `machine`, and selects the network when `network` is true.
async fn refusal_of_a_transfer(machine: Raw, network: bool) -> String {
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    document.network.platform_proxy = Nullable::some(true);
    if network {
        document.network.enabled = Nullable::some(true);
    }
    let (temp, controller) = started_following(machine, document).await;
    assert!(
        controller.network_guard().is_none(),
        "the host is not on the network"
    );

    let (connection_id, actor_id) = admitted(&controller).await;
    let session_id = SessionId::new(Uuid::from_bytes([0xa0; 16]));
    let giver = paired(&controller, 1, None).device_id;
    let taker = paired_with_all_keys(&controller);
    let share = owner_share(&controller, session_id, giver);
    let mutation = transfer_request(&temp, session_id, share.grant_id, taker);
    controller
        .authority_change(
            &actor_id,
            AuthorityCaller::Owner,
            &mutation,
            Method::GrantTransfer,
            carried(&controller, connection_id),
        )
        .await
        .into_answer_for_test()
        .expect_err("a host that is not on the network has no owner device to ask")
        .to_protocol_error()
        .message
}

/// KR-REQ-10.02: a transfer asked of a host whose route is closed is refused with the reason of the
/// closure, and with a word on the configuration when that selects no network either; a host that
/// is open and selects no network keeps its own sentence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transfer_on_a_closed_route_is_refused_for_the_closure() {
    let clause = "this host's daemon started with its route to services closed (a proxy \
                  auto-configuration script is set in this Mac's network settings, which this \
                  host does not run), so it sends nothing to a service until it starts again \
                  with a setting it can use; `kr doctor` says how";
    let own = "this transfer needs an owner device's confirmation, and this host is not on the \
               network, so it has none to ask";

    assert_eq!(
        refusal_of_a_transfer(a_script(), true).await,
        format!("{own}: {clause}"),
        "closed, with the network selected"
    );
    assert_eq!(
        refusal_of_a_transfer(a_script(), false).await,
        format!("{own}: {clause}; this host's configuration selects no network either"),
        "closed, with no network selected"
    );
    assert_eq!(
        refusal_of_a_transfer(no_proxy(), false).await,
        format!("{own}; select a network and restart it"),
        "open, with no network selected"
    );
}
