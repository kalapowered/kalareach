// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a new version has to manage before it takes over. The installed version runs the new one
//! as `kr selftest` with a `KR_HOME` of its own, waits a limited time, and believes only an exit
//! code of 0 with "ok <version>" as the last line.

use super::VERSION;
use std::process::ExitCode;

pub fn run() -> ExitCode {
    match check() {
        Ok(()) => {
            println!("ok {VERSION}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn check() -> anyhow::Result<()> {
    anyhow::ensure!(std::env::var_os("KR_HOME").is_some(), "Set KR_HOME to an empty folder first.");
    // The parts that fail on a system that the program wasn't built right for.
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    crate::web::client()?;
    Ok(())
}
