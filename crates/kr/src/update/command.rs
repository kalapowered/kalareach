// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr update`: looks now and says what happened.

use super::install::{Outcome, install_newest};
use super::{VERSION, fetch, run, state, versions};
use std::process::ExitCode;
use std::time::Duration;

pub const HELP: &str = "\
kr update            get the newest version now
kr update --test     also get test versions, which are newer and less tried
kr update --stable   go back to the tried versions
kr update --details  say where versions come from";

pub fn command(args: &[String]) -> ExitCode {
    let mut quiet = false;
    let mut details = false;
    let mut test = None;
    for arg in args {
        match arg.as_str() {
            "--quiet" => quiet = true,
            "--details" => details = true,
            "--test" => test = Some(true),
            "--stable" => test = Some(false),
            _ => {
                println!("{HELP}");
                return ExitCode::FAILURE;
            }
        }
    }
    let say = |line: &str| {
        if !quiet {
            println!("{line}");
        }
    };
    // As root in a person's folder it would leave files and a main process that aren't theirs.
    if crate::setup::under_sudo() {
        say("Run this again without sudo, so that KalaReach belongs to you.");
        return ExitCode::FAILURE;
    }
    if !super::RELEASED {
        say("This copy of KalaReach was built from source, so updates are off.");
        return ExitCode::FAILURE;
    }
    if !versions::running_installed() {
        say("This copy of KalaReach wasn't installed, so it doesn't update itself.");
        say(&format!("Install it with: {}", kr_brand::INSTALL));
        return ExitCode::FAILURE;
    }
    if let Some(test) = test {
        if let Err(error) = state::change(|state| {
            state.test = test;
            state.chosen = test;
        }) {
            say(&format!("Couldn't save the setting: {error}"));
            return ExitCode::FAILURE;
        }
        say(if test {
            "This computer now gets test versions too."
        } else {
            "This computer now gets only the tried versions."
        });
    }
    let before = versions::installed();
    // A person who asks gets another try at once.
    if !quiet {
        let _ = state::change(|state| state.failed = None);
    }
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| {
            runtime.block_on(async {
                // New and changed plugins come between versions, whatever happens to the version.
                // Under the updates' lock, so that two looks don't write over each other and
                // nothing is written while KalaReach is taken off. Whoever has it looks too.
                if let Ok(Some(_lock)) = versions::lock_updates()
                    && let Err(error) = newest_plugins().await
                    && details
                {
                    say(&format!("No new plugins: {error:#}"));
                }
                let first = install_newest().await?;
                // A look in the background leaves it to whoever is at it.
                if quiet || !matches!(first, Outcome::Busy) {
                    return Ok(first);
                }
                // The main process looks as it starts, so it may well be at it.
                say("KalaReach is updating already. Waiting for it...");
                wait_for_the_other().await
            })
        });
    // Another process may have done it while this one waited.
    let result = result.map(|outcome| match (outcome, &before, versions::installed()) {
        (Outcome::Newest(_), Some(before), Some(now)) if *before != now => {
            Outcome::Updated { from: before.clone(), to: now }
        }
        (outcome, ..) => outcome,
    });
    let code = match result {
        Ok(Outcome::Newest(current)) => {
            say(&format!("You have the newest version ({current})."));
            ExitCode::SUCCESS
        }
        Ok(Outcome::Updated { from, to }) => {
            say(&format!("Updated KalaReach from {from} to {to}. Open sessions keep running."));
            match run::main_process() {
                Some(main) => run::ask(main),
                // It may be down because of the old version. The new one gets its chance now.
                None => drop(crate::system::ensure_main()),
            }
            ExitCode::SUCCESS
        }
        Ok(Outcome::Skipped { newest, kept }) => {
            say(&format!("Version {newest} didn't work on this computer, so you stay on {kept}."));
            ExitCode::SUCCESS
        }
        Ok(Outcome::Busy) => {
            say("KalaReach is still updating. Type kr update --details in a while.");
            ExitCode::FAILURE
        }
        Err(error) => {
            say(&format!("No update: {error}"));
            if details {
                say(&format!("{error:#}"));
            } else {
                say("Your version keeps working. `kr update --details` says more.");
            }
            ExitCode::FAILURE
        }
    };
    // A new version doesn't switch it on.
    if crate::system::switched_off() {
        say(crate::system::OFF);
    }
    if details {
        let installed = versions::installed().unwrap_or_else(|| VERSION.to_owned());
        let channel = state::load().channel();
        say(&format!(
            "{installed} is installed. It takes {channel} versions from {}.",
            fetch::downloads()
        ));
    }
    code
}

async fn newest_plugins() -> anyhow::Result<()> {
    let client = crate::web::client()?;
    crate::plugins::list::fetch(&client, state::load().channel()).await
}

async fn wait_for_the_other() -> anyhow::Result<Outcome> {
    let mut outcome = Outcome::Busy;
    for _ in 0..120 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        outcome = install_newest().await?;
        if !matches!(outcome, Outcome::Busy) {
            break;
        }
    }
    Ok(outcome)
}
