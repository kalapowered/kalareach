// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! When a follower looks at its agent's screen next: soon after anything happened, and seldom
//! while nothing does, so that a resting session doesn't keep waking `kr main`.

use std::time::Duration;
use tokio::time::Instant;

/// The shortest time between two looks.
const SOON: Duration = Duration::from_millis(500);
/// How long a screen that changed has to be drawn to its end before it is read.
const DRAWN: Duration = Duration::from_millis(100);
/// While nothing happens, in case a change was missed.
const REST: Duration = Duration::from_secs(5);

pub struct Looks {
    last: Instant,
    /// When the next look is due.
    pub next: Instant,
}

impl Looks {
    /// The first look is due at once.
    pub fn new() -> Looks {
        let now = Instant::now();
        Looks { last: now, next: now }
    }

    /// Something happened that the next look may show.
    pub fn soon(&mut self) {
        self.next = self.next.min((self.last + SOON).max(Instant::now() + DRAWN));
    }

    /// A look was taken. `again`: it times something, so the next one is soon.
    pub fn taken(&mut self, again: bool) {
        self.last = Instant::now();
        self.next = self.last + if again { SOON } else { REST };
    }
}
