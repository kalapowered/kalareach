// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The private `opencode serve` of one `kr opencode`. It lives on its standard input, which only
//! that process holds, so it can't stay behind.

use crate::agents::codex::sys;
use serde_json::Value;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::time::timeout;

/// The first start of a new version can take a while. After this, plain OpenCode runs instead.
const READY: Duration = Duration::from_secs(30);
/// How long it may take to end once its input is closed.
const LEAVE: Duration = Duration::from_secs(2);

/// The server's process, and with it all that it started. One that is dropped while it still runs
/// is given up on, and all of it ends.
struct Process {
    child: Child,
    /// It ends when this closes.
    input: Option<ChildStdin>,
    /// The job that it and all it starts are in, so that they end together.
    #[cfg(windows)]
    tree: sys::Tree,
}

impl Process {
    fn end(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.child.id() {
            // SAFETY: the server leads a process group of its own.
            unsafe { libc::killpg(group as libc::pid_t, libc::SIGKILL) };
        }
        #[cfg(windows)]
        self.tree.end();
        // Also where there is no job to end it with.
        let _ = self.child.start_kill();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Asked first, as one that is only slow may be in the middle of moving its data. This holds
        // the thread, which happens only when the person leaves or the start is given up.
        if self.child.id().is_some() {
            drop(self.input.take());
            let asked = Instant::now();
            while asked.elapsed() < LEAVE && matches!(self.child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        // One that ended when it was asked to leaves what it started running.
        if self.child.id().is_some() {
            self.end();
        }
    }
}

pub struct Server {
    process: Process,
    /// "http://127.0.0.1:4096".
    pub url: String,
    pub address: SocketAddr,
    /// This server's own: no other has it, so that one who took its place learns nothing of use.
    pub password: String,
}

impl Server {
    pub async fn start(opencode: &Path, password: &str, folder: &Path) -> Option<Server> {
        let mut command = Command::from(sys::command(opencode));
        command
            .args(["serve", "--stdio", "--port", "0"])
            .current_dir(folder)
            .env("OPENCODE_PASSWORD", password)
            .env_remove("OPENCODE_SERVER_PASSWORD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // A session of its own. Keys at the desk are for the screen only, and a terminal that
        // closes hangs up all that is in its session: the server has to outlive that, so that
        // what we told the model can be taken back. It ends when its input does.
        // SAFETY: setsid is safe to call between fork and exec.
        #[cfg(unix)]
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        #[cfg(windows)]
        sys::apart(&mut command);
        let child = command.spawn().ok()?;
        let mut process = Process {
            #[cfg(windows)]
            tree: sys::Tree::of(&child),
            child,
            input: None,
        };
        process.input = process.child.stdin.take();
        let mut output = BufReader::new(process.child.stdout.take()?).lines();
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
            drop(process.input.take());
            let _ = timeout(LEAVE, process.child.wait()).await;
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
        let _ = self.process.child.wait().await;
    }

    /// Ends it at once and with all that it started, for one that is given up on.
    pub fn end(&mut self) {
        self.process.end();
    }

    pub async fn stop(mut self) {
        drop(self.process.input.take());
        if timeout(LEAVE, self.process.child.wait()).await.is_err() {
            self.process.end();
        }
        // It ended when it was asked to, so what it left running stays.
        #[cfg(windows)]
        self.process.tree.leave();
    }
}
