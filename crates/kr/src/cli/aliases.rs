// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr aliases <shell> <history file> [inner]`: what the shell's start script hands over, in the
//! background. The history is read here and only the counts go on. Nothing is printed or logged,
//! because an alias can hold a secret.

use crate::agents::aliases;
use crate::hub::ToMain;
use crate::hub::client::Main;
use crate::shells::Shell;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::process::ExitCode;

/// More than any shell's aliases take.
const PRINTED: u64 = 1 << 20;
/// The end of the history says enough about what a person uses.
const HISTORY: u64 = 1 << 19;

pub fn run(args: &[String]) -> ExitCode {
    let _ = hand_over(args);
    ExitCode::SUCCESS
}

fn hand_over(args: &[String]) -> Option<()> {
    let session = std::env::var("KR_SESSION").ok()?;
    let shell = args.first()?.clone();
    let mut printed = Vec::new();
    std::io::stdin().take(PRINTED).read_to_end(&mut printed).ok()?;
    let history = args.get(1).and_then(|file| end_of(file)).unwrap_or_default();
    // Those from before stand if these can't be read.
    let printed = String::from_utf8_lossy(&printed).into();
    let aliases = aliases::read(&Shell::reading(&shell), printed, history)?;
    let mut main = Main::connect().ok()?;
    // A shell that was started inside the session's own says so.
    let inner = args.get(2).is_some_and(|word| word == "inner");
    main.send(&ToMain::Aliases { session, shell, inner, aliases }).ok()?;
    main.recv().ok()?;
    Some(())
}

fn end_of(file: &str) -> Option<String> {
    let mut file = File::open(file).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(HISTORY))).ok()?;
    let mut end = Vec::new();
    file.take(HISTORY).read_to_end(&mut end).ok()?;
    Some(String::from_utf8_lossy(&end).into_owned())
}
