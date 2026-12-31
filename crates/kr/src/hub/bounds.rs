// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! How much of a session goes to a phone. A project can bring any number of commands, a program any
//! title, and when a phone connects it gets all sessions in one frame.

use super::asks::{SPARE, size};
use kr_wire::{Does, InstalledApp, MAX_FRAME, PaletteCommand, Session};
use serde::Serialize;

/// The most that the buttons of a session take in JSON, or the programs to start one with.
const ROOM: usize = 256 * 1024;
/// And the choices of one button.
const CHOICES: usize = 64 * 1024;
/// A press sends the id back, so it is never cut: what has a longer one is left out.
const ID: usize = 512;
/// What a text on a button may have in characters, and a line about the session.
const TEXT: usize = 300;
const LINE: usize = 1000;

/// The first buttons that a phone has room for, and the one that leaves the program.
pub fn buttons(mut all: Vec<PaletteCommand>) -> Vec<PaletteCommand> {
    all.retain(|button| button.id.len() <= ID);
    for button in &mut all {
        [&mut button.name, &mut button.hint, &mut button.icon].into_iter().for_each(text);
        match &mut button.does {
            Does::Pick { choices, now } => {
                choices.retain(|choice| choice.id.len() <= ID);
                let texts = choices.iter_mut().flat_map(|one| [&mut one.name, &mut one.detail]);
                texts.for_each(text);
                first(choices, CHOICES);
                now.take_if(|now| now.len() > ID);
            }
            Does::Fill { hint } => text(hint),
            Does::Run | Does::Unknown => {}
        }
    }
    let quit = all.iter().position(|button| button.icon == "exit");
    let quit = quit.map(|at| (at, all.remove(at)));
    first(&mut all, ROOM - size(&quit));
    if let Some((at, quit)) = quit {
        all.insert(at.min(all.len()), quit);
    }
    all
}

pub fn apps(all: &mut Vec<InstalledApp>) {
    all.retain(|app| app.id.len() <= ID);
    all.iter_mut().flat_map(|app| [&mut app.name, &mut app.hint]).for_each(text);
    first(all, ROOM);
}

pub fn lines(session: &mut Session) {
    let lines = [&mut session.title, &mut session.line, &mut session.detail];
    lines.into_iter().for_each(|line| cut(line, LINE));
}

/// Takes the buttons off the last sessions, until all that is `size` bytes long fits into one frame.
/// Gives those sessions back as they were.
pub fn split_buttons<'a>(
    sessions: impl DoubleEndedIterator<Item = &'a mut Session>,
    size_of_all: usize,
) -> Vec<Session> {
    let mut over = (size_of_all + SPARE).saturating_sub(MAX_FRAME);
    let mut split = Vec::new();
    for session in sessions.rev().filter(|session| !session.commands.is_empty()) {
        if over == 0 {
            break;
        }
        split.push(session.clone());
        // Its brackets stay.
        over = over.saturating_sub(size(&std::mem::take(&mut session.commands)) - 2);
    }
    split
}

fn text(text: &mut String) {
    cut(text, TEXT);
}

fn cut(text: &mut String, most: usize) {
    if let Some((end, _)) = text.char_indices().nth(most) {
        text.truncate(end);
        text.push('…');
    }
}

/// Keeps the first of them that take no more than this room.
fn first<T: Serialize>(all: &mut Vec<T>, mut room: usize) {
    let fits = |one: &&T| {
        room = room.saturating_sub(size(*one) + 1);
        room > 0
    };
    all.truncate(all.iter().take_while(fits).count());
}
