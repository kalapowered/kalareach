// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Web apps that a program starts while it works: what listens below it that didn't when the turn
//! began, also for a moment after the turn, as a server takes its time.

use super::{Follower, lock};
use crate::system;
use kr_plugin_api::talk::SessionState;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// How long after a turn it is still looked.
const AFTER: Duration = Duration::from_secs(20);
/// The time between two looks, while a phone shows the session and otherwise. A look isn't free.
const SEEN: Duration = Duration::from_secs(if cfg!(target_os = "macos") { 5 } else { 2 });
const UNSEEN: Duration = Duration::from_secs(10);

impl Follower {
    fn works(&self) -> bool {
        matches!(self.state().show.state, Some(SessionState::Working { .. }))
    }

    /// A turn may have begun.
    pub(super) fn looks_for_web_apps(self: &Arc<Self>) {
        if !self.works() || std::mem::replace(&mut self.state().watches, true) {
            return;
        }
        let follower = Arc::clone(self);
        self.runtime.spawn(async move {
            let before = follower.listens().await;
            let mut over = None;
            loop {
                sleep(if follower.cx.looked_at() { SEEN } else { UNSEEN }).await;
                if !follower.is_there() {
                    // It may have ended in the middle of a turn, so nobody is to look again.
                    return;
                }
                for port in follower.listens().await.difference(&before) {
                    follower.cx.web_app(*port, None);
                }
                if follower.works() {
                    over = None;
                } else if over.get_or_insert_with(Instant::now).elapsed() >= AFTER {
                    break;
                }
            }
            follower.state().watches = false;
            // One that has begun just now.
            follower.looks_for_web_apps();
        });
    }

    /// What this program's own programs listen on now, and those of the processes that belong to
    /// it, such as one in the background that a conversation moved into.
    async fn listens(&self) -> BTreeSet<u16> {
        let (pid, stand_in) = (self.process.pid, self.process.stand_in);
        let also = self.state().also.clone();
        // A shell is known before anything runs in it. What another session's plugins follow may
        // also be somewhere else, as in a pane.
        let mut others = self.cx.hub.other_shells(&self.cx.session);
        others.extend({
            let all = lock(&self.cx.hub.plugins.all);
            let others = all.iter().filter(|one| one.cx.session != self.cx.session);
            others.map(|one| one.process.pid).collect::<Vec<_>>()
        });
        let look = move || {
            let mut ports = system::ports_of_all(pid, stand_in, &others);
            let there = |(pid, started): &(u32, u64)| kr_hold::started(*pid) == Some(*started);
            for (pid, _) in also.into_iter().filter(there) {
                ports.extend(system::ports_of_all(pid, false, &others));
            }
            ports
        };
        self.runtime.spawn_blocking(look).await.unwrap_or_default()
    }
}
