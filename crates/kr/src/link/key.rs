// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! This machine's key. Phones know the machine by it, so it is made once and kept.

use crate::system;
use anyhow::{Context, anyhow};
use kr_net::iroh::SecretKey;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::Path;

pub fn load(file: &Path) -> anyhow::Result<SecretKey> {
    match std::fs::read(file) {
        Ok(bytes) => {
            let bytes: [u8; 32] =
                bytes.try_into().map_err(|_| anyhow!("{} is damaged", file.display()))?;
            Ok(SecretKey::from_bytes(&bytes))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let key = SecretKey::generate();
            let new = file.with_extension("new");
            let mut out = File::create(&new)?;
            system::make_private(&new)?;
            out.write_all(&key.to_bytes())?;
            out.sync_all()?;
            system::replace(&new, file)?;
            Ok(key)
        }
        Err(error) => Err(error).with_context(|| format!("can't read {}", file.display())),
    }
}
