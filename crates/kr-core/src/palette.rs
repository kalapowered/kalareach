// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The order of the palette: the pins in the person's order, then what was used last, then the
//! machine's own order, and the hidden ones at the end.

use crate::session::PaletteEntry;
use kr_wire::PaletteCommand;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// What this phone remembers about the commands. Kept by the command's id, which names its app.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Order {
    pins: Vec<String>,
    hidden: HashSet<String>,
    used: HashMap<String, u64>,
}

impl Order {
    pub(crate) fn entries(&self, commands: &[PaletteCommand]) -> Vec<PaletteEntry> {
        let mut entries: Vec<PaletteEntry> = commands
            .iter()
            .map(|command| PaletteEntry {
                pinned: self.pins.contains(&command.id),
                hidden: self.hidden.contains(&command.id),
                command: command.clone(),
            })
            .collect();
        entries.sort_by_key(|entry| {
            let id = &entry.command.id;
            let pin = self.pins.iter().position(|pin| pin == id).unwrap_or(usize::MAX);
            let used = self.used.get(id).copied().unwrap_or(0);
            (entry.hidden, pin, std::cmp::Reverse(used), entry.command.order)
        });
        entries
    }

    pub(crate) fn used(&mut self, command: &str, at: u64) {
        self.used.insert(command.to_owned(), at);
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
    use super::Order;
    use kr_wire::{Does, PaletteCommand};

    fn command(id: &str, order: u32) -> PaletteCommand {
        let name = id.to_owned();
        let (hint, icon) = Default::default();
        PaletteCommand { id: name.clone(), name, hint, icon, does: Does::Run, order }
    }

    #[test]
    fn pins_then_recent_then_the_machines_order_then_hidden() {
        let commands = [command("a", 0), command("b", 1), command("c", 2), command("d", 3)];
        let mut order = Order::default();
        order.used("c", 5);
        order.pin("d".into(), true);
        order.pin("b".into(), true);
        order.move_pin("b", 0);
        order.hide("a".into(), true);
        let ids: Vec<String> = order.entries(&commands).into_iter().map(|e| e.command.id).collect();
        assert_eq!(ids, ["b", "d", "c", "a"]);
    }
}
