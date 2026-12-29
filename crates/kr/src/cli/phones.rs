// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr pair` and `kr remove`. The main process has the connection, so it does both.

use super::out::clean;
use super::status;
use crate::hub::client::Main;
use crate::hub::{FromMain, ToMain};
use crate::link;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// How long a main process that was just started may take to be reachable.
const CONNECTING: Duration = Duration::from_secs(30);

pub fn pair() -> ExitCode {
    match paired() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("A phone can't be added right now. {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn paired() -> anyhow::Result<ExitCode> {
    // Before a code is made: it is only for somebody who looks at it.
    if !link::can_show() {
        eprintln!("Type kr pair in a terminal window.");
        return Ok(ExitCode::FAILURE);
    }
    let mut main = Main::start()?;
    let asked = Instant::now();
    // Right after the install it may still be getting its connection, and says nothing until then.
    let mut answer = loop {
        main.send(&ToMain::Pair)?;
        main.wait_for(None)?;
        match main.recv()? {
            FromMain::Nothing if asked.elapsed() < CONNECTING => {
                std::thread::sleep(Duration::from_millis(200));
            }
            FromMain::Nothing => anyhow::bail!("It has no connection yet. Try again in a minute."),
            answer => break Ok(answer),
        }
    };
    let (send, news) = mpsc::channel(16);
    // Ends with the process, or when the main process has nothing more to say.
    std::thread::spawn(move || {
        while let Ok(FromMain::Pair { news }) = answer {
            answer = main.recv();
            let Ok(news) = serde_json::from_value(news) else { continue };
            if send.blocking_send(news).is_err() {
                break;
            }
        }
    });
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    Ok(runtime.block_on(link::show_pairing(news)))
}

pub fn remove(args: &[String]) -> ExitCode {
    let wanted = args.join(" ").to_lowercase();
    let phones = match status::fetch() {
        Ok(status) => status.phones,
        Err(error) => {
            eprintln!("KalaReach is off. {error:#}");
            return ExitCode::FAILURE;
        }
    };
    let found: Vec<_> = phones
        .iter()
        .filter(|phone| {
            !wanted.is_empty()
                && (phone.id.to_lowercase() == wanted
                    || phone.name.to_lowercase().contains(&wanted))
        })
        .collect();
    let [phone] = found[..] else {
        if phones.is_empty() {
            eprintln!("No phone can get in, so there is nothing to remove.");
        } else {
            let names: Vec<String> = phones.iter().map(|phone| clean(&phone.name)).collect();
            eprintln!("Say which phone, for example kr remove \"{}\".", names[0]);
            eprintln!("These can get in: {}.", names.join(", "));
        }
        return ExitCode::FAILURE;
    };
    let removed = Main::start()
        .and_then(|mut main| Ok(main.ask(&ToMain::Remove { phone: phone.id.clone() })?));
    match removed {
        Ok(FromMain::Removed { phone: Some(phone) }) => {
            println!("Removed {}. It can't get in any more.", clean(&phone.name));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!(
                "{} couldn't be removed. Type kr status to see who can get in.",
                clean(&phone.name)
            );
            ExitCode::FAILURE
        }
    }
}
