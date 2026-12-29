// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The id of a push. It says which earlier one a push replaces, and our server, Apple and Google
//! read it, so it must say nothing else.

/// An id that only the two ends can tie to a name: made with the key that only they have.
pub fn hidden_id(key: &str, name: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, format!("{key}\n{name}").as_bytes());
    data_encoding::HEXLOWER.encode(&digest.as_ref()[..16])
}

/// The id of the pushes about an ask. One of our random ids goes as it is; an agent's own would
/// tell which agent asks.
pub fn ask_id(key: &str, ask: &str) -> String {
    let random = ask.len() == 32 && ask.bytes().all(|byte| byte.is_ascii_hexdigit());
    if random { ask.to_owned() } else { hidden_id(key, ask) }
}
