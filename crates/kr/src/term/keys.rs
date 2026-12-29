// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

/// The bytes that a terminal sends for a key such as "up", "ctrl+o", "alt+right", "enter" or "x".
/// Nothing for a name that isn't a key.
///
/// `app_cursor`: the program asked for the other kind of arrow keys (DECCKM).
pub fn key_bytes(_key: &str, _app_cursor: bool) -> Option<Vec<u8>> {
    None
}
