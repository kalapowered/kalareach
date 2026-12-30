// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The main process's short log, `kr.log`. What `tracing` reports goes into it: warnings from
//! anywhere, and the news from `kr`'s own parts.

use crate::{paths, system};
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Metadata, span};

/// A log that grows past this is put aside, in place of the one before it.
const MOST: u64 = 1024 * 1024;

struct Open {
    file: File,
    size: u64,
}

struct Log(Mutex<Open>);

fn open() -> std::io::Result<Open> {
    let path = paths::log();
    let file = system::append_private(&path)?;
    let _ = system::make_private(&path);
    Ok(Open { size: file.metadata()?.len(), file })
}

impl Open {
    fn write(&mut self, line: &[u8]) {
        if self.size > MOST {
            let path = paths::log();
            let _ = std::fs::rename(&path, path.with_extension("log.old"));
            if let Ok(next) = open() {
                *self = next;
            }
        }
        if self.file.write_all(line).is_ok() {
            self.size += line.len() as u64;
        }
    }
}

/// A line written straight to the file, by a process that is about to end: the lock of the log
/// may be part of what hangs.
pub fn last_words(text: &str) {
    if let Ok(mut file) = File::options().append(true).open(paths::log()) {
        let _ = file.write_all(format!("{} ERROR {text}\n", stamp()).as_bytes());
    }
}

pub fn start() {
    let Ok(open) = open() else { return };
    // Fails only if there is one already.
    let _ = tracing::subscriber::set_global_default(Log(Mutex::new(open)));
    std::panic::set_hook(Box::new(|panic| {
        tracing::error!("{panic}");
        crate::term::abort_unless_contained();
    }));
}

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = match field.name() {
            "message" => write!(self.0, " {value:?}"),
            name => write!(self.0, " {name}={value:?}"),
        };
    }
}

impl tracing::Subscriber for Log {
    fn enabled(&self, about: &Metadata<'_>) -> bool {
        let ours = about.target().starts_with("kr");
        *about.level() <= if ours { Level::INFO } else { Level::WARN }
    }

    fn event(&self, event: &Event<'_>) {
        let mut line = Line(format!("{} {}", stamp(), event.metadata().level()));
        event.record(&mut line);
        // iroh calls this an error. kr does it on purpose, to stop at once an endpoint that reaches
        // nobody (link/net.rs).
        if line.0.contains("Endpoint dropped without calling") {
            return;
        }
        line.0.push('\n');
        if let Ok(mut log) = self.0.lock() {
            log.write(line.0.as_bytes());
        }
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

/// "2026-12-29 14:03:11Z".
fn stamp() -> String {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let (year, month, day) = date(seconds / 86_400);
    let (hour, minute, second) = (seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}Z")
}

/// The date of a day counted from 1970 (Howard Hinnant's `civil_from_days`).
fn date(days: u64) -> (u64, u64, u64) {
    let day = days + 719_468;
    let era = day / 146_097;
    let of_era = day % 146_097;
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let march = (5 * of_year + 2) / 153;
    let day = of_year - (153 * march + 2) / 5 + 1;
    let month = if march < 10 { march + 3 } else { march - 9 };
    (year + era * 400 + u64::from(month <= 2), month, day)
}
