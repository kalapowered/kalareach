// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr plugins`: the programs that phones get buttons for. `kr plugins check <folder>` says what
//! is wrong with plugin files, before they are tried or sent in.

use crate::cli::out;
use crate::plugins;
use std::path::Path;
use std::process::ExitCode;

pub fn run(args: &[String]) -> ExitCode {
    match args {
        [] => list(false),
        [flag] if flag == "--details" => list(true),
        [word, folder] if word == "check" => check(Path::new(folder)),
        _ => {
            eprintln!("Type kr plugins, or kr plugins check <folder>.");
            ExitCode::from(2)
        }
    }
}

fn list(details: bool) -> ExitCode {
    let all = plugins::all();
    println!("Phones get a button for each of these that is installed:");
    if details {
        for plugin in all.iter().filter(|plugin| plugin.start.offer) {
            let commands = plugin.program.commands.join(", ");
            println!("  {}: {} ({commands})", plugin.id, out::clean(&plugin.name));
        }
    } else {
        let names: Vec<String> = all
            .iter()
            .filter(|plugin| plugin.start.offer)
            .map(|plugin| out::clean(&plugin.name))
            .collect();
        println!("{}.", names.join(", "));
    }
    println!("\nTo try your own, put a file in {}.", plugins::own_folder().display());
    for (id, why) in plugins::unread() {
        println!("{}.toml there isn't used: {}.", out::clean(&id), out::clean(why.trim()));
    }
    ExitCode::SUCCESS
}

fn check(folder: &Path) -> ExitCode {
    let (count, wrong) = match plugins::check(folder) {
        Ok(found) => found,
        Err(error) => {
            println!("Couldn't read {}: {error}", folder.display());
            return ExitCode::FAILURE;
        }
    };
    for (id, why) in &wrong {
        println!("{}.toml: {}", out::clean(id), out::clean(why.trim()));
    }
    let files = if count == 1 { "file" } else { "files" };
    if count == 0 || !wrong.is_empty() {
        println!("{count} plugin {files}, not ready.");
        return ExitCode::FAILURE;
    }
    println!("{count} plugin {files}, all fine.");
    ExitCode::SUCCESS
}
