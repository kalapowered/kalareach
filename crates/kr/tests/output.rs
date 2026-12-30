// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whoever reads what a command prints may be gone before the command is done: `head` after its
//! lines, or an ssh connection that broke off.

use std::process::{Command, Stdio};

#[test]
fn a_command_ends_as_always_when_nobody_reads_it() {
    let home = std::env::temp_dir().join(format!("kr-output-{}", std::process::id()));
    std::fs::create_dir(&home).unwrap();
    // To its output, and to where it says what went wrong.
    for (words, code) in [("help", 0), ("version", 0), ("no-such-command", 2)] {
        let nobody = || {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            Stdio::from(writer)
        };
        let ended = Command::new(env!("CARGO_BIN_EXE_kr"))
            .arg(words)
            .env("KR_HOME", &home)
            .stdin(Stdio::null())
            .stdout(nobody())
            .stderr(nobody())
            .status()
            .unwrap();
        assert_eq!(ended.code(), Some(code), "kr {words}: {ended}");
    }
    std::fs::remove_dir_all(home).unwrap();
}
