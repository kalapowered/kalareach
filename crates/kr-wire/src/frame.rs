// SPDX-License-Identifier: Apache-2.0

use serde::{Serialize, de::DeserializeOwned};

/// No JSON frame is bigger than this. A reader that sees a bigger length closes the stream.
pub const MAX_FRAME: usize = 8 * 1024 * 1024;

/// A frame with its length in front, ready to send.
pub fn frame(value: &impl Serialize) -> Vec<u8> {
    let mut out = vec![0; 4];
    serde_json::to_writer(&mut out, value).expect("wire types always serialise");
    let len = (out.len() - 4) as u32;
    out[..4].copy_from_slice(&len.to_be_bytes());
    out
}

/// The JSON of a frame without its length.
pub fn unframe<T: DeserializeOwned>(json: &[u8]) -> Result<T, serde_json::Error> {
    serde_json::from_slice(json)
}
