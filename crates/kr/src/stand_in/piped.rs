// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The server of a program that `kr` stands in front of, on pipes. It lives on its standard input,
//! which only this process holds, so it can't stay behind.

use super::LEAVE;
use super::sys::{self, Tree};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

/// What it prints, line by line.
pub type Said = Lines<BufReader<ChildStdout>>;

/// How far it stands from the terminal. Keys at the desk are for the screen only, either way.
pub enum Apart {
    /// What it runs can still open the terminal.
    Group,
    /// It has no terminal, so it outlives one that closes, which hangs up all that is in its
    /// session. It still ends when its input does.
    Session,
}

/// The server's process, and with it all that it started. One that is dropped while it still runs
/// is given up on, and all of it ends.
pub struct Piped {
    child: Child,
    /// It ends when this closes.
    input: Option<ChildStdin>,
    tree: Tree,
    /// It ends by itself, whenever it does.
    let_go: bool,
}

impl Piped {
    pub fn start(mut command: Command, apart: Apart) -> Option<(Piped, Said)> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        match apart {
            Apart::Group => sys::own_group(&mut command),
            Apart::Session => sys::own_session(&mut command),
        }
        let mut child = command.spawn().ok()?;
        let tree = Tree::of(&child);
        let input = child.stdin.take();
        let said = child.stdout.take();
        let piped = Piped { child, input, tree, let_go: false };
        Some((piped, BufReader::new(said?).lines()))
    }

    /// Its input, for who writes to it from here on. The server ends once that is dropped.
    pub fn input(&mut self) -> Option<ChildStdin> {
        self.input.take()
    }

    /// Its exit code, once it has ended by itself. It broke then, and what it started goes with it.
    pub async fn ended(&mut self) -> u8 {
        let status = self.child.wait().await;
        // Its group on Unix keeps the number for as long as somebody is in it.
        self.tree.end();
        status.map_or(1, |status| sys::code_of(&status))
    }

    pub fn has_ended(&mut self) -> bool {
        self.child.try_wait().is_ok_and(|status| status.is_some())
    }

    /// Asks it to end, and waits a little for that.
    pub async fn ask(&mut self) -> bool {
        drop(self.input.take());
        timeout(LEAVE, self.child.wait()).await.is_ok()
    }

    /// Ends it at once and with all that it started, for one that is given up on.
    pub fn end(&mut self) {
        // The number of one that has ended may be another's on Unix. A job on Windows is ours, and
        // still has what the server ran.
        if cfg!(windows) || self.child.id().is_some() {
            self.tree.end();
        }
        // Also where there is no job to end it with.
        let _ = self.child.start_kill();
    }

    /// Asks it to end, and ends it if it doesn't.
    pub async fn stop(mut self) {
        if self.has_ended() {
            return self.tree.end(); // by itself, just before
        }
        if !self.ask().await {
            self.end();
        }
        // It ended when it was asked to, so what it left running stays.
        self.tree.leave();
    }

    /// Closes its input and leaves it alone, for one that is slow in the middle of its first work.
    pub fn let_go(mut self) {
        self.let_go = true;
        self.tree.leave();
    }
}

impl Drop for Piped {
    fn drop(&mut self) {
        // Closed here also where nobody waits.
        drop(self.input.take());
        if self.let_go {
            return;
        }
        // Asked first, as one that is only slow may be in the middle of moving its data. This holds
        // the thread, which happens only when the person leaves or the start is given up.
        let asked = Instant::now();
        while self.child.id().is_some()
            && asked.elapsed() < LEAVE
            && matches!(self.child.try_wait(), Ok(None))
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        // One that ended when it was asked to leaves what it started running.
        if self.child.id().is_some() {
            self.end();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::group_runs;
    use super::*;

    /// A shell on pipes that has said that it is there, and the number of its process group.
    async fn shell(line: &str, apart: Apart) -> (Piped, u32) {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", line]);
        let (piped, mut said) = Piped::start(command, apart).unwrap();
        assert_eq!(said.next_line().await.unwrap().as_deref(), Some("here"));
        let group = piped.child.id().unwrap();
        (piped, group)
    }

    async fn is_gone(group: u32) -> bool {
        let gone = async {
            while group_runs(group) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(5), gone).await.is_ok()
    }

    #[tokio::test]
    async fn one_that_ends_when_asked_leaves_what_it_started() {
        for apart in [Apart::Group, Apart::Session] {
            let line = "sleep 60 >/dev/null 2>&1 & echo here; cat >/dev/null";
            let (server, group) = shell(line, apart).await;
            let asked = Instant::now();
            server.stop().await;
            assert!(asked.elapsed() < LEAVE);
            assert!(group_runs(group), "what it started has gone too");
            // SAFETY: takes no pointer. The group is this test's own.
            unsafe { libc::killpg(group as libc::pid_t, libc::SIGKILL) };
        }
    }

    #[tokio::test]
    async fn one_that_does_not_end_when_asked_is_ended_with_all_that_it_started() {
        let line = "sleep 60 & echo here; sleep 60";
        let (server, group) = shell(line, Apart::Group).await;
        server.stop().await;
        assert!(is_gone(group).await);
        let (server, group) = shell(line, Apart::Session).await;
        drop(server);
        assert!(is_gone(group).await);
    }

    #[tokio::test]
    async fn one_that_breaks_takes_what_it_started_with_it() {
        let line = "sleep 60 >/dev/null 2>&1 & echo here; exit 3";
        let (mut server, group) = shell(line, Apart::Session).await;
        assert_eq!(server.ended().await, 3);
        assert!(is_gone(group).await);
        // Also where nobody has noticed it yet.
        let (server, group) = shell(line, Apart::Session).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        server.stop().await;
        assert!(is_gone(group).await);
    }

    #[tokio::test]
    async fn one_that_is_let_go_ends_by_itself() {
        let line = "echo here; cat >/dev/null; sleep 0.3";
        let (server, group) = shell(line, Apart::Group).await;
        let asked = Instant::now();
        server.let_go();
        assert!(asked.elapsed() < Duration::from_millis(200), "it was waited for");
        assert!(group_runs(group));
        assert!(is_gone(group).await);
    }
}
