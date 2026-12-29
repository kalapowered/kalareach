// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which of our relays this computer is on. It is on the first. While that one doesn't answer and
//! another does, it is on the other, where phones find it too. It goes back as soon as it can, for
//! an app that knows only the first.

use kr_net::iroh::{Endpoint, RelayUrl};
use std::time::{Duration, Instant};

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
}

impl Relays {
    pub(super) fn new() -> Relays {
        Relays { all: kr_net::relays(), at: 0, looked_back: None, looked_on: None }
    }

    pub(super) fn current(&self) -> &RelayUrl {
        &self.all[self.at]
    }

    /// A new endpoint starts on the first relay. This puts it where the last one was.
    pub(super) async fn keep_to(&self, endpoint: &Endpoint) {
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
        self.looked_back = Some(Instant::now());
        self.go(endpoint, next).await;
        true
    }

    /// Goes back to the first relay if it is time to look and it answers again.
    pub(super) async fn back(&mut self, endpoint: &Endpoint) -> bool {
        if self.at == 0
            || lately(&mut self.looked_back, BACK)
            || !kr_net::answers(endpoint, &self.all[0]).await
        {
            return false;
        }
        self.go(endpoint, 0).await;
        true
    }

    /// For when the relay has been out of reach: moves to another one, if it is the relay that is
    /// gone and not this computer's network.
    pub(super) async fn move_on(&mut self, endpoint: &Endpoint) -> bool {
        if lately(&mut self.looked_on, LOOK) {
            return false;
        }
        let Some(next) = kr_net::instead_of(endpoint, self.current()).await else { return false };
        let Some(next) = self.all.iter().position(|url| *url == next) else { return false };
        self.go(endpoint, next).await;
        true
    }

    async fn go(&mut self, endpoint: &Endpoint, to: usize) {
        tracing::info!("moving from {} to {}", self.all[self.at], self.all[to]);
        kr_net::move_relay(endpoint, &self.all[self.at], &self.all[to]).await;
        self.at = to;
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
