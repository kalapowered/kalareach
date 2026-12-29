// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Windows. Not built yet.

use super::Program;
use std::path::{Path, PathBuf};

pub fn program(_front: u32) -> Option<Program> {
    None
}

pub fn folder_of(_pid: u32) -> Option<PathBuf> {
    None
}

pub fn login_shell() -> PathBuf {
    PathBuf::from("powershell.exe")
}

pub fn make_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

pub fn replace(new: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::rename(new, path)
}

pub fn random<const N: usize>() -> [u8; N] {
    use std::hash::{BuildHasher, RandomState};
    let mut bytes = [0; N];
    for chunk in bytes.chunks_mut(8) {
        let number = RandomState::new().hash_one(0u8).to_le_bytes();
        chunk.copy_from_slice(&number[..chunk.len()]);
    }
    bytes
}

pub fn boot_id() -> String {
    String::new()
}

pub fn machine_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

pub fn system_version() -> String {
    "Windows".to_owned()
}
