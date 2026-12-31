// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A dialog that the program draws and that no hook tells of. The plugin says which rows of which
//! picture it is and which keys answer it. That it has stood still, that nothing on it is bought,
//! and that a key goes in on the very screen that the person has read, is looked after here.

use super::Follower;
use crate::hub::call::no;
use crate::hub::terminal_card::{self, Key, TerminalCard};
use kr_plugin_api::{Card, Not, Typed};
use kr_wire::{Got, Why};
use std::collections::BTreeMap;
use std::future::pending;
use std::sync::Weak;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::sleep;

/// How often it is looked while something waits that has no card yet.
const AGAIN: Duration = Duration::from_millis(200);

/// What the plugin wants to be shown. It is said again whenever the screen has changed.
#[derive(Clone, Default)]
pub struct Wanted {
    pub card: Option<Card>,
}

pub async fn show(follower: Weak<Follower>, mut wanted: watch::Receiver<Wanted>) {
    let mut card = TerminalCard::default();
    if let Some(follower) = follower.upgrade() {
        card.restore(follower.state().card.clone());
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
        if let Some((key, rows)) = follower.look_for_card(&mut card, asks) {
            // What is on the screen meanwhile is looked at once it is known what became of the key.
            let typed = follower.presses(rows, &key).await;
            if let Typed::No { .. } = typed {
                card.not_pressed();
                follower.state().card = card.kept();
            }
            key.done(follower.pressed(typed));
        }
    }
}

impl Follower {
    /// The key that a phone pressed, and the rows on which it did.
    fn look_for_card(
        &self,
        card: &mut TerminalCard,
        asks: Option<Card>,
    ) -> Option<(Key, BTreeMap<u16, String>)> {
        let Some(asks) = asks else {
            // Also when an instance fails, and the next one only says again that the dialog waits.
            card.rests();
            self.state().card = None;
            return None;
        };
        let (rows, typed, stands_since, app_cursor) = {
            let state = self.state();
            let picture = &state.picture;
            let rows = picture.rows(asks.picture, &asks.rows);
            let typed = picture.typed_before(&asks.rows);
            (rows, typed, picture.stands_since(&asks.rows), picture.now().app_cursor)
        };
        // The screen has gone on, and the plugin's next word about it is on its way.
        let Some((_, rows)) = rows.filter(|(then, now)| then == now) else {
            card.turn_away();
            return None;
        };
        let only_back = asks.only_back || terminal_card::buys(&rows, Some(&self.module().manifest));
        // Another question gets another card, so that a phone hears of it, and by its own words.
        if asks.page.is_none() && card.is_another(&asks.text) {
            card.turn_away();
            card.close();
        }
        (card.given, card.says, card.types) = (asks.keys, asks.says, asks.types);
        card.page = asks.page;
        (card.typed, card.stands_since) = (typed, stands_since);
        let module = self.module();
        let name = module.name();
        let key = card.look(&self.cx, &rows, app_cursor, name, Some(&asks.text), only_back);
        self.state().card = card.kept();
        key.map(|key| (key, asks.rows.into_iter().zip(rows).collect()))
    }

    /// What a phone hears of a key on a card.
    fn pressed(&self, typed: Typed) -> Got {
        let module = self.module();
        let name = module.name();
        let (why, text) = match typed {
            Typed::Read => return Got::Done,
            Typed::No { why: Not::Screen } => {
                (Why::NotNow, "The screen changed. Look again.".to_owned())
            }
            Typed::No { why: Not::Desk } => return terminal_card::typed_there(),
            Typed::No { why: Not::Gone } => (Why::Gone, "It isn't waiting any more.".to_owned()),
            Typed::No { why: Not::Stopped } => (Why::NotNow, format!("{name} was stopped.")),
            Typed::No { .. } => {
                (Why::NotNow, format!("{name} can't take that now. Try again in a moment."))
            }
            Typed::Part { .. } | Typed::Unknown => {
                (Why::Unsure, "That may not have arrived. Look in Terminal.".to_owned())
            }
        };
        no(why, &text)
    }
}
