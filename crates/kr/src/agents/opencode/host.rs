// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr opencode`'s side of the socket that the main process joins.

use super::link::{Down, Up};
use crate::agents::codex::sock::{Listener, Stream};
use std::sync::{Arc, OnceLock};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch};
use tokio::time::{Duration, sleep};

#[derive(Clone)]
pub struct Host {
    pub instance: String,
    /// Where the server is reached: the proxy.
    pub url: String,
    pub password: String,
    pub folder: String,
    /// The conversation on the screen.
    pub screen: watch::Receiver<Option<String>>,
    /// What the main process asks for the screen.
    pub asked: mpsc::UnboundedSender<Down>,
    pub stage: watch::Receiver<Stage>,
    /// Set before `Stage::Plain`, where OpenCode is why.
    pub other: Arc<OnceLock<String>>,
    /// Told once the main process has been told that plain OpenCode runs.
    pub told: mpsc::Sender<()>,
}

/// Where the start stands.
#[derive(Clone, Copy, PartialEq)]
pub enum Stage {
    Quick,
    /// It takes its time.
    Slow,
    Up,
    /// Given up: plain OpenCode takes over.
    Plain,
    /// The person left it.
    Left,
}

impl Host {
    pub async fn run(self, mut listener: Listener) {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    tokio::spawn(self.clone().serve(stream));
                }
                // Nobody else would listen again, and the main process comes back after updates.
                Err(_) => sleep(Duration::from_millis(100)).await,
            }
        }
    }

    async fn serve(mut self, stream: Stream) {
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let mut up = Some(Up::Hello {
            instance: self.instance.clone(),
            url: self.url.clone(),
            password: self.password.clone(),
            folder: self.folder.clone(),
            quits: true,
        });
        self.screen.mark_changed();
        // A main process that connects late still hears where the start stands.
        let stage = *self.stage.borrow();
        if matches!(stage, Stage::Slow | Stage::Plain) {
            self.stage.mark_changed();
        }
        loop {
            if let Some(up) = up.take() {
                let Ok(mut line) = serde_json::to_string(&up) else { continue };
                line.push('\n');
                if write.write_all(line.as_bytes()).await.is_err() {
                    return;
                }
                if matches!(up, Up::Plain { .. }) {
                    let _ = self.told.try_send(());
                }
            }
            tokio::select! {
                Ok(()) = self.stage.changed() => {
                    up = match *self.stage.borrow_and_update() {
                        Stage::Quick => None,
                        Stage::Slow => Some(Up::Starting),
                        Stage::Up => Some(Up::Ready),
                        Stage::Plain => Some(Up::Plain { other: self.other.get().cloned() }),
                        Stage::Left => Some(Up::Left),
                    };
                }
                changed = self.screen.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let session = self.screen.borrow_and_update().clone();
                    up = session.map(|session| Up::Screen { session });
                }
                line = lines.next_line() => {
                    let Ok(Some(line)) = line else { return };
                    if let Ok(down) = serde_json::from_str(&line) {
                        let _ = self.asked.send(down);
                    }
                }
            }
        }
    }
}
