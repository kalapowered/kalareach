// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Shows one session in this terminal: raw bytes both ways, straight to the holder. It adds nothing
//! of its own, and it leaves the terminal as it found it.

use super::commands::Back;
use super::fit::{self, Fit};
use super::history::redraw;
use super::modes::Modes;
use super::replies::only_the_terminal;
use super::tty::{self, Event, Events, Raw};
use crate::paths;
#[cfg(unix)]
use crate::system;
use kr_hold::proto::Msg;
use kr_hold::{Conn, Ended, From, Sender};
use kr_vt::Cutter;
use kr_wire::TermSize;
use std::io;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::Duration;

/// Saves the window's title and brings it back. Terminals that can't, ignore it.
const KEEP_TITLE: &[u8] = b"\x1b[22;0t";
const TITLE_BACK: &[u8] = b"\x1b[23;0t";
/// Out of the other screen and every mode that would garble a prompt, for when there is no time to
/// work out which ones were set.
const PLAIN: &[u8] = b"\x1b[?1047l\x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?25h\x1b[=0u\x1b[m\r\n";

/// How long the main process has for the picture of a session, before the raw output has to do.
const PICTURE: Duration = Duration::from_millis(200);
/// When the program in front is looked at after output, and then once more.
#[cfg(target_os = "macos")]
const SOON: Duration = Duration::from_millis(100);
#[cfg(target_os = "macos")]
const LATER: Duration = Duration::from_secs(1);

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
    fit: Arc<Mutex<Fit>>,
}

