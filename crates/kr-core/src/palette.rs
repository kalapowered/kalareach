// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The order of the palette: the pins in the person's order, then what is used most, then the
//! machine's own order, and the hidden ones at the end. Old use counts for less as time goes on.
//! What is on screen keeps its order: a new one shows the next time the palette is opened.

use crate::session::PaletteEntry;
use kr_wire::PaletteCommand;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// What one use adds to a count. More than one, so that halving doesn't forget it at once.
const USE: u32 = 16;
/// How long until what was used counts half.
const HALVE: u64 = 21 * 24 * 60 * 60 * 1000;

type Counts = HashMap<String, u32>;

/// What this phone remembers about the commands. Kept by the command's id, which names its app.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Order {
    pins: Vec<String>,
    hidden: HashSet<String>,
    counts: Counts,
    /// When the counts were last halved.
    halved: u64,
    /// The counts as they were when the palette of a session was last opened.
    #[serde(skip)]
    opened: HashMap<(String, String), Counts>,
}

impl Order {
    /// From now on the palette of this session, by machine and id, has the order of this moment.
    pub(crate) fn open(&mut self, session: (String, String), at: u64) {
        self.halve(at);
        self.opened.insert(session, self.counts.clone());
    }

    pub(crate) fn entries(
        &self,
        session: &(String, String),
        commands: &[PaletteCommand],
    ) -> Vec<PaletteEntry> {
        let counts = self.opened.get(session).unwrap_or(&self.counts);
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
                    row: !many || command.start || pinned || counts.contains_key(&command.id),
                    command: command.clone(),
                }
            })
            .collect();
        entries.sort_by_key(|entry| {
            let command = &entry.command;
            let pin = self.pins.iter().position(|pin| *pin == command.id).unwrap_or(usize::MAX);
            // Until it was used here, what the machine knows.
            let count = counts.get(&command.id).copied();
            let count = count.unwrap_or_else(|| command.used.saturating_mul(USE));
            (entry.hidden, pin, std::cmp::Reverse(count), command.order)
        });
        entries
    }

    /// How much a command was used on this phone, 0 for never.
    pub(crate) fn count(&self, command: &str) -> u32 {
        self.counts.get(command).copied().unwrap_or(0)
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

    fn ids(order: &Order, commands: &[PaletteCommand]) -> Vec<String> {
        let entries = order.entries(&session(), commands);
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
        assert_eq!(ids(&order, &commands), ["b", "d", "c", "e", "a"]);
    }

    #[test]
    fn old_use_counts_for_less_and_the_order_waits_for_the_next_opening() {
        let commands = [command("often-once", 0, 0), command("lately", 1, 0)];
        let mut order = Order::default();
        (0..3).for_each(|_| order.used("often-once", 0, 1));
        order.open(session(), 2);
        (0..2).for_each(|_| order.used("lately", 0, 1 + 2 * HALVE));
        // What is on screen stays where it was.
        assert_eq!(ids(&order, &commands), ["often-once", "lately"]);
        order.open(session(), 2 + 2 * HALVE);
        assert_eq!(ids(&order, &commands), ["lately", "often-once"]);
    }

    #[test]
    fn an_alias_is_in_the_row_once_it_is_used_and_starts_from_its_history() {
        let commands = [command("alias/gs", 0, 0), command("alias/ll", 1, 5)];
        let mut order = Order::default();
        let row = |order: &Order| {
            let entries = order.entries(&session(), &commands);
            entries.into_iter().map(|e| (e.command.id, e.row)).collect::<Vec<_>>()
        };
        assert_eq!(row(&order), [("alias/ll".into(), false), ("alias/gs".into(), false)]);
        order.used("alias/gs", 0, 1);
        assert_eq!(row(&order), [("alias/ll".into(), false), ("alias/gs".into(), true)]);
    }

    #[test]
    fn a_skill_is_in_the_row_once_it_is_used() {
        let commands = [command("codex/new", 0, 0), command("codex/skill/notes", 1, 0)];
        let mut order = Order::default();
        let row = |order: &Order| {
            let entries = order.entries(&session(), &commands);
            entries.into_iter().map(|e| e.row).collect::<Vec<_>>()
        };
        assert_eq!(row(&order), [true, false]);
        order.used("codex/skill/notes", 0, 1);
        assert_eq!(row(&order), [true, true]);
    }
}
