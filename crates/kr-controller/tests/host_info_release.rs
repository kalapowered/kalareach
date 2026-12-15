//! The release that a host says it is, in its answer to `host.info`.
//!
//! A device compares that release with its own, so that it can say that a failure comes from a
//! difference of levels where data proves it. A host that leaves the member out says nothing that a
//! device can use, and a device reads an absent member as unknown: every release that carries this
//! member has to state its version. The test starts a real daemon and reads the answer the way a
//! client does.

mod net_support;

use kr_protocol::hello::PACKAGE_VERSION;
use kr_protocol::hostinfo::HostInfoResult;
use kr_protocol::method::Method;
use net_support::Host;

/// The answer carries the version of the package the daemon was built from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_answer_to_host_info_carries_the_release_the_host_was_built_from() {
    let host = Host::start_unowned().await;
    let mut client = host.client().await;
    let answer = client
        .request(Method::HostInfo, &())
        .await
        .expect("the call reaches the daemon")
        .expect("host.info is served");
    let info: HostInfoResult = answer.to_typed().expect("an answer that a client reads");
    assert_eq!(
        info.package_version,
        Some(PACKAGE_VERSION),
        "the answer says which release the host is"
    );
    host.stop().await;
}
