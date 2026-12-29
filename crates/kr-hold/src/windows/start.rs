// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Starting a holder, the same from a window and from the main process.

use super::spawn::{Console, Stdio, detached};
use crate::{Start, Started};
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;

/// Starts a holder for this record and returns once it listens. It blocks, so give it a thread.
pub fn start(start: &Start) -> io::Result<Started> {
    let record = serde_json::to_vec(start).map_err(io::Error::other)?;
    let kr = std::env::current_exe()?;
    let (record_out, mut record_in) = io::pipe()?;
    let (answer_out, answer_in) = io::pipe()?;
    // Not a folder that somebody might want to remove.
    let folder =
        std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\"), PathBuf::from);
    let env: Vec<_> = std::env::vars_os().collect();
    let stdio = Stdio { input: Some(&record_out), output: Some(&answer_in), errors: None };
    detached(&kr, &["hold".as_ref()], &env, &folder, stdio, Console::None)?;
    drop((record_out, answer_in));
    // A holder that fails early closes the pipe. Its answer says why.
    let _ = record_in.write_all(&record);
    drop(record_in);
    let mut line = String::new();
    BufReader::new(answer_out).read_line(&mut line)?;
    crate::start::answered(&line)
}
