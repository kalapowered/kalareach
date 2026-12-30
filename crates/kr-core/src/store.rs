// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What stays between starts: small files in the app's folder, and secrets in the Keychain or the
//! Keystore. Nothing from a terminal goes into either.

use crate::account::Signed;
use crate::core::SecretStore;
use crate::trouble::Trouble;
use kr_net::iroh::SecretKey;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The app's own folder.
#[derive(Clone)]
pub(crate) struct Folder {
    at: PathBuf,
    /// What each file holds as it was last written here, by a hash of it: the same isn't written
    /// again, since each write is flushed to the disk, which costs battery.
    written: Arc<Mutex<HashMap<String, u64>>>,
    hashes: RandomState,
}

impl Folder {
    pub(crate) fn new(path: &str) -> Result<Folder, Trouble> {
        let folder = PathBuf::from(path);
        std::fs::create_dir_all(&folder)
            .map_err(|_| Trouble::here("KalaReach can't write to its folder."))?;
        Ok(Folder { at: folder, written: Arc::default(), hashes: RandomState::new() })
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.at.join(name)
    }

    /// Nothing when there is no file or it can't be read.
    pub(crate) fn read<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        serde_json::from_slice(&std::fs::read(self.path(name)).ok()?).ok()
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.path(name).exists()
    }

    /// Certainly not there. Anything that only hides the file doesn't count.
    pub(crate) fn lacks(&self, name: &str) -> bool {
        matches!(self.path(name).try_exists(), Ok(false))
    }

    /// The whole file or the old one, never half of one. Whoever writes a file writes it from one
    /// thread at a time.
    pub(crate) fn write(&self, name: &str, value: &impl Serialize) -> bool {
        let path = self.path(name);
        let new = path.with_extension("new");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(bytes) = serde_json::to_vec(value) else { return false };
        let hash = self.hashes.hash_one(&bytes);
        if self.hashes_written().get(name) == Some(&hash) && path.exists() {
            return true;
        }
        let written = std::fs::File::create(&new).and_then(|mut file| {
            file.write_all(&bytes)?;
            // On the disk before it takes the old file's place.
            file.sync_all()
        });
        let done = written.and_then(|()| std::fs::rename(&new, &path)).is_ok();
        if done {
            self.hashes_written().insert(name.to_owned(), hash);
        }
        done
    }

    fn hashes_written(&self) -> MutexGuard<'_, HashMap<String, u64>> {
        self.written.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn remove(&self, name: &str) {
        self.hashes_written().remove(name);
        let _ = std::fs::remove_file(self.path(name));
    }

    /// A new folder for one download, so that the file keeps its own name.
    pub(crate) fn fresh(&self, under: &str) -> std::io::Result<PathBuf> {
        let folder = self.path(under).join(random_name());
        std::fs::create_dir_all(&folder)?;
        Ok(folder)
    }
}

/// The last part of a path from another computer, safe to use as a file name here.
pub(crate) fn file_name(path: &str) -> String {
    let last = path.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut name: String = last.chars().filter(|c| !c.is_control()).collect();
    // A file system takes 255 bytes. The extension says what kind of file it is.
    if name.len() > 200 {
        let (stem, extension) = match name.rfind('.') {
            Some(at) if at > 0 && name.len() - at <= 16 => name.split_at(at),
            _ => (name.as_str(), ""),
        };
        let mut end = 200 - extension.len();
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        name = format!("{}{extension}", &stem[..end]);
    }
    match Path::new(&name).file_name() {
        Some(_) if name != "." && name != ".." => name,
        _ => "file".into(),
    }
}

/// Random bytes as hex: ids and keys that nobody can guess.
pub(crate) fn random_name() -> String {
    data_encoding::HEXLOWER.encode(&random::<16>())
}

pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    SystemRandom::new().fill(&mut bytes).expect("the system has random numbers");
    bytes
}

/// A machine as the notification extension needs to know it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct KeptMachine {
    pub id: String,
    pub name: String,
    /// The id of this phone's pairing with it, for the goodbye when the list of machines is lost.
    #[serde(default)]
    pub pairing: String,
    /// The keys that this machine may seal its pushes with, in base64, the newest first. It goes
    /// on with an older one until it has the new one.
    #[serde(default)]
    pub seals: Vec<String>,
}

impl KeptMachine {
    /// How many keys are kept.
    pub(crate) const SEALS: usize = 3;
}

/// Who this phone says it is, for an answer that is sent without the app being open.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct KeptPhone {
    pub name: String,
    pub system: String,
    pub version: String,
}

const KEY: &str = "key";
const MACHINES: &str = "machines";
const PHONE: &str = "phone";
const ACCOUNT: &str = "account";

