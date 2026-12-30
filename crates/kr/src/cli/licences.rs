// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr licences`: the licence of KalaReach, and the work of others that is in it with its notices.

use flate2::read::GzDecoder;
use std::io::{Read, Write};
use std::process::ExitCode;

/// Packed by `build.rs`.
const PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/licences.gz"));

pub fn run() -> ExitCode {
    // Whoever reads only its start, with `head`, closes it before the end.
    let _ = std::io::stdout().write_all(text().as_bytes());
    ExitCode::SUCCESS
}

fn text() -> String {
    let mut text = String::new();
    GzDecoder::new(PACKED).read_to_string(&mut text).expect("this kr was built with it");
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn our_own_licence_comes_first_and_then_the_work_of_others() {
        let text = super::text();
        let place = |words| text.find(words).unwrap_or_else(|| panic!("{words} isn't in it"));
        let parts = [
            "KalaReach plugin exception",
            "GNU GENERAL PUBLIC LICENSE",
            "END OF TERMS AND CONDITIONS",
            "alacritty_terminal",
            "Rust's standard library",
            "musl as a whole",
        ];
        let places = parts.map(place);
        assert!(places.is_sorted(), "{places:?}");
    }
}
