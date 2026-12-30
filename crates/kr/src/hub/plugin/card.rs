// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A dialog that the program draws and that no hook tells of. The plugin says which rows of which
//! picture it is and which keys answer it. That it has stood still, that nothing on it is bought,
//! and that a key goes in on the very screen that the person has read, is looked after here.

use super::Follower;
use crate::agents::terminal_card::{self, Given, TerminalCard};
use kr_plugin_api::Card;
use std::future::pending;
use std::sync::Weak;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::sleep;

/// How often it is looked while something waits that has no card yet.
const AGAIN: Duration = Duration::from_millis(200);

/// What the plugin wants to be shown, and how often the screen has changed since.
#[derive(Clone, Default)]
pub struct Wanted {
    pub card: Option<Card>,
    pub looks: u64,
}

pub async fn show(follower: Weak<Follower>, mut wanted: watch::Receiver<Wanted>) {
    let mut card = TerminalCard::default();
    if let Some(follower) = follower.upgrade() {
        card.restore(follower.state().card.take());
    }
    loop {
        let coming = card.coming();
        tokio::select! {
            changed = wanted.changed() => if changed.is_err() {
                return card.withdraw();
            },
            () = card.tapped() => {}
            () = async { if coming { sleep(AGAIN).await } else { pending().await } } => {}
        }
        let Some(follower) = follower.upgrade() else { return card.withdraw() };
        let asks = wanted.borrow_and_update().card.clone();
        follower.look_for_card(&mut card, asks);
    }
}

impl Follower {
    fn look_for_card(&self, card: &mut TerminalCard, asks: Option<Card>) {
        let Some(asks) = asks else {
            card.close();
            self.state().card = None;
            return;
        };
        let (rows, app_cursor) = {
            let state = self.state();
            (state.picture.rows(asks.picture, &asks.rows), state.picture.now().app_cursor)
        };
        let rows = rows.filter(|(then, now)| {
            terminal_card::picture(then) == terminal_card::picture(now)
        });
        // The screen has gone on, and the plugin's next word about it is on its way.
        let Some((_, rows)) = rows else { return card.turn_away() };
        let only_back = asks.only_back || terminal_card::buys(&rows, false);
        let shown = if asks.says.is_empty() { &rows } else { &asks.says };
        card.given = Some(Given { keys: asks.keys, types: asks.types });
        let program = (app_cursor, self.process.pid);
        card.look(&self.cx, shown, program, self.plugin.name, Some(&asks.text), only_back);
        self.state().card = card.kept();
    }
}
