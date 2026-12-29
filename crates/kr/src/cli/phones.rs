// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr pair` and `kr remove`. The main process has the connection, so it does both.

use super::out::clean;
use super::status;
use crate::hub::client::Main;
use crate::hub::{FromMain, ToMain, now};
use crate::link;
use kr_wire::Phone;
use std::process::ExitCode;
use tokio::sync::mpsc;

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
    main.send(&ToMain::Pair)?;
    main.wait_for(None)?;
    let (send, news) = mpsc::channel(16);
    let (say, mut said) = mpsc::channel(1);
    // Ends with the process, or when the main process has nothing more to say.
    std::thread::spawn(move || {
        while let Ok(FromMain::Pair { news }) = main.recv() {
            let Ok(news) = serde_json::from_value::<link::PairNews>(news) else { continue };
            let asks = matches!(news, link::PairNews::Compare { .. });
            if send.blocking_send(news).is_err() {
                break;
            }
            // The person answers first: the connection takes one side at a time.
            if asks {
                let Some(yes) = said.blocking_recv() else { break };
                if main.send(&ToMain::Confirm { yes }).is_err() {
                    break;
                }
            }
        }
    });
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    Ok(runtime.block_on(link::show_pairing(news, say)))
}

pub fn remove(args: &[String]) -> ExitCode {
    let wanted = args.join(" ").trim().to_lowercase();
    let phones = match status::fetch() {
        Ok(status) => status.phones,
        Err(error) => {
            eprintln!("{error:#}");
            return ExitCode::FAILURE;
        }
    };
    let found = find(&phones, &wanted);
    let [at] = found[..] else {
        if phones.is_empty() {
            eprintln!("No phone can get in, so there is nothing to remove.");
            return ExitCode::FAILURE;
        }
        let mut show: Vec<usize> = (0..phones.len()).collect();
        if wanted.is_empty() {
            eprintln!("Say which phone by its number, for example kr remove 1.");
        } else if found.is_empty() {
            eprintln!("There is no phone {}.", clean(&wanted));
        } else {
            let first = found[0] + 1;
            eprintln!(
                "Several phones fit {}. Say which by its number, for example kr remove {first}.",
                clean(&wanted)
            );
            show = found;
        }
        eprint!("{}", status::phone_rows(&phones, &show, now(), false));
        return ExitCode::FAILURE;
    };
    let phone = &phones[at];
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

/// Which phones are meant: the one with this number, or else this id, or else this name, or else
/// those with this in their name.
fn find(phones: &[Phone], wanted: &str) -> Vec<usize> {
    if let Ok(number) = wanted.parse::<usize>()
        && (1..=phones.len()).contains(&number)
    {
        return vec![number - 1];
    }
    let tries: [fn(&str, &str, &str) -> bool; 3] = [
        |id, _, wanted| id == wanted,
        |_, name, wanted| name == wanted,
        |_, name, wanted| name.contains(wanted),
    ];
    let fitting = |fits: fn(&str, &str, &str) -> bool| {
        let fits =
            |phone: &Phone| fits(&phone.id.to_lowercase(), &phone.name.to_lowercase(), wanted);
        (0..phones.len()).filter(|&at| fits(&phones[at])).collect::<Vec<_>>()
    };
    let found = tries.into_iter().map(fitting).find(|found| !found.is_empty());
    found.filter(|_| !wanted.is_empty()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phones_of_the_same_name_go_by_their_numbers() {
        let phone = |id: &str, name: &str| Phone {
            id: id.to_owned(),
            name: name.to_owned(),
            paired: 0,
            seen: None,
            here: false,
            this: false,
        };
        let phones = [phone("a1", "iPhone"), phone("b2", "iPhone"), phone("c3", "iPhone mini")];
        assert_eq!(find(&phones, "iphone"), [0, 1]);
        assert_eq!(find(&phones, "2"), [1]);
        assert_eq!(find(&phones, "b2"), [1]);
        assert_eq!(find(&phones, "mini"), [2]);
        assert_eq!(find(&phones, ""), [0usize; 0]);
        assert_eq!(find(&phones, "4"), [0usize; 0]);
    }
}
