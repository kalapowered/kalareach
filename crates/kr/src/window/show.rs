// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Shows one session in this terminal: raw bytes both ways, straight to the holder. It adds nothing
//! of its own, and it leaves the terminal as it found it.

use super::history::redraw;
use super::modes::Modes;
use super::replies::only_the_terminal;
use super::seq::Cutter;
use super::tty::{self, Raw, Signals};
use crate::paths;
use kr_hold::proto::Msg;
use kr_hold::{Conn, Ended, From, Sender};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

/// Saves the window's title and brings it back. Terminals that can't, ignore it.
const KEEP_TITLE: &[u8] = b"\x1b[22;0t";
const TITLE_BACK: &[u8] = b"\x1b[23;0t";

/// How showing a session came to an end.
pub enum Over {
    Ended(Ended),
    /// The holder is gone without saying why.
    Lost,
}

#[derive(Clone)]
struct Terminal {
    raw: Raw,
    modes: Arc<Mutex<Modes>>,
}

impl Terminal {
    fn modes(&self) -> MutexGuard<'_, Modes> {
        self.modes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Everything that the session changed, back.
    fn leave(&self) {
        let mut back = self.modes().restore();
        back.extend_from_slice(TITLE_BACK);
        let _ = tty::write(&back);
        self.raw.leave();
    }
}

pub fn show(session: &str) -> io::Result<Over> {
    let screen = format!("desk-{:016x}", kr_hold::random());
    let mut conn = Conn::connect(&paths::session_socket(session), &screen, true)?;
    let mut sender = conn.sender()?;
    let signals = tty::signals()?;
    if let Some((size, pixels)) = tty::size() {
        sender.fits(size, pixels)?;
    }
    let terminal = Terminal { raw: Raw::enter()?, modes: Arc::default() };
    let over = (|| -> io::Result<Over> {
        let attached = conn.attach(From::Start)?;
        tty::write(KEEP_TITLE)?;
        let typing = terminal.clone();
        thread::Builder::new().spawn(move || type_in(&typing, sender, signals))?;
        // In a session that no window has shown yet, what the programs ask is still unanswered.
        let old = if attached.fresh { 0 } else { attached.next };
        let mut drawing = Drawing { old, cut: Cutter::default(), skip: attached.first > 0 };
        loop {
            match conn.receive()? {
                Some(Msg::Output { offset, bytes }) => drawing.output(&terminal, offset, &bytes)?,
                Some(Msg::Gap(_)) => {
                    drawing.skip = true;
                    drawing.cut = Cutter::default();
                    // Whatever was half drawn is over.
                    tty::write(b"\x18\x1b[m\r\n")?;
                }
                Some(Msg::Ended(ended)) => return Ok(Over::Ended(ended)),
                Some(_) => {}
                None => return Ok(Over::Lost),
            }
        }
    })();
    terminal.leave();
    // A holder that is gone can also show up as a broken connection.
    match over {
        Err(e) if e.kind() == io::ErrorKind::ConnectionReset => Ok(Over::Lost),
        over => over,
    }
}

/// What is left to do with the output before it reaches the terminal.
struct Drawing {
    /// Output before this offset is history.
    old: u64,
    cut: Cutter,
    /// The start of what is there is the middle of something. Drawing starts with the next line.
    skip: bool,
}

impl Drawing {
    fn output(&mut self, terminal: &Terminal, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut bytes = bytes;
        let mut offset = offset;
        if self.skip {
            let Some(line) = bytes.iter().position(|&byte| byte == b'\n') else { return Ok(()) };
            self.skip = false;
            offset += line as u64 + 1;
            bytes = &bytes[line + 1..];
        }
        let old = self.old.saturating_sub(offset).min(bytes.len() as u64) as usize;
        if old > 0 {
            let mut drawn = Vec::with_capacity(old);
            redraw(&mut self.cut, &bytes[..old], &mut drawn);
            self.write(terminal, &drawn)?;
        }
        if old < bytes.len() {
            // What history left unfinished, the new output finishes.
            let cut = std::mem::take(&mut self.cut);
            self.write(terminal, cut.held())?;
            self.write(terminal, &bytes[old..])?;
        }
        Ok(())
    }

    fn write(&self, terminal: &Terminal, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        terminal.modes().see(bytes);
        tty::write(bytes)
    }
}

/// Passes on what is typed and what happens to the window.
fn type_in(terminal: &Terminal, mut sender: Sender, mut signals: Signals) {
    let mut number = 0;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let [typed, signal] = tty::poll(&mut [(0, libc::POLLIN), (signals.fd(), libc::POLLIN)]);
        if signal {
            match signals.next() {
                Some(libc::SIGWINCH) => {
                    if let Some((size, pixels)) = tty::size() {
                        let _ = sender.fits(size, pixels);
                    }
                }
                Some(signal) => {
                    terminal.leave();
                    tty::leave_now(128 + signal);
                }
                None => {}
            }
        }
        if typed {
            let n = tty::read(&mut buffer);
            if n == 0 {
                // The terminal is gone, and so is this window.
                tty::leave_now(1);
            }
            let bytes = &buffer[..n];
            let counted = if only_the_terminal(bytes) {
                0
            } else {
                number += 1;
                number
            };
            // A holder that is gone shows on the other side.
            let _ = sender.input(counted, bytes);
        }
    }
}
