// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The order of the palette: the pins in the person's order, then what is used most, then the
//! machine's own order, and the hidden ones at the end. Old use counts for less as time goes on, and
//! what ends a program counts as never used. What is only in the whole list comes after what is in
//! the row, so that both begin alike.
//!
//! While a session is open its buttons keep their places, so that a finger finds each one where it
//! was. The order is worked out again when the session is opened, and when another program that we
//! know comes to the front. Until one of them is used, also when a new one comes: many programs know
//! their models only a few seconds after their first buttons, and people want those first.

use crate::session::PaletteEntry;
use kr_wire::PaletteCommand;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

/// What one use adds to a count. More than one, so that halving doesn't forget it at once.
const USE: u32 = 16;
/// How long until what was used counts half.
const HALVE: u64 = 21 * 24 * 60 * 60 * 1000;

type Counts = HashMap<String, u32>;

/// The buttons of one open session, as they were placed.
#[derive(Clone, Debug)]
struct Held {
    /// The program whose buttons these are.
    app: Option<String>,
    /// What had been used on this phone by then.
    counts: Counts,
    /// Where each command came. Once a button was used, one that shows later goes to the end.
    places: HashMap<String, usize>,
    used: bool,
}

/// What this phone remembers about the commands. Kept by the command's id, which names its app.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Order {
    pins: Vec<String>,
    hidden: HashSet<String>,
    counts: Counts,
    /// When the counts were last halved.
    halved: u64,
    /// By machine and session.
    #[serde(skip)]
    held: HashMap<(String, String), Held>,
}

impl Order {
    /// The session was opened: its buttons are placed anew.
    pub(crate) fn open(&mut self, session: &(String, String), at: u64) {
        self.halve(at);
        self.held.remove(session);
    }

    /// The palette of a session that has `app` in front, `None` for a program that we don't know.
    pub(crate) fn entries(
        &mut self,
        session: (String, String),
        app: Option<&str>,
        commands: &[PaletteCommand],
    ) -> Vec<PaletteEntry> {
        let fresh = || Held {
            app: app.map(str::to_owned),
            counts: self.counts.clone(),
            places: HashMap::new(),
            used: false,
        };
        let held = match self.held.entry(session) {
            Entry::Vacant(free) => free.insert(fresh()),
            Entry::Occupied(held) => {
                let held = held.into_mut();
                // A command in a shell is in front for a moment, and the shell's buttons stay.
                if app.is_some() && app != held.app.as_deref() {
                    *held = fresh();
                }
                held
            }
        };
        if !held.used && commands.iter().any(|command| !held.places.contains_key(&command.id)) {
            held.places.clear();
        }
        let mut new: Vec<&PaletteCommand> =
            commands.iter().filter(|command| !held.places.contains_key(&command.id)).collect();
        new.sort_by_key(|command| {
            // Until it was used here, what the machine knows.
            let count = held.counts.get(&command.id).copied();
            let count = count.unwrap_or_else(|| command.used.saturating_mul(USE));
            // What ends the program is used once each time, and would be under the thumb at the next.
            let count = if command.icon == "exit" { 0 } else { count };
            (std::cmp::Reverse(count), command.order)
        });
        for command in new {
            held.places.insert(command.id.clone(), held.places.len());
        }
        let mut entries: Vec<PaletteEntry> = commands
            .iter()
            .map(|command| {
                let pinned = self.pins.contains(&command.id);
                // Aliases and skills are many: in the row once they are pinned or used.
                let skill = command.id.split('/').nth(1) == Some("skill");
                let many = command.id.starts_with("alias/") || skill;
                PaletteEntry {
                    pinned,
                    hidden: self.hidden.contains(&command.id),
                    row: !many || command.start || pinned || held.counts.contains_key(&command.id),
                    command: command.clone(),
                }
            })
            .collect();
        entries.sort_by_key(|entry| {
            let id = &entry.command.id;
            let pin = self.pins.iter().position(|pin| pin == id).unwrap_or(usize::MAX);
            // Offered for this moment only, so it shows first and not at the end of the row.
            let waits = matches!(does(id), Some("stop" | "save-open"));
            (entry.hidden, !waits, pin, !entry.row, held.places.get(id).copied())
        });
        entries
    }

    /// How much a command was used on this phone, 0 for never.
    pub(crate) fn count(&self, command: &str) -> u32 {
        self.counts.get(command).copied().unwrap_or(0)
    }

    /// A button of this open session was used, so from now on all of them stay where they are.
    pub(crate) fn stay(&mut self, session: &(String, String)) {
        if let Some(held) = self.held.get_mut(session) {
            held.used = true;
        }
    }

