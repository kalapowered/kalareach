//! A build of the companion with the `testing` seams reads no production release matrix, and a
//! build without them reads it.
//!
//! The daemon's rule: a build that is not a release holds no pinned keys, so it never gates its own
//! admissions by a version no tier of the production matrix lists. The crate is its own
//! dev-dependency with `testing` on, so every test build of it, and every build with all targets,
//! has the feature and this case runs in the plain suite. No test build can have the feature off,
//! so the choice for a build without it is read through the function that makes it.
#![cfg(feature = "testing")]

use std::sync::Arc;

use companion_tauri::device::{Parts, pins_for};
use kr_client::pairing::clock::DeviceClock;
use kr_client::services::matrix::PRODUCTION_FIRST_REVISION;
use kr_crypto::store::{MemoryStore, SecretStore};
use kr_protocol::pairing::DeviceName;

/// KR-REQ-17.46: the parts this application makes for itself name no keys to verify a release
/// matrix by when the build has the `testing` seams, so the device reads none; a build without
/// them names the production keys and their first revision.
#[test]
fn a_testing_build_reads_no_production_matrix() {
    let parts = Parts::platform(
        Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
        DeviceName::new("a test computer").expect("a name"),
        DeviceClock::current().expect("a clock"),
    )
    .expect("the application's own parts");

    let managed = parts
        .managed
        .expect("the application asks the managed service");
    assert!(
        managed.pins.is_none(),
        "a build with the testing seams holds the production keys"
    );

    assert!(
        pins_for(true).is_none(),
        "a build with the testing seams holds the production keys"
    );
    assert_eq!(
        pins_for(false).map(|pins| pins.first_revision()),
        Some(PRODUCTION_FIRST_REVISION),
        "a build without the testing seams does not name the production keys"
    );
}
