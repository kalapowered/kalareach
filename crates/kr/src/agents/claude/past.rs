// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The earlier conversations in the same folder, for "Resume": the other transcripts beside the
//! one that is followed.

use super::text::short;
use kr_wire::PickChoice;
use serde_json::Value;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

const MOST: usize = 15;
/// How much of each end of a transcript is read for its title.
const END: u64 = 32 * 1024;

pub fn conversations(current: &Path) -> Vec<PickChoice> {
    let Some(folder) = current.parent() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut found: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "jsonl") && path != current)
        .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
        .collect();
    found.sort_unstable_by(|a, b| b.cmp(a));
    found
        .into_iter()
        .filter_map(|(at, path)| {
            let id = path.file_stem()?.to_str()?.to_owned();
            Some(PickChoice { id, name: title(&path)?, detail: ago(at) })
        })
        .take(MOST)
        .collect()
}

/// The name that the person or Claude Code gave it, or else its first message.
fn title(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let mut read = |from: u64| {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(from)).ok()?;
        (&file).take(END).read_to_end(&mut bytes).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };
    let end = read(length.saturating_sub(END))?;
    let records = |text: &str| -> Vec<Value> {
        text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
    };
    let last = records(&end);
    for (kind, field) in [("custom-title", "customTitle"), ("ai-title", "aiTitle")] {
        let named = last.iter().rev().find(|record| record["type"] == kind);
        if let Some(name) = named.and_then(|record| record[field].as_str()) {
            return Some(short(name, 80));
        }
    }
    let first = records(&read(0)?).into_iter().find_map(|record| {
        let typed = record["type"] == "user" && record["isMeta"] != true;
        let text = record["message"]["content"].as_str().filter(|_| typed)?;
        (!text.starts_with('<') && !text.starts_with('[')).then(|| short(text, 80))
    });
    first.filter(|text| !text.is_empty())
}

fn ago(at: SystemTime) -> String {
    let minutes = at.elapsed().map_or(0, |time| time.as_secs() / 60);
    match minutes {
        0..=1 => "just now".to_owned(),
        2..=59 => format!("{minutes} min ago"),
        60..=1439 => format!("{} h ago", minutes / 60),
        1440..=2879 => "yesterday".to_owned(),
        _ => format!("{} days ago", minutes / 1440),
    }
}