    /// Counts one use. `before` is what the machine knows of earlier ones.
    pub(crate) fn used(&mut self, command: &str, before: u32, at: u64) {
        self.halve(at);
        let first = before.saturating_mul(USE);
        let count = self.counts.entry(command.to_owned()).or_insert(first);
        *count = count.saturating_add(USE);
    }

    fn halve(&mut self, at: u64) {
        if self.halved == 0 {
            self.halved = at;
        }
        let times = at.saturating_sub(self.halved) / HALVE;
        if times > 0 {
            self.halved += times * HALVE;
            let times = times.min(31) as u32;
            self.counts.values_mut().for_each(|count| *count >>= times);
            self.counts.retain(|_, count| *count > 0);
        }
    }

    pub(crate) fn pin(&mut self, command: String, pinned: bool) {
        self.pins.retain(|pin| *pin != command);
        if pinned {
            self.hidden.remove(&command);
            self.pins.push(command);
        }
    }

    pub(crate) fn move_pin(&mut self, command: &str, to: usize) {
        if let Some(from) = self.pins.iter().position(|pin| pin == command) {
            let pin = self.pins.remove(from);
            self.pins.insert(to.min(self.pins.len()), pin);
        }
    }

    pub(crate) fn hide(&mut self, command: String, hidden: bool) {
        if hidden {
            self.pins.retain(|pin| *pin != command);
            self.hidden.insert(command);
        } else {
            self.hidden.remove(&command);
        }
    }
}

/// What a button does in every program that has it, by the second part of its id: "codex/stop". None
/// for an alias, whose name is the person's own.
pub(crate) fn does(id: &str) -> Option<&str> {
    id.split_once('/').filter(|(of, _)| *of != "alias").map(|(_, does)| does)
}

#[cfg(test)]
mod tests {
    use super::{HALVE, Order};
    use kr_wire::{Does, PaletteCommand};

    fn command(id: &str, order: u32, used: u32) -> PaletteCommand {
        let name = id.to_owned();
        let (hint, icon) = Default::default();
        let (id, start) = (name.clone(), false);
        PaletteCommand { id, name, hint, icon, does: Does::Run, order, used, start }
    }

    fn ids(order: &mut Order, app: Option<&str>, commands: &[PaletteCommand]) -> Vec<String> {
        let entries = order.entries(session(), app, commands);
        entries.into_iter().map(|e| e.command.id).collect()
    }

    fn session() -> (String, String) {
        ("m".into(), "s".into())
    }

    #[test]
    fn pins_then_the_most_used_then_the_machines_order_then_hidden() {
        let commands = ["a", "b", "c", "d", "e"].map(|id| command(id, 0, 0));
        let mut order = Order::default();
        for (command, at) in [("c", 1), ("e", 2), ("e", 3), ("c", 4), ("c", 5)] {
            order.used(command, 0, at);
        }
        order.pin("d".into(), true);
        order.pin("b".into(), true);
        order.move_pin("b", 0);
        order.hide("a".into(), true);
        assert_eq!(ids(&mut order, None, &commands), ["b", "d", "c", "e", "a"]);
    }

    #[test]
    fn old_use_counts_for_less_and_the_order_waits_for_the_next_opening() {
        let commands = [command("often-once", 0, 0), command("lately", 1, 0)];
        let mut order = Order::default();
        (0..3).for_each(|_| order.used("often-once", 0, 1));
        order.open(&session(), 2);
        assert_eq!(ids(&mut order, Some("shell"), &commands), ["often-once", "lately"]);
        (0..2).for_each(|_| order.used("lately", 0, 1 + 2 * HALVE));
        // What is on screen stays where it was.
        assert_eq!(ids(&mut order, Some("shell"), &commands), ["often-once", "lately"]);
        order.open(&session(), 2 + 2 * HALVE);
        assert_eq!(ids(&mut order, Some("shell"), &commands), ["lately", "often-once"]);
    }

    #[test]
    fn buttons_keep_their_places_until_another_program_is_in_front() {
        let mut order = Order::default();
        let shell = [command("ls", 0, 0), command("git", 1, 0)];
        assert_eq!(ids(&mut order, Some("shell"), &shell), ["ls", "git"]);
        order.used("git", 0, 1);
        order.stay(&session());
        // What `git` runs is in front for a moment, and then the shell again.
        assert_eq!(ids(&mut order, None, &shell), ["ls", "git"]);
        assert_eq!(ids(&mut order, Some("shell"), &shell), ["ls", "git"]);
        // What shows later goes to the end, wherever the machine counts it.
        let more = [command("ls", 0, 0), command("cd", 0, 9), command("git", 1, 0)];
        assert_eq!(ids(&mut order, Some("shell"), &more), ["ls", "git", "cd"]);
        assert_eq!(ids(&mut order, Some("claude"), &[command("mode", 0, 0)]), ["mode"]);
        assert_eq!(ids(&mut order, Some("shell"), &more), ["cd", "git", "ls"]);
    }

