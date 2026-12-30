// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The modules that this `kr` was built with.

use flate2::read::ZlibDecoder;
use std::io::Read;

/// Each with its id: "claude". None in a build that has them linked in.
pub fn modules() -> impl Iterator<Item = (&'static str, Vec<u8>)> {
    kr_plugins::modules().iter().filter_map(|&(id, packed)| {
        let mut module = Vec::new();
        ZlibDecoder::new(packed).read_to_end(&mut module).ok()?;
        Some((id, module))
    })
}
