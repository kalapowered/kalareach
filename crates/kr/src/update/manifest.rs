// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The signed file that says what the newest `kr` of a channel is. The first line is the signature,
//! the rest is JSON. Nothing in it is believed until the signature fits one of the release keys.
//!
//! Fields are only added: every version of `kr` that is out has to read the newest file.

use anyhow::{Context, bail, ensure};
use data_encoding::{BASE64, HEXLOWER};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    /// "stable" or "test".
    pub channel: String,
    pub version: String,
    /// By system, for example "linux-x86_64".
    pub files: BTreeMap<String, File>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct File {
    /// Below the downloads address.
    pub path: String,
    /// Of the compressed file.
    pub sha256: String,
    pub size: u64,
    /// Size of the program inside it.
    pub unpacked: u64,
}

/// What no file of ours will ever pass, so a wrong number can't fill the disk.
const LARGEST: u64 = 100 << 20;

/// Reads a manifest that one of `keys` signed.
pub fn open(bytes: &[u8], keys: &[&str]) -> anyhow::Result<Manifest> {
    let newline = bytes.iter().position(|byte| *byte == b'\n').context("this is no manifest")?;
    let (signature, body) = (&bytes[..newline], &bytes[newline + 1..]);
    let signature = BASE64.decode(signature).context("this is no manifest")?;
    let signed = keys.iter().any(|key| {
        let Ok(key) = HEXLOWER.decode(key.as_bytes()) else { return false };
        UnparsedPublicKey::new(&ED25519, key).verify(body, &signature).is_ok()
    });
    if !signed {
        bail!("its signature isn't ours");
    }
    let manifest: Manifest = serde_json::from_slice(body).context("this is no manifest")?;
    // The version names a folder and the paths go into an address, so both stay plain.
    ensure!(parse(&manifest.version).is_some(), "it has no proper version number");
    for file in manifest.files.values() {
        ensure!(is_plain_path(&file.path), "it names an odd file");
        ensure!(
            file.size <= LARGEST && file.unpacked <= LARGEST,
            "it names a file that is too big"
        );
    }
    Ok(manifest)
}

/// "macos-aarch64": the name under which this program's system is listed.
pub fn this_system() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn is_plain_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

/// "0.1.42" as numbers that compare in the right order.
fn parse(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

/// True if `offered` is a later version than `current`.
pub fn is_newer(offered: &str, current: &str) -> bool {
    match (parse(offered), parse(current)) {
        (Some(offered), Some(current)) => offered > current,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Signed once with a throwaway key. If this stops parsing, machines that are out stop updating.
    const GOLDEN: &[u8] = include_bytes!("golden.manifest");
    const GOLDEN_KEY: &str = include_str!("golden.key");

    #[test]
    fn reads_a_manifest_that_is_out() {
        let manifest = open(GOLDEN, &[GOLDEN_KEY.trim()]).unwrap();
        assert_eq!(manifest.channel, "test");
        assert_eq!(manifest.version, "0.1.7");
        assert_eq!(manifest.files["linux-x86_64"].path, "0.1.7/kr-linux-x86_64.gz");
    }

    #[test]
    fn believes_nothing_that_the_key_did_not_sign() {
        let mut changed = GOLDEN.to_vec();
        let at = changed.len() - 10;
        changed[at] ^= 1;
        assert!(open(&changed, &[GOLDEN_KEY.trim()]).is_err());
        assert!(open(GOLDEN, &kr_brand::RELEASE_KEYS).is_err());
    }

    #[test]
    fn orders_versions_by_number() {
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(is_newer("0.2.0", "0.1.99"));
        assert!(!is_newer("0.1.9", "0.1.9"));
        assert!(!is_newer("0.1.8", "0.1.9"));
        assert!(!is_newer("../../etc", "0.1.0"));
    }
}
