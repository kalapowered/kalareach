// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The signed file that says what the newest `kr` of a channel is. The first line holds its
//! signatures with a space between them, the rest is JSON. Nothing in it is believed until one of
//! the signatures fits one of the release keys. More than one signature lets a later release change
//! keys without leaving the versions that are out behind.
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

/// The part of a signed file that one of `keys` signed: all after its first line.
pub fn signed<'a>(bytes: &'a [u8], keys: &[&str]) -> anyhow::Result<&'a [u8]> {
    let newline = bytes.iter().position(|byte| *byte == b'\n').context("it isn't a signed file")?;
    let (signatures, body) = (&bytes[..newline], &bytes[newline + 1..]);
    let signatures: Vec<_> = signatures
        .split(|byte| *byte == b' ')
        .filter_map(|signature| BASE64.decode(signature).ok())
        .collect();
    ensure!(!signatures.is_empty(), "it isn't a signed file");
    let signed = keys.iter().any(|key| {
        let Ok(key) = HEXLOWER.decode(key.as_bytes()) else { return false };
        let key = UnparsedPublicKey::new(&ED25519, key);
        signatures.iter().any(|signature| key.verify(body, signature).is_ok())
    });
    if !signed {
        bail!("its signature isn't ours");
    }
    Ok(body)
}

/// Reads a manifest that one of `keys` signed.
pub fn open(bytes: &[u8], keys: &[&str]) -> anyhow::Result<Manifest> {
    let body = signed(bytes, keys)?;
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

pub fn is_plain_path(path: &str) -> bool {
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
    fn one_good_signature_among_several_is_enough() {
        let mut several = format!("{} ", BASE64.encode(&[7; 64])).into_bytes();
        several.extend_from_slice(GOLDEN);
        assert!(open(&several, &[GOLDEN_KEY.trim()]).is_ok());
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
