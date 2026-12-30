// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr hook <plugin>`: passes on what a program gave its hook and prints what comes back. Whatever
//! goes wrong, it prints nothing and succeeds, so the agent goes on as if KalaReach weren't there.

use super::hook_rules::{self, Step};
use crate::hub::client::Main;
use crate::hub::{FromMain, ToMain, now};
use crate::{plugins, system};
use serde_json::Value;
use std::io::{Read, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};

/// How long it tries to reach a main process that went away while it waited, for an update for
/// example. A question that was asked must not get lost.
const AGAIN: Duration = Duration::from_secs(60);
/// How long it tries that for a question that no main process has yet. One may start anew just now,
/// or not come to greet on a busy computer.
const FIRST: Duration = Duration::from_secs(10);
/// How long it waits for the main process when nobody has to decide anything.
const QUICK: Duration = Duration::from_secs(3);
/// No agent gives a hook more than this. It fits into one frame.
const MOST: u64 = 4 * 1024 * 1024;
/// Between two tries.
const PAUSE: Duration = Duration::from_millis(300);
/// A main process that hangs up this often right after the question won't answer it.
const HUNG_UP: u32 = 5;

pub fn run(args: &[String]) -> ExitCode {
    let _ = pass_on(args);
    ExitCode::SUCCESS
}

fn pass_on(args: &[String]) -> Option<()> {
    let since = now();
    let agent = args.first()?.clone();
    // Outside a session there is nothing to tell.
    let session = std::env::var("KR_SESSION").ok()?;
    let mut event = String::new();
    std::io::stdin().take(MOST).read_to_string(&mut event).ok()?;
    let mut event: Value = serde_json::from_str(&event).ok()?;
    let id: String = system::random::<16>().iter().map(|byte| format!("{byte:02x}")).collect();
    let plugin = plugins::with_id(&agent);
    let (step, about) = match plugin.as_ref().and_then(|plugin| plugin.hooks.as_ref()) {
        Some(rules) => {
            let (step, about) = hook_rules::read(rules, &id, &event, since)?;
            (step, Some(Box::new(about)))
        }
        None => (Step::Pass { wait: true, then: None }, None),
    };
    // Without a main process, the agent goes on as if KalaReach weren't there. A question that got
    // lost here would never come to a phone, so for that it tries longer.
    let mut main = match about.as_ref().is_some_and(|about| about.waits) {
        true => reach(FIRST)?,
        false => Main::connect().ok()?,
    };
    let panes_of = plugins::panes_of();
    if let Some(about) = about.as_ref().filter(|about| about.waits) {
        hook_rules::say_as_before(&mut event, about, panes_of.as_deref());
    }
    let question = ToMain::Hook { agent, session, id, event, about, panes_of };
    let (wait, then) = match step {
        Step::Tell => return main.send(&question).ok(),
        Step::Pass { wait, then } => (wait, then),
    };
    if !wait {
        // It waits for the word back, so that what hooks tell arrives in their order.
        main.wait_for(Some(QUICK)).ok()?;
        main.send(&question).ok()?;
        // Whoever looks for its questions on a phone won't find them if the session isn't there or
        // nothing answers, so it isn't told that.
        if !matches!(main.recv(), Ok(FromMain::Nothing | FromMain::Print { .. })) {
            return Some(());
        }
        return then.map_or(Some(()), |value| print(&value));
    }
    let mut hung_up = 0;
    while hung_up < HUNG_UP {
        let asked = Instant::now();
        if main.send(&question).and_then(|()| main.wait_for(None)).is_ok() {
            match main.recv() {
                Ok(FromMain::Print { value }) => {
                    print(&value)?;
                    // Only now does the agent have it.
                    return main.send(&ToMain::Printed).ok();
                }
                Ok(_) => return Some(()),
                Err(_) => {}
            }
        }
        if asked.elapsed() < Duration::from_secs(1) {
            hung_up += 1;
        }
        std::thread::sleep(PAUSE);
        main = reach(AGAIN)?;
    }
    None
}

fn print(value: &Value) -> Option<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{value}").and_then(|()| out.flush()).ok()
}

/// Connects to the main process, which may be away for a moment or slow to greet.
fn reach(within: Duration) -> Option<Main> {
    let start = Instant::now();
    loop {
        let left = within.checked_sub(start.elapsed()).filter(|left| !left.is_zero())?;
        if let Ok(main) = Main::greeted(left) {
            return Some(main);
        }
        // After `kr stop` it won't come back, and the agent asks at the desk at once.
        if system::switched_off() {
            return None;
        }
        std::thread::sleep(PAUSE);
    }
}
