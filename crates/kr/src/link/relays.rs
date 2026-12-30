// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which of our relays this computer is on. It is on the first. While that one doesn't answer and
//! another does, it is on the other, where phones find it too. It goes back as soon as it can, for
//! an app that knows only the first.

use kr_net::iroh::{Endpoint, RelayUrl};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

/// How often the first relay is looked for while this computer is on another. An app that knows
/// only the first can't come until this computer is back there.
const BACK: Duration = Duration::from_secs(10);
/// How often relays that don't answer are asked again.
const LOOK: Duration = Duration::from_secs(5);

pub(super) struct Relays {
    all: Vec<RelayUrl>,
    at: usize,
    /// When the first relay was last looked for, and when the others were last asked. Each has its
    /// own, or the second would put off the first for ever.
    looked_back: Option<Instant>,
    looked_on: Option<Instant>,
    /// Whether the first relay works again, while that is being found out. On a slow link it takes
    /// seconds, and nothing else waits for it.
    checking: Option<JoinHandle<bool>>,
}

impl Relays {
    pub(super) fn new() -> Relays {
        let all = kr_net::relays();
        Relays { all, at: 0, looked_back: None, looked_on: None, checking: None }
    }

    pub(super) fn current(&self) -> &RelayUrl {
        &self.all[self.at]
    }

    pub(super) fn on_first(&self) -> bool {
        self.at == 0
    }

    /// A new endpoint starts on the first relay. This puts it where the last one was.
    pub(super) async fn keep_to(&mut self, endpoint: &Endpoint) {
        // What was asked about before the computer slept or changed networks is not acted on.
        self.stop_checking();
        if self.at != 0 {
            kr_net::move_relay(endpoint, &self.all[0], self.current()).await;
        }
    }

    /// Moves, because a phone's connection found `gone` to be gone and `next` there.
    pub(super) async fn leave(
        &mut self,
        endpoint: &Endpoint,
        gone: &RelayUrl,
        next: &RelayUrl,
    ) -> bool {
        let next = self.all.iter().position(|url| url == next);
        let Some(next) = next.filter(|_| self.current() == gone) else { return false };
        self.go(endpoint, next).await;
        true
    }

    /// Goes back to the first relay once it works again, and looks whether it does when it is
    /// time to.
    pub(super) async fn back(&mut self, endpoint: &Endpoint) -> bool {
        if let Some(check) = self.checking.take_if(|check| check.is_finished())
            && check.await.unwrap_or(false)
            && self.at != 0
        {
            self.go(endpoint, 0).await;
            return true;
        }
        if self.at != 0 && self.checking.is_none() && !lately(&mut self.looked_back, BACK) {
            let (endpoint, first) = (endpoint.clone(), self.all[0].clone());
            let check = async move { kr_net::works(&endpoint, &first).await };
            self.checking = Some(tokio::spawn(check));
        }
        false
    }

    /// For when the relay has been out of reach: moves to another one, if it is the relay that is
    /// gone and not this computer's network. Nothing if it isn't time to look, else whether it
    /// moved.
    pub(super) async fn move_on(&mut self, endpoint: &Endpoint) -> Option<bool> {
        if self.looked_on.is_some_and(|looked| looked.elapsed() < LOOK) {
            return None;
        }
        let next = kr_net::instead_of(endpoint, self.current()).await;
        // Counted from the answer, which can take a while.
        self.looked_on = Some(Instant::now());
        let next = next.and_then(|next| self.all.iter().position(|url| *url == next));
        let Some(next) = next else { return Some(false) };
        self.go(endpoint, next).await;
        Some(true)
    }

    /// Lets go of what is being asked, and of the endpoint that it is asked over.
    pub(super) fn stop_checking(&mut self) {
        if let Some(check) = self.checking.take() {
            check.abort();
        }
    }

    async fn go(&mut self, endpoint: &Endpoint, to: usize) {
        tracing::info!("moving from {} to {}", self.all[self.at], self.all[to]);
        kr_net::move_relay(endpoint, &self.all[self.at], &self.all[to]).await;
        self.at = to;
        // Not straight back to the relay that was just left.
        self.looked_back = Some(Instant::now());
        // What is being found out was asked before this move.
        self.stop_checking();
    }
}

/// Whether the last look was less than `ago` ago. If not, this is one.
fn lately(looked: &mut Option<Instant>, ago: Duration) -> bool {
    if looked.is_some_and(|looked| looked.elapsed() < ago) {
        return true;
    }
    *looked = Some(Instant::now());
    false
}
