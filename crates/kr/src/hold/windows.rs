// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Not built yet: named pipes.

pub type Stream = tokio::io::DuplexStream;

pub async fn connect(_session: &str) -> std::io::Result<Stream> {
    Err(std::io::ErrorKind::Unsupported.into())
}
