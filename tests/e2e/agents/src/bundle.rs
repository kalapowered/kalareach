//! The Codex package that the repository bundles with the product, and the check that a host
//! installed exactly that package.
//!
//! `bundled-plugins/targets/index.json` lists each bundled package with the digest of its manifest
//! and of every payload, and `bundled-plugins.lock` pins the manifest's digest and the release. The
//! package's files lie below `bundled-plugins/targets/packages/<publisher>/<name>/<version>`. A
//! [`Bundled`] is read from the index, found by the plugin's identifier and so by no literal
//! version, and refused unless the lock says the same release and manifest digest and the files in
//! the directory are the bytes the index lists. [`Bundled::same_bytes`] then compares a directory
//! that a host installed with it, byte for byte.

use std::path::{Path, PathBuf};

use kr_e2e_m1b::catalogue::{BundledLock, workspace};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::package::MANIFEST_FILE;

/// The identifier of the Codex package.
const CODEX: &str = "kalareach/codex";

/// A package the repository bundles: where its files are, its release, its manifest's digest and
/// the payloads its manifest lists.
#[derive(Clone, Debug)]
pub struct Bundled {
    directory: PathBuf,
    version: String,
    manifest_digest: String,
    /// Each payload's path below the directory, and the digest the index lists for it.
    payloads: Vec<(String, String)>,
}

