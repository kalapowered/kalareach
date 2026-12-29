// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use crate::paths;

pub type Stream = tokio::net::UnixStream;

pub async fn connect(session: &str) -> std::io::Result<Stream> {
    Stream::connect(paths::session_socket(session)).await
}