impl Terminal {
    fn fit(&self) -> MutexGuard<'_, Fit> {
        self.fit.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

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

/// `fresh` is a session that was started for this window: all of its output is still to be seen.
pub fn show(session: &str, fresh: bool, back: Option<&Back>) -> io::Result<Over> {
    let screen = format!("desk-{:016x}", kr_hold::random());
    let mut conn = Conn::connect(&paths::session_socket(session), &screen, true)?;
    let mut sender = conn.sender()?;
    let events = tty::events()?;
    let mut fit = Fit::default();
    if let Some((size, pixels)) = tty::size() {
        fit.asks(size);
        sender.fits(size, pixels)?;
    }
    // The main process follows every session and can draw its screen as it is now. Without it,
    // the output that the holder has is replayed.
    let picture = (!fresh)
        .then(|| crate::hub::client::snapshot(session, PICTURE))
        .flatten()
        .filter(|(_, _, drawing)| !drawing.is_empty());
    let fit = Arc::new(Mutex::new(fit));
    let terminal = Terminal { raw: Raw::enter()?, modes: Arc::default(), fit };
    if let Some(back) = back.cloned() {
        // A panic ends the process, which would leave a raw terminal with nothing in it.
        let raw = terminal.raw;
        std::panic::set_hook(Box::new(move |_| {
            if !crate::term::is_contained() {
                let _ = tty::write(PLAIN);
                raw.leave();
                back.take_over("KalaReach stopped unexpectedly.");
                std::process::abort();
            }
        }));
    }
    // Without an answer the window stays where and as it started.
    #[cfg(unix)]
    let mut front = conn.info().ok().map(|info| Front::new(info.shell));
    let over = (|| -> io::Result<Over> {
        let from = picture.as_ref().map_or(From::Start, |(offset, ..)| From::Offset(*offset));
        let attached = conn.attach(from)?;
        announce(session);
        tty::write(KEEP_TITLE)?;
        let typing = terminal.clone();
        let back = back.cloned();
        let (holder, said) = mpsc::channel();
        thread::Builder::new().spawn(move || say(sender, said))?;
        let typed = holder.clone();
        thread::Builder::new().spawn(move || type_in(&typing, &typed, events, back.as_ref()))?;
        // What the programs ask is still unanswered only in a session that was started for this
        // window and that no window has shown yet. In any other it was answered, by a window or
        // by the main process.
        let old = if fresh && attached.fresh { 0 } else { attached.next };
        let skip = picture.is_none() && attached.first > 0;
        let mut drawing = Drawing { old, cut: Cutter::default(), skip };
        if let Some((_, _, picture)) = &picture {
            drawing.write(&terminal, picture)?;
        }
        // How far the output is, the size that the session has from there on, and a picture of
        // the screen that waits for the output to get as far as it shows.
        let mut at = picture.as_ref().map_or(attached.first, |(offset, ..)| *offset);
        let mut size = None;
        let mut next: Option<(u64, Vec<u8>)> = None;
        loop {
            // What history says about sizes is over: only the latest one counts.
            if at >= attached.next
                && let Some(session_size) = size.take()
                && let Some((window, _)) = tty::size()
                && terminal.fit().changed(session_size, window)
            {
                match fit::screen(session, window, PICTURE) {
                    Some((offset, screen)) if offset == at => {
                        next = None;
                        drawing.picture(&terminal, &screen)?;
                    }
                    Some(picture) if picture.0 > at => next = Some(picture),
                    // An older picture would take back what is drawn.
                    _ => drawing.write(&terminal, fit::wrapping(session_size, window))?,
                }
            }
            match conn.receive()? {
                Some(Msg::Output { offset, bytes }) => {
                    at = offset + bytes.len() as u64;
                    #[cfg(unix)]
                    if let Some(front) = &mut front {
                        front.follow();
                    }
                    match next.take_if(|(shows, _)| *shows <= at) {
                        Some((shows, screen)) => {
                            let before = shows.saturating_sub(offset) as usize;
                            drawing.output(&terminal, offset, &bytes[..before])?;
                            drawing.picture(&terminal, &screen)?;
                            drawing.output(&terminal, offset + before as u64, &bytes[before..])?;
                        }
                        None => drawing.output(&terminal, offset, &bytes)?,
                    }
                }
                Some(Msg::Size(new)) => size = Some(new),
                // This window's terminal stood still for so long that output is gone. It goes on
                // with the lines that are left, and under a program that draws the whole screen
                // with a picture of it.
                Some(Msg::Gap(from)) => {
                    (at, next) = (from, None);
                    (drawing.cut, drawing.skip) = (Cutter::default(), true);
                    // Whatever was half drawn is over.
                    drawing.write(&terminal, b"\x18\x1b[m\r\n")?;
                    if let Some((window, _)) = tty::size()
                        && let Some((shows, screen)) = fit::screen(session, window, PICTURE)
                        && shows >= at
                        && (terminal.modes().alternate() || whole_screen(&screen))
                    {
                        next = Some((shows, screen));
                    }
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

/// What a terminal reads from this process, the program that it started: the folder that a new
/// tab or split opens in, and the name on the tab. Both follow the session.
#[cfg(unix)]
struct Front {
    shell: u32,
    folder: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    name: Option<SyncSender<()>>,
}

#[cfg(unix)]
impl Front {
    fn new(shell: u32) -> Front {
        let mut front = Front {
            shell,
            folder: None,
            #[cfg(target_os = "macos")]
            name: name_tab(shell),
        };
        front.follow();
        front
    }

    /// Called before output goes on to the terminal, so that the folder is already right when the
    /// terminal sees the next prompt.
    fn follow(&mut self) {
        if let Some(folder) = system::folder_of(self.shell)
            && self.folder.as_ref() != Some(&folder)
            && std::env::set_current_dir(&folder).is_ok()
        {
            self.folder = Some(folder);
        }
        #[cfg(target_os = "macos")]
        if let Some(name) = &self.name {
            let _ = name.try_send(());
        }
    }
}

/// Calls this process by the name of the program in front in the session, and by the shell's while
/// the shell is. It looks a moment after output and once more later, because a program can take a
/// moment to start and may then say nothing. The lines in a start file leave room for the name
/// with spaces behind the shell's; a `kr` that a person typed keeps its own.
#[cfg(target_os = "macos")]
fn name_tab(shell: u32) -> Option<SyncSender<()>> {
    let started_as = std::env::args_os().next()?.into_string().ok()?;
    let own = started_as.trim_end().to_owned();
    if own == started_as {
        return None;
    }
    system::rename(&own);
    let (output, news) = sync_channel(1);
    let _ = thread::Builder::new().spawn(move || {
        let mut shown = own.clone();
        while news.recv().is_ok() {
            for pause in [SOON, LATER] {
                thread::sleep(pause);
                let _ = news.try_recv();
                let name = system::in_front(shell).unwrap_or_else(|| own.clone());
                if name != shown {
                    system::rename(&name);
                    shown = name;
                }
            }
        }
    });
    Some(output)
}

/// The picture is of a program that draws the whole screen.
fn whole_screen(picture: &[u8]) -> bool {
    let mut modes = Modes::default();
    modes.see(picture);
    modes.alternate()
}

/// Tells the main process about this session, in case it is new. Nobody waits for it.
fn announce(session: &str) {
    let session = session.to_owned();
    let _ = thread::Builder::new().spawn(move || crate::hub::client::announce(&session));
}

/// What is left to do with the output before it reaches the terminal.
struct Drawing {
    /// Output before this offset is history.
    old: u64,
    cut: Cutter,
    /// The start of what is there is the middle of something. Drawing starts with the next line
    /// or escape sequence.
    skip: bool,
}

impl Drawing {
    fn output(&mut self, terminal: &Terminal, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut bytes = bytes;
        let mut offset = offset;
        if self.skip {
            // A program that draws the whole screen may not end a line for a long time.
            let start = bytes.iter().position(|&byte| byte == b'\n' || byte == 0x1b);
            let Some(start) = start else { return Ok(()) };
            self.skip = false;
            let start = start + usize::from(bytes[start] == b'\n');
            offset += start as u64;
            bytes = &bytes[start..];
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

    /// Draws the screen over what is there, with the modes of the session in place of those that
    /// the terminal has.
    fn picture(&mut self, terminal: &Terminal, screen: &[u8]) -> io::Result<()> {
        let undo = terminal.modes().restore();
        self.write(terminal, &[b"\x18", &undo[..], screen].concat())?;
        (self.cut, self.skip) = (Cutter::default(), false);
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

/// What goes to the holder, in order, from a thread of its own: a program that doesn't read what
/// is typed must not keep the window from drawing, or from closing.
enum Say {
    Input(u64, Vec<u8>),
    Fits(TermSize, (u16, u16)),
}

fn say(mut sender: Sender, said: mpsc::Receiver<Say>) {
    for what in said {
        // A holder that is gone shows on the other side.
        let _ = match what {
            Say::Input(number, bytes) => sender.input(number, &bytes),
            Say::Fits(size, pixels) => sender.fits(size, pixels),
        };
    }
}

/// Passes on what is typed and what happens to the window.
fn type_in(
    terminal: &Terminal,
    holder: &mpsc::Sender<Say>,
    mut events: Events,
    back: Option<&Back>,
) {
    let mut number = 0;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match events.next(&mut buffer) {
            Event::Resized => {
                if let Some((size, pixels)) = tty::size() {
                    terminal.fit().asks(size);
                    let _ = holder.send(Say::Fits(size, pixels));
                }
            }
            Event::Stop(signal) => {
                terminal.leave();
                // Told to stop, with the person still there: their shell takes over.
                if let Some(back) = back
                    && signal != HANG_UP
                {
                    back.take_over("KalaReach was stopped.");
                }
                tty::leave_now(128 + signal);
            }
            // The terminal is gone, and so is this window.
            Event::Gone => tty::leave_now(1),
            Event::Typed(length) => {
                let bytes = &buffer[..length];
                let counted = if only_the_terminal(bytes) {
                    0
                } else {
                    number += 1;
                    number
                };
                let _ = holder.send(Say::Input(counted, bytes.to_vec()));
            }
        }
    }
}

/// The signal that says that the terminal is closing. Windows has none, and says nothing.
const HANG_UP: i32 = 1;
