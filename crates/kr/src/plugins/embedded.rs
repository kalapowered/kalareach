// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The modules that this `kr` was built with.

use flate2::read::ZlibDecoder;
use std::io::Read;

// `MODULES`, from `build.rs`.
include!(concat!(env!("OUT_DIR"), "/modules.rs"));

/// Each with its id: "claude". None in a build that has them linked in.
pub fn modules() -> impl Iterator<Item = (&'static str, Vec<u8>)> {
    MODULES.iter().filter_map(|&(id, small)| {
        let mut module = Vec::new();
        ZlibDecoder::new(small).read_to_end(&mut module).ok()?;
        Some((id, module))
    })
}
