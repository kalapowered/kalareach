// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr sign-in` and `kr sign-out`. Signing in is never needed: the code from `kr pair` does all.

use super::{out, phones, status};
use crate::hub::client::Main;
use crate::hub::{FromMain, ToMain};
use crate::link;
use kr_wire::{Got, Why};
use std::io::{Write, stdin, stdout};
use std::process::ExitCode;
use std::time::Duration;

/// `kr sign-in [address]`. `--setup` is the last step of the install, where Enter skips it. While
/// no phone can get in yet, both go on to the code that one can scan.
pub fn sign_in(args: &[String]) -> ExitCode {
    let setup = args.iter().any(|arg| arg == "--setup");
    let email = args.iter().find(|arg| !arg.starts_with('-')).cloned();
    if !link::can_show() {
        eprintln!("Type kr sign-in in a terminal window.");
        return ExitCode::FAILURE;
    }
    let goes_on = signed_in(email, setup).unwrap_or_else(|error| {
        eprintln!("Signing in didn't work. {error:#}");
        // The install ends with the code all the same.
        setup
    });
    if !goes_on {
        return ExitCode::FAILURE;
    }
    let status = status::fetch().ok();
    let account = status.as_ref().and_then(|status| status.account.as_deref());
    if let Some(email) = account {
        println!("Signed in as {}.", out::clean(email));
    }
    // A phone that is in already has this computer, and nobody asked to add another one.
    if status.as_ref().is_none_or(|status| status.phones.is_empty()) {
        return phones::pair();
    }
    if account.is_some() {
        print!("This computer shows up in the app by itself. ");
    }
    println!("Type kr pair to add another phone.");
    ExitCode::SUCCESS
}

/// Whether to go on, signed in or, in an install, without.
fn signed_in(email: Option<String>, setup: bool) -> anyhow::Result<bool> {
    if status::fetch()?.account.is_some() {
        return Ok(true);
    }
    let question = if setup {
        "\nSign in with your email address, so that your phone finds this computer.\n\
         Your address, or just Enter to skip: "
    } else {
        "Your email address: "
    };
    let email = match email {
        Some(email) => email,
        None => typed(question)?,
    };
    if email.is_empty() {
        return Ok(setup);
    }
    let mut main = Main::start()?;
    match asked(&mut main, &ToMain::SignIn { email: email.clone() })? {
        Got::Done => {}
        Got::No { failure } => anyhow::bail!("{}", failure.text),
        _ => anyhow::bail!("This version of kr can't read the answer."),
    }
    loop {
        let code = typed(&format!("We sent a code to {email}. Type it here: "))?;
        if code.is_empty() {
            println!("Not signed in.");
            return Ok(setup);
        }
        let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        let to = |alone| ToMain::SignInCode { email: email.clone(), code: code.clone(), alone };
        let got = match step(&mut main, &to(false))? {
            Some(got) => got,
            // The account is full, maybe by somebody who had the mail once.
            None => {
                // Only what is typed after the question counts.
                crate::system::forget_typed();
                let answer = typed(
                    "This account is full. Sign everything else out and carry on here? [y/N] ",
                )?;
                if !answer.eq_ignore_ascii_case("y") && !answer.eq_ignore_ascii_case("yes") {
                    println!("Not signed in.");
                    return Ok(setup);
                }
                asked(&mut main, &to(true))?
            }
        };
        match got {
            Got::Done => break,
            Got::No { failure } if failure.why == Why::NotNow => println!("{}", failure.text),
            Got::No { failure } => anyhow::bail!("{}", failure.text),
            _ => anyhow::bail!("This version of kr can't read the answer."),
        }
    }
    Ok(true)
}

pub fn sign_out() -> ExitCode {
    let done = || -> anyhow::Result<ExitCode> {
        let mut main = Main::start()?;
        match asked(&mut main, &ToMain::SignOut)? {
            Got::Done => {
                println!("Signed out.");
                println!("Your phones can still get in. Type kr remove to remove one.");
            }
            Got::Text { text } => println!("{text}"),
            Got::No { failure } => anyhow::bail!("{}", failure.text),
            _ => anyhow::bail!("This version of kr can't read the answer."),
        }
        Ok(ExitCode::SUCCESS)
    };
    done().unwrap_or_else(|error| {
        eprintln!("Signing out didn't work. {error:#}");
        ExitCode::FAILURE
    })
}

fn asked(main: &mut Main, to: &ToMain) -> anyhow::Result<Got> {
    step(main, to)?.ok_or_else(|| anyhow::anyhow!("This version of kr can't read the answer."))
}

/// Nothing where the answer is that the account is full.
fn step(main: &mut Main, to: &ToMain) -> anyhow::Result<Option<Got>> {
    // A request to our server can take a few tries, and so can the connection after an install.
    main.wait_for(Some(Duration::from_secs(60)))?;
    match main.ask(to)? {
        FromMain::Got { got } => Ok(Some(got)),
        FromMain::Full => Ok(None),
        _ => anyhow::bail!("This version of kr can't read the answer."),
    }
}

/// One line that the person types.
fn typed(question: &str) -> anyhow::Result<String> {
    print!("{question}");
    stdout().flush()?;
    let mut line = String::new();
    if stdin().read_line(&mut line)? == 0 {
        println!();
    }
    Ok(line.trim().to_owned())
}
