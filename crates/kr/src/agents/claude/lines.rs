// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A transcript, a line at a time. A line can be many megabytes: Claude Code writes a pasted
//! picture or a PDF into it.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// A longer line is passed over, so that one line can't fill the memory.
const LONGEST: u64 = 64 * 1024 * 1024;

/// The whole lines after `from`, each with its place, until `enough` bytes of them are read, and
/// where the next one begins. A line that is still being written stays for the next time.
pub fn after(path: &Path, from: u64, enough: u64) -> (Vec<(u64, String)>, u64) {
    let nothing = (Vec::new(), from);
    let Ok(mut file) = File::open(path) else { return nothing };
    let Ok(length) = file.metadata().map(|file| file.len()) else { return nothing };
    // A shorter file was written anew.
    let from = if length < from { 0 } else { from };
    if length == from || file.seek(SeekFrom::Start(from)).is_err() {
        return (Vec::new(), from);
    }
    let mut file = BufReader::new(file);
    let (mut lines, mut place) = (Vec::new(), from);
    while place - from < enough {
        let mut line = Vec::new();
        let Ok(read) = file.by_ref().take(LONGEST).read_until(b'\n', &mut line) else { break };
        if line.ends_with(b"\n") {
            let line = String::from_utf8(line)
                .unwrap_or_else(|not| String::from_utf8_lossy(not.as_bytes()).into_owned());
            lines.push((place, line));
            place += read as u64;
        } else if read as u64 == LONGEST {
            let Some(rest) = rest_of_line(&mut file) else { break };
            place += LONGEST + rest;
        } else {
            break;
        }
    }
    (lines, place)
}

/// How many bytes the rest of this line has, or nothing while its end isn't there.
fn rest_of_line(file: &mut BufReader<File>) -> Option<u64> {
    let (mut part, mut rest) = (Vec::new(), 0);
    while !part.ends_with(b"\n") {
        part.clear();
        let read = file.by_ref().take(1 << 20).read_until(b'\n', &mut part).ok()?;
        rest += (read > 0).then_some(read as u64)?;
    }
    Some(rest)
}

/// Where the line that holds the byte at `at` begins.
pub fn start_of(path: &Path, at: u64) -> u64 {
    let Ok(mut file) = File::open(path) else { return at };
    let mut chunk = vec![0; 64 * 1024];
    let mut end = at;
    while end > 0 && at - end < LONGEST {
        let start = end.saturating_sub(chunk.len() as u64);
        let part = &mut chunk[..(end - start) as usize];
        if file.seek(SeekFrom::Start(start)).and_then(|_| file.read_exact(part)).is_err() {
            break;
        }
        if let Some(found) = part.iter().rposition(|&byte| byte == b'\n') {
            return start + found as u64 + 1;
        }
        end = start;
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_longer_than_one_reading_is_read_whole() {
        let path = std::env::temp_dir().join(format!("kr-lines-{}", std::process::id()));
        let long = "x".repeat(3 * 1024 * 1024);
        std::fs::write(&path, format!("first\n{long}\nlast\nhalf")).unwrap();
        let (lines, end) = after(&path, 0, 1024);
        assert_eq!(lines.len(), 2, "the long one too, though it is more than enough");
        assert_eq!(lines[1], (6, format!("{long}\n")));
        let (lines, end) = after(&path, end, 1024);
        assert_eq!(lines.iter().map(|line| line.1.as_str()).collect::<Vec<_>>(), ["last\n"]);
        assert_eq!(after(&path, end, 1024), (Vec::new(), end), "half a line stays");
        assert_eq!(start_of(&path, 2 * 1024 * 1024), 6);
        assert_eq!(start_of(&path, 6), 6);
        assert_eq!(start_of(&path, 3), 0);
        std::fs::remove_file(&path).unwrap();
    }
}