impl Bundled {
    /// The bundled Codex package.
    ///
    /// # Panics
    ///
    /// Panics where the index does not list the package once, the lock names another release or
    /// another manifest digest than the index, or a file of the directory is not the bytes the
    /// index lists.
    #[must_use]
    pub fn codex() -> Self {
        let root = workspace().join("bundled-plugins");
        let path = root.join("targets/index.json");
        let index: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&path).unwrap_or_else(|why| panic!("{}: {why}", path.display())),
        )
        .unwrap_or_else(|why| panic!("{}: {why}", path.display()));
        let listed: Vec<&serde_json::Value> = index["entries"]
            .as_array()
            .unwrap_or_else(|| panic!("{} holds no entries", path.display()))
            .iter()
            .filter(|entry| entry["plugin_id"] == CODEX)
            .collect();
        let [entry] = listed[..] else {
            panic!(
                "the bundle's index lists {CODEX} {} times, and the check needs it once",
                listed.len()
            );
        };
        let text = |value: &serde_json::Value| {
            value
                .as_str()
                .unwrap_or_else(|| panic!("the bundle's index names {value}, which is no text"))
                .to_owned()
        };
        let (publisher, name) = (text(&entry["publisher_id"]), text(&entry["plugin_name"]));
        let version = text(&entry["version"]);
        let manifest_digest = text(&entry["manifest_digest"]);
        let lock = BundledLock::read(CODEX);
        assert_eq!(
            (lock.version.as_str(), lock.manifest_digest.as_str()),
            (version.as_str(), manifest_digest.as_str()),
            "the lock pins the release and the manifest digest the bundle's index lists"
        );
        let directory = root.join(format!("targets/packages/{publisher}/{name}/{version}"));
        let payloads: Vec<(String, String)> = entry["payloads"]
            .as_array()
            .unwrap_or_else(|| panic!("the bundle's index lists no payloads for {CODEX}"))
            .iter()
            .map(|payload| (text(&payload["path"]), text(&payload["digest"])))
            .collect();
        let bundled = Self {
            directory,
            version,
            manifest_digest,
            payloads,
        };
        for (path, digest) in
            std::iter::once((MANIFEST_FILE.to_owned(), bundled.manifest_digest.clone()))
                .chain(bundled.payloads.iter().cloned())
        {
            let file = bundled.directory.join(&path);
            let bytes =
                std::fs::read(&file).unwrap_or_else(|why| panic!("{}: {why}", file.display()));
            assert_eq!(
                PayloadDigest::of(&bytes).to_string(),
                digest,
                "{path} of the bundled package is the bytes the index lists"
            );
        }
        bundled
    }

    /// The directory that holds the package's files.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The release the bundle carries.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The digest of the package's manifest, which is the package's own digest.
    #[must_use]
    pub fn manifest_digest(&self) -> &str {
        &self.manifest_digest
    }

    /// Whether `installed`, the directory that a host holds an installed package in, holds the
    /// manifest and each payload as the bundle does, byte for byte.
    ///
    /// # Errors
    ///
    /// Returns the first file that is missing, unreadable or not the bundle's bytes, by its path.
    pub fn same_bytes(&self, installed: &Path) -> Result<(), String> {
        let files = std::iter::once(MANIFEST_FILE)
            .chain(self.payloads.iter().map(|(path, _)| path.as_str()));
        for path in files {
            let held = std::fs::read(installed.join(path)).map_err(|why| {
                format!("{path}: the installed package's file cannot be read: {why}")
            })?;
            let bundled = std::fs::read(self.directory.join(path)).map_err(|why| {
                format!("{path}: the bundled package's file cannot be read: {why}")
            })?;
            if held != bundled {
                return Err(format!(
                    "{path}: the installed file is not the bundle's bytes (its digest is {}, and the \
                     bundle's is {})",
                    PayloadDigest::of(&held),
                    PayloadDigest::of(&bundled)
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A copy of the bundled package in a directory of its own, as a host's catalogue would hold
    /// the installed files.
    fn installed_copy(bundle: &Bundled) -> tempfile::TempDir {
        let directory = tempfile::tempdir().expect("a directory for the installed copy");
        copy(bundle.directory(), directory.path());
        directory
    }

    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).expect("a directory");
        for entry in std::fs::read_dir(from).expect("the bundle's directory") {
            let entry = entry.expect("an entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("a type").is_dir() {
                copy(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).expect("a copied file");
            }
        }
    }

    /// The bundle is read from the index by the plugin's identifier: its release and manifest
    /// digest are the lock's, and its directory holds the files the index lists.
    #[test]
    fn the_bundled_codex_package_is_the_one_the_index_and_the_lock_name() {
        let bundle = Bundled::codex();
        let lock = BundledLock::read(CODEX);
        assert_eq!(bundle.version(), lock.version);
        assert_eq!(bundle.manifest_digest(), lock.manifest_digest);
        assert!(bundle.directory().join(MANIFEST_FILE).is_file());
        assert!(
            bundle
                .directory()
                .ends_with(format!("codex/{}", bundle.version()))
        );
    }

    /// The control of the units below: a copy of the bundle is the bundle.
    #[test]
    fn a_copy_of_the_bundled_package_has_the_bundles_bytes() {
        let bundle = Bundled::codex();
        let copy = installed_copy(&bundle);
        assert_eq!(bundle.same_bytes(copy.path()), Ok(()));
    }

    /// One byte of a payload that differs is refused, naming the file.
    #[test]
    fn an_installed_connector_with_one_changed_byte_is_not_the_bundles() {
        let bundle = Bundled::codex();
        let copy = installed_copy(&bundle);
        let file = copy.path().join("connector.json");
        let mut bytes = std::fs::read(&file).expect("the connector");
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(&file, bytes).expect("a changed connector");
        let why = bundle
            .same_bytes(copy.path())
            .expect_err("a changed byte is not the bundle's");
        assert!(why.contains("connector.json"), "{why}");
    }

    /// A payload that is not there, in a directory of its own below the package's, is refused,
    /// naming the file.
    #[test]
    fn an_installed_package_that_lacks_a_payload_is_not_the_bundles() {
        let bundle = Bundled::codex();
        let copy = installed_copy(&bundle);
        std::fs::remove_file(copy.path().join("fixtures/frames.json")).expect("a payload");
        let why = bundle
            .same_bytes(copy.path())
            .expect_err("a missing payload is not the bundle's");
        assert!(why.contains("fixtures/frames.json"), "{why}");
    }

    /// A manifest with another digest, such as another release's, is refused, naming the manifest.
    #[test]
    fn an_installed_manifest_of_another_digest_is_not_the_bundles() {
        let bundle = Bundled::codex();
        let copy = installed_copy(&bundle);
        let file = copy.path().join(MANIFEST_FILE);
        let text = std::fs::read_to_string(&file).expect("the manifest");
        let other = text.replace(bundle.version(), "0.0.1");
        assert_ne!(other, text, "the manifest names its release");
        std::fs::write(&file, other).expect("another manifest");
        let why = bundle
            .same_bytes(copy.path())
            .expect_err("another manifest is not the bundle's");
        assert!(why.contains(MANIFEST_FILE), "{why}");
    }

    /// A directory with no manifest is refused, naming the manifest.
    #[test]
    fn an_installed_package_with_no_manifest_is_not_the_bundles() {
        let bundle = Bundled::codex();
        let why = bundle
            .same_bytes(&std::env::temp_dir().join("no-such-installed-package"))
            .expect_err("no package is not the bundle's");
        assert!(why.contains(MANIFEST_FILE), "{why}");
    }
}
