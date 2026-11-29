//! The one answer a Windows process keeps of whether the system names a socket's peer.
//!
//! A worker's ready report, the bind of a gateway's socket and the route a launch is judged by all
//! read that one answer. This case changes the process's temporary folder, so it is the only case
//! in its program: another case in it would meet the change.
#![cfg(windows)]
#![expect(
    unsafe_code,
    reason = "setting the process's temporary folder is an unsafe call in this edition, and the \
              case is the only one running in its program"
)]

use kr_protocol::worker::GatewayPeerCheck;
use kr_worker::peer_check::PeerCheck;
use kr_worker::windows::uds::{self, Listener};

/// The report a worker states, the bind of a gateway's socket and the route a launch is judged by
/// read one answer, and no reader runs a probe of its own.
///
/// The count of probes that ran stays at one after the first read, whichever reader it was. Then
/// the temporary folder, which a probe makes its folder in, is pointed where no folder can be made:
/// a probe run now would find that, so the same answers after the change are the kept one and not a
/// new probe's, which the control probe below shows it would have found.
#[tokio::test]
async fn a_report_and_an_establish_share_one_probe() {
    assert_eq!(uds::probe_runs(), 0, "nothing has asked yet");

    // The worker's report: the start of the check, and what the report states of it.
    assert_eq!(
        PeerCheck::start().report().await,
        Some(GatewayPeerCheck::Passed)
    );
    assert_eq!(uds::probe_runs(), 1, "the report ran the one probe");

    // The bind of a gateway's socket, in a folder of the case's own.
    let folder = std::env::temp_dir().join(format!("kr-c-{}", kr_ipc::new_uuid()));
    kr_ipc::paths::create_private_directory(&folder).expect("a private directory is made");
    let (listener, _made) = Listener::bind(&folder.join("p.sock")).expect("a socket binds");
    drop(listener);
    // The route a launch is judged by.
    uds::gateway_socket_names_its_peers().expect("the kept answer is the build's");
    assert_eq!(
        uds::probe_runs(),
        1,
        "the bind and the route read the kept answer"
    );

    // The conditions change. A probe made now makes its folder below the temporary folder.
    let nowhere = folder.join("no-such-folder").join("below");
    // SAFETY: this case is the only one in its program and no other thread reads the environment
    // while it changes: the runtime's own threads do not.
    unsafe { std::env::set_var("TMP", &nowhere) };
    assert_eq!(
        std::env::temp_dir(),
        nowhere,
        "the temporary folder is where the case put it"
    );

    assert_eq!(
        PeerCheck::start().report().await,
        Some(GatewayPeerCheck::Passed),
        "a later report is the kept answer"
    );
    uds::gateway_socket_names_its_peers().expect("a later route is the kept answer");
    assert_eq!(uds::probe_runs(), 1, "no later read ran a probe");

    // The control: a probe made now does find the change.
    assert_eq!(
        uds::a_fresh_probe_for_a_case(),
        GatewayPeerCheck::ProbeNotMade,
        "a probe run under these conditions could not make its folder"
    );
    assert_eq!(uds::probe_runs(), 2, "the control is the one new probe");
    let _ = std::fs::remove_dir_all(&folder);
}
