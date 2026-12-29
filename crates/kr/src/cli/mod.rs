// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a person types, and what they read. Every line is for somebody who has never seen
//! KalaReach. More detail goes behind `--details`.

use std::process::ExitCode;

pub fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
        Some("--version") => {
            println!("kr {}", crate::update::VERSION);
            ExitCode::SUCCESS
        }
        Some("setup") => crate::setup::run(rest),
        Some("uninstall") => crate::setup::uninstall(rest),
        Some("update") => crate::update::command(rest),
        Some("selftest") => crate::update::selftest(),
        _ => ExitCode::SUCCESS,
    }
}
