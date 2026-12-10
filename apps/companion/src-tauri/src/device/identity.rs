//! This computer's identity as it pairs with hosts.
//!
//! Section 10 asks a companion and a host on one computer to hold separate identities, so the
//! companion keeps its keys in a store named for it: the application's one secure store
//! (`companion_platform::secrets`), which is the platform's own (the Keychain, the Credential
//! Manager, the Secret Service, Keystore-protected files on Android), or the documented directory
//! on a Linux desktop that has none. The daemon's store is `KalaReach`; this one is
//! `companion_platform::secrets::STORE_NAME`.

use std::sync::Arc;

use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::{SecretStore, load_device_keys, store_device_keys};
use kr_protocol::pairing::{DeviceName, DevicePlatform};

use crate::error::{CommandError, Result};

/// The scope this computer's keys, and its attempt budget's key, are stored under.
pub const SCOPE: &str = companion_platform::secrets::DEVICE_SCOPE;

/// What this computer declares when it pairs, and the store its secrets live in.
pub struct DeviceIdentity {
    /// This computer's keys, created once per installation.
    pub keys: DeviceKeys,
    /// The name it offers a host.
    pub name: DeviceName,
    /// Its platform.
    pub platform: DevicePlatform,
    /// The store its secrets live in.
    pub secrets: Arc<dyn SecretStore>,
}

impl std::fmt::Debug for DeviceIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeviceIdentity")
            .field("endpoint_id", self.keys.transport.public())
            .field("name", &self.name)
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

impl DeviceIdentity {
    /// This computer's identity from `secrets`, with keys created the first time, offering `name`
    /// to a host ([`this_computer`] makes it).
    ///
    /// # Errors
    ///
    /// Returns a local failure when the store cannot be read or written.
    pub fn in_store(secrets: Arc<dyn SecretStore>, name: DeviceName) -> Result<Self> {
        let stored = load_device_keys(&*secrets, SCOPE).map_err(|error| {
            CommandError::local_failure(format!("this computer's keys could not be read: {error}"))
        })?;
        let keys = match stored {
            Some(keys) => keys,
            None => {
                let keys = DeviceKeys::generate().map_err(|error| {
                    CommandError::local_failure(format!("keys could not be made: {error}"))
                })?;
                store_device_keys(&*secrets, SCOPE, &keys).map_err(|error| {
                    CommandError::local_failure(format!(
                        "this computer's keys could not be kept: {error}"
                    ))
                })?;
                keys
            }
        };
        Ok(Self {
            keys,
            name,
            platform: this_platform(),
            secrets,
        })
    }
}

/// The name this device offers a host. A computer offers its host name; a phone's system gives an
/// application the same host name on every phone, so a phone offers what its own system says of
/// it (`companion_platform::device_name`). The question of a phone is answered by its native half,
/// and waits for it: the call is made from a thread that may wait.
pub fn this_computer<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> DeviceName {
    companion_platform::device_name::offered(
        this_platform(),
        &companion_platform::device_name::ask(app),
        sysinfo::System::host_name().as_deref(),
    )
}

/// The platform this build runs on.
const fn this_platform() -> DevicePlatform {
    if cfg!(target_os = "macos") {
        DevicePlatform::Macos
    } else if cfg!(target_os = "windows") {
        DevicePlatform::Windows
    } else if cfg!(target_os = "ios") {
        DevicePlatform::Ios
    } else if cfg!(target_os = "android") {
        DevicePlatform::Android
    } else {
        DevicePlatform::Linux
    }
}
