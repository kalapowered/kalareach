// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The private `opencode serve` of one `kr opencode`.

use crate::stand_in::{Apart, Piped, Place};
use serde_json::Value;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;
use tokio::time::timeout;

/// The first start of a new version can take a while. After this, plain OpenCode runs instead.
const READY: Duration = Duration::from_secs(30);

pub struct Server {
    process: Piped,
    /// "http://127.0.0.1:4096".
    pub url: String,
    pub address: SocketAddr,
    /// This server's own: no other has it, so that one who took its place learns nothing of use.
    pub password: String,
}

impl Server {
    pub async fn start(place: &Place, password: &str, folder: &Path) -> Option<Server> {
        let mut command = place.command();
        command
            .args(["serve", "--stdio", "--port", "0"])
            .current_dir(folder)
            .env("OPENCODE_PASSWORD", password)
            .env_remove("OPENCODE_SERVER_PASSWORD");
        // It has to outlive a terminal that closes, so that what we told the model can be taken
        // back.
        let (mut process, mut output) = Piped::start(command, Apart::Session)?;
        let said = async {
            loop {
                let line = output.next_line().await.ok()??;
                if let Ok(said) = serde_json::from_str::<Value>(&line)
                    && let Some(url) = said["url"].as_str()
                {
                    return Some(url.to_owned());
                }
            }
        };
        let Ok(Some(url)) = timeout(READY, said).await else {
            // Asked to end before it is made to: it may be in the middle of moving its data.
            process.ask().await;
            return None;
        };
        let address = url.strip_prefix("http://")?.trim_end_matches('/').to_socket_addrs();
        let address = address.ok()?.find(|address| address.ip().is_loopback())?;
        // So that it never waits for somebody to read what else it says.
        tokio::spawn(async move { while let Ok(Some(_)) = output.next_line().await {} });
        Some(Server { process, url, address, password: password.to_owned() })
    }

    /// Ends when the server has.
    pub async fn ended(&mut self) {
        let _ = self.process.ended().await;
    }

    /// Ends it at once and with all that it started, for one that is given up on.
    pub fn end(&mut self) {
        self.process.end();
    }

    pub async fn stop(self) {
        self.process.stop().await;
    }
}
