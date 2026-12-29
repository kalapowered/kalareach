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

/// `kr sign-in [address]`. `--setup` is the last step of the install, where Enter skips it. Both
/// go on to the code that a phone can scan.
pub fn sign_in(args: &[String]) -> ExitCode {
    let setup = args.iter().any(|arg| arg == "--setup");
    let email = args.iter().find(|arg| !arg.starts_with('-')).cloned();
    if !link::can_show() {
        eprintln!("Type kr sign-in in a terminal window.");
        return ExitCode::FAILURE;
    }
    match signed_in(email, setup) {
        Ok(true) => phones::pair(),
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("Signing in didn't work. {error:#}");
            // The install ends with the code all the same.
            if setup { phones::pair() } else { ExitCode::FAILURE }
        }
    }
}

/// Whether to go on to the code.
fn signed_in(email: Option<String>, setup: bool) -> anyhow::Result<bool> {
    if let Some(email) = status::fetch()?.account {
        println!("Signed in as {}.", out::clean(&email));
        return Ok(true);
    }
    let question = if setup {
        "\nSign in with your email address, so that your phone finds this computer by itself.\n\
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
        let code = typed(&format!("We mailed a code to {email}. Type it here: "))?;
        if code.is_empty() {
            println!("Not signed in.");
            return Ok(setup);
        }
        let code = code.chars().filter(|c| !c.is_whitespace()).collect();
        match asked(&mut main, &ToMain::SignInCode { email: email.clone(), code })? {
            Got::Done => break,
            Got::No { failure } if failure.why == Why::NotNow => println!("{}", failure.text),
            Got::No { failure } => anyhow::bail!("{}", failure.text),
            _ => anyhow::bail!("This version of kr can't read the answer."),
        }
    }
    println!("Signed in. Your phone can find this computer now: sign in there with the same");
    println!("address and tap Add.");
    Ok(true)
}

pub fn sign_out() -> ExitCode {
    let done = || -> anyhow::Result<ExitCode> {
        if status::fetch()?.account.is_none() {
            println!("This computer isn't signed in.");
            return Ok(ExitCode::SUCCESS);
        }
        let mut main = Main::start()?;
        match asked(&mut main, &ToMain::SignOut)? {
            Got::Done => println!("Signed out."),
            Got::Text { text } => println!("Signed out here. {text}"),
            Got::No { failure } => anyhow::bail!("{}", failure.text),
            _ => anyhow::bail!("This version of kr can't read the answer."),
        }
        println!("Phones that could get in still can. kr remove takes one off.");
        Ok(ExitCode::SUCCESS)
    };
    done().unwrap_or_else(|error| {
        eprintln!("Signing out didn't work. {error:#}");
        ExitCode::FAILURE
    })
}

fn asked(main: &mut Main, to: &ToMain) -> anyhow::Result<Got> {
    // A request to our server can take a few tries, and so can the connection after an install.
    main.wait_for(Some(Duration::from_secs(60)))?;
    match main.ask(to)? {
        FromMain::Got { got } => Ok(got),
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