    #[test]
    fn what_comes_before_the_first_use_gets_the_place_that_is_its_own() {
        let mut order = Order::default();
        let first = [command("codex/usage", 5, 0), command("codex/init", 6, 0)];
        assert_eq!(ids(&mut order, Some("codex"), &first), ["codex/usage", "codex/init"]);
        let all = [&[command("codex/model", 0, 0)], &first[..]].concat();
        let shown = ["codex/model", "codex/usage", "codex/init"];
        assert_eq!(ids(&mut order, Some("codex"), &all), shown);
        // One that goes away moves nothing, and has its place again when it comes back.
        assert_eq!(ids(&mut order, Some("codex"), &first), ["codex/usage", "codex/init"]);
        assert_eq!(ids(&mut order, Some("codex"), &all), shown);
        order.stay(&session());
        let more = [&[command("codex/plan", 0, 0)], &all[..]].concat();
        let shown = [&shown[..], &["codex/plan"]].concat();
        assert_eq!(ids(&mut order, Some("codex"), &more), shown);
        // Another program's buttons begin anew.
        assert_eq!(ids(&mut order, Some("nano"), &[command("nano/exit", 9, 0)]), ["nano/exit"]);
        let two = [command("nano/save", 1, 0), command("nano/exit", 9, 0)];
        assert_eq!(ids(&mut order, Some("nano"), &two), ["nano/save", "nano/exit"]);
    }

    #[test]
    fn what_is_offered_for_this_moment_comes_first_whenever_it_comes() {
        let mut order = Order::default();
        let rest = [command("codex/model", 0, 9), command("codex/skill/stop", 1, 0)];
        ids(&mut order, Some("codex"), &rest);
        let asks =
            [&rest[..], &[command("codex/stop", 0, 0), command("alias/stop", 0, 0)]].concat();
        let shown = ids(&mut order, Some("codex"), &asks);
        assert_eq!(shown[..2], ["codex/stop", "codex/model"]);

        ids(&mut order, Some("editor"), &[command("editor/exit", 0, 9)]);
        let saves = [command("editor/exit", 0, 9), command("editor/save-open", 1, 0)];
        assert_eq!(ids(&mut order, Some("editor"), &saves), ["editor/save-open", "editor/exit"]);
    }

    #[test]
    fn what_ends_the_program_never_comes_to_the_front_by_its_use() {
        let exit = |used| PaletteCommand { icon: "exit".into(), ..command("nano/exit", 1, used) };
        let commands = [command("nano/save", 0, 0), exit(9), command("nano/find", 2, 0)];
        let mut order = Order::default();
        (0..3).for_each(|_| order.used("nano/exit", 9, 1));
        assert_eq!(
            ids(&mut order, Some("nano"), &commands),
            ["nano/save", "nano/exit", "nano/find"]
        );
        order.used("nano/find", 0, 1);
        order.open(&session(), 2);
        assert_eq!(
            ids(&mut order, Some("nano"), &commands),
            ["nano/find", "nano/save", "nano/exit"]
        );
    }

    #[test]
    fn an_alias_is_in_the_row_once_it_is_used_and_starts_from_its_history() {
        let commands = [command("alias/gs", 0, 0), command("alias/ll", 1, 5)];
        let mut order = Order::default();
        let row = |order: &mut Order| {
            let entries = order.entries(session(), Some("shell"), &commands);
            entries.into_iter().map(|e| (e.command.id, e.row)).collect::<Vec<_>>()
        };
        assert_eq!(row(&mut order), [("alias/ll".into(), false), ("alias/gs".into(), false)]);
        order.used("alias/gs", 0, 1);
        order.open(&session(), 2);
        // The whole list begins with what is in the row.
        assert_eq!(row(&mut order), [("alias/gs".into(), true), ("alias/ll".into(), false)]);
    }

    #[test]
    fn a_skill_is_in_the_row_once_it_is_used() {
        let commands = [command("codex/new", 0, 0), command("codex/skill/notes", 1, 0)];
        let mut order = Order::default();
        let row = |order: &mut Order| {
            let entries = order.entries(session(), Some("codex"), &commands);
            entries.into_iter().map(|e| e.row).collect::<Vec<_>>()
        };
        assert_eq!(row(&mut order), [true, false]);
        order.used("codex/skill/notes", 0, 1);
        order.open(&session(), 2);
        assert_eq!(row(&mut order), [true, true]);
    }
}
