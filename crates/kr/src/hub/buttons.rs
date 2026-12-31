// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The buttons that a phone shows for what is in front.

use kr_wire::{Does, PaletteCommand, PickChoice};

/// A button that runs when it is tapped.
pub fn button(id: &str, name: &str, hint: &str, icon: &str) -> PaletteCommand {
    PaletteCommand {
        id: id.to_owned(),
        name: name.to_owned(),
        hint: hint.to_owned(),
        icon: icon.to_owned(),
        does: Does::Run,
        order: 0,
        used: 0,
        start: false,
    }
}

/// A button that asks for a line of text first.
pub fn fill(id: &str, name: &str, hint: &str, icon: &str, ask: &str) -> PaletteCommand {
    PaletteCommand { does: Does::Fill { hint: ask.to_owned() }, ..button(id, name, hint, icon) }
}

/// One of the choices of such a button.
pub fn choice(value: &str) -> PickChoice {
    PickChoice { id: value.to_owned(), name: value.to_owned(), detail: String::new() }
}

/// A button that shows choices first.
pub fn pick(
    id: &str,
    name: &str,
    hint: &str,
    icon: &str,
    choices: Vec<PickChoice>,
) -> PaletteCommand {
    PaletteCommand { does: Does::Pick { choices, now: None }, ..button(id, name, hint, icon) }
}

/// The buttons in the order they are given.
pub fn numbered(mut all: Vec<PaletteCommand>) -> Vec<PaletteCommand> {
    for (order, command) in (0..).zip(&mut all) {
        command.order = order;
    }
    all
}