#[derive(Clone)]
pub(crate) struct Secrets {
    keep: Arc<dyn SecretStore>,
    /// Changes to the list of machines read it first.
    changing: Arc<Mutex<()>>,
}

impl Secrets {
    pub(crate) fn new(keep: Arc<dyn SecretStore>) -> Secrets {
        Secrets { keep, changing: Arc::default() }
    }

    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, Trouble> {
        self.keep.load(name.into()).map_err(|unreadable| Trouble::here(unreadable.to_string()))
    }

    fn save(&self, name: &str, value: Vec<u8>) -> Result<(), Trouble> {
        if self.keep.save(name.into(), value) {
            Ok(())
        } else {
            Err(Trouble::here("This phone couldn't save KalaReach's key. Try again."))
        }
    }

    /// This phone's key. It is made on first use and only when there is certainly none: a new key
    /// would end every pairing.
    pub(crate) fn key(&self) -> Result<SecretKey, Trouble> {
        if let Some(key) = self.known_key()? {
            return Ok(key);
        }
        let key = random::<32>();
        self.save(KEY, key.to_vec())?;
        Ok(SecretKey::from_bytes(&key))
    }

    /// Forgets what an earlier install left here. Nothing is touched while it can't be read.
    pub(crate) fn forget(&self) -> Result<(), Trouble> {
        if self.load(KEY)?.is_some() {
            for name in [KEY, MACHINES, PHONE, ACCOUNT] {
                self.keep.delete(name.into());
            }
        }
        Ok(())
    }

    /// The key, without making one.
    pub(crate) fn known_key(&self) -> Result<Option<SecretKey>, Trouble> {
        match self.load(KEY)? {
            None => Ok(None),
            Some(bytes) => <[u8; 32]>::try_from(bytes.as_slice())
                .map(|bytes| Some(SecretKey::from_bytes(&bytes)))
                .map_err(|_| Trouble::here("KalaReach's key on this phone is damaged.")),
        }
    }

    pub(crate) fn machines(&self) -> Result<Vec<KeptMachine>, Trouble> {
        let bytes = self.load(MACHINES)?;
        Ok(bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default())
    }

    /// Changes the list and saves it if anything changed.
    pub(crate) fn change_machines(
        &self,
        change: impl FnOnce(&mut Vec<KeptMachine>),
    ) -> Result<(), Trouble> {
        let _one = self.changing.lock().unwrap_or_else(|p| p.into_inner());
        let old = self.machines()?;
        let mut new = old.clone();
        change(&mut new);
        if new != old {
            self.save(MACHINES, serde_json::to_vec(&new).expect("plain data"))?;
        }
        Ok(())
    }

    /// The sign-in, if there is one.
    pub(crate) fn account(&self) -> Result<Option<Signed>, Trouble> {
        Ok(self.load(ACCOUNT)?.and_then(|bytes| serde_json::from_slice(&bytes).ok()))
    }

    pub(crate) fn set_account(&self, signed: Option<&Signed>) -> Result<(), Trouble> {
        match signed {
            Some(signed) => self.save(ACCOUNT, serde_json::to_vec(signed).expect("plain data")),
            None => {
                self.keep.delete(ACCOUNT.into());
                Ok(())
            }
        }
    }

    pub(crate) fn phone(&self) -> Result<Option<KeptPhone>, Trouble> {
        Ok(self.load(PHONE)?.and_then(|bytes| serde_json::from_slice(&bytes).ok()))
    }

    pub(crate) fn set_phone(&self, phone: &KeptPhone) -> Result<(), Trouble> {
        if self.phone()?.as_ref() == Some(phone) {
            return Ok(());
        }
        self.save(PHONE, serde_json::to_vec(phone).expect("plain data"))
    }
}

// A file's number says whether it was written again, which Windows doesn't offer.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn a_file_is_written_only_when_it_changes() {
        let at = std::env::temp_dir().join(format!("kr-core-store-{}", std::process::id()));
        let folder = Folder::new(&at.to_string_lossy()).expect("a folder");
        // Each write puts a new file in the old one's place.
        let file = || std::fs::metadata(folder.path("a.json")).expect("there").ino();
        assert!(folder.write("a.json", &1));
        let first = file();
        assert!(folder.write("a.json", &1));
        assert_eq!(file(), first);
        assert!(folder.clone().write("a.json", &2));
        assert_eq!(folder.read::<u32>("a.json"), Some(2));
        folder.remove("a.json");
        assert!(folder.write("a.json", &2));
        assert_eq!(folder.read::<u32>("a.json"), Some(2));
        let _ = std::fs::remove_dir_all(at);
    }
}
