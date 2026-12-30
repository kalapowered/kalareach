// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The window's own console: raw mode, size, writing to it, and what happens at it. The console
//! speaks VT both ways, so the bytes are the same as on other systems.

use kr_hold::windows::sys;
use kr_wire::TermSize;
use std::io;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, CTRL_BREAK_EVENT, CTRL_C_EVENT, DISABLE_NEWLINE_AUTO_RETURN,
    ENABLE_EXTENDED_FLAGS, ENABLE_INSERT_MODE, ENABLE_PROCESSED_OUTPUT, ENABLE_QUICK_EDIT_MODE,
    ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WINDOW_INPUT,
    ENABLE_WRAP_AT_EOL_OUTPUT, GetConsoleCP, GetConsoleMode, GetConsoleOutputCP,
    GetConsoleScreenBufferInfo, GetStdHandle, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW,
    STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCP, SetConsoleCtrlHandler,
    SetConsoleMode, SetConsoleOutputCP, WriteConsoleW,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

const UTF8: u32 = 65001;
/// The console says at once when its buffer changes, which in Windows Terminal is every change of
/// size. The old console window can change height without that, so the size is looked at this often
/// too: seldom enough that a window where nothing happens wakes about once a second.
const LOOK: u32 = 2000;
/// How long the rest of an answer is waited for.
const REST: Duration = Duration::from_millis(30);
const ALT: u16 = 0x12;

fn handle(which: STD_HANDLE) -> HANDLE {
    // SAFETY: takes no pointer.
    unsafe { GetStdHandle(which) }
}

fn mode(which: STD_HANDLE) -> Option<u32> {
    let mut mode = 0;
    // SAFETY: a pointer to the number that the call fills in.
    (unsafe { GetConsoleMode(handle(which), &mut mode) } != 0).then_some(mode)
}

/// Standard input is a console, whatever the output is.
pub fn input_is_a_console() -> bool {
    mode(STD_INPUT_HANDLE).is_some()
}

/// Standard input and output are both a console.
pub fn on_a_terminal() -> bool {
    mode(STD_INPUT_HANDLE).is_some() && mode(STD_OUTPUT_HANDLE).is_some()
}

/// Columns and rows of the window. Windows says nothing about pixels.
pub fn size() -> Option<(TermSize, (u16, u16))> {
    // SAFETY: plain data that the call fills in.
    unsafe {
        let mut about: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(handle(STD_OUTPUT_HANDLE), &mut about) == 0 {
            return None;
        }
        let shown = about.srWindow;
        let cols = u16::try_from(shown.Right - shown.Left + 1).ok()?;
        let rows = u16::try_from(shown.Bottom - shown.Top + 1).ok()?;
        (cols > 0 && rows > 0).then_some((TermSize { cols, rows }, (0, 0)))
    }
}

/// The rows of the window from its top to the cursor's, which may have something in them: after a
/// carriage return there is text on the cursor's own.
pub fn rows_used() -> u16 {
    // SAFETY: plain data that the call fills in.
    unsafe {
        let mut about: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(handle(STD_OUTPUT_HANDLE), &mut about) == 0 {
            return 0;
        }
        u16::try_from(about.dwCursorPosition.Y - about.srWindow.Top + 1).unwrap_or(0)
    }
}

/// A Windows console has no settings that a new one should take over.
pub fn settings() -> Option<Vec<u8>> {
    None
}

/// The console as it was before it was made raw.
#[derive(Clone, Copy)]
pub struct Raw {
    input: u32,
    output: u32,
    input_page: u32,
    output_page: u32,
}

/// Ctrl-C is typed into the session. Ctrl-Break would end `kr` and leave the console raw.
unsafe extern "system" fn stay(event: u32) -> i32 {
    i32::from(event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT)
}

impl Raw {
    /// Keys arrive as they are typed and output goes out as it is written.
    pub fn enter() -> io::Result<Raw> {
        let (Some(input), Some(output)) = (mode(STD_INPUT_HANDLE), mode(STD_OUTPUT_HANDLE)) else {
            return Err(io::Error::last_os_error());
        };
        // SAFETY: take no pointers.
        let (input_page, output_page) = unsafe { (GetConsoleCP(), GetConsoleOutputCP()) };
        let before = Raw { input, output, input_page, output_page };
        // Selecting with the mouse stays as the person has it.
        let keys = input & (ENABLE_QUICK_EDIT_MODE | ENABLE_INSERT_MODE)
            | ENABLE_EXTENDED_FLAGS
            | ENABLE_WINDOW_INPUT
            | ENABLE_VIRTUAL_TERMINAL_INPUT;
        let drawing = ENABLE_PROCESSED_OUTPUT
            | ENABLE_WRAP_AT_EOL_OUTPUT
            | ENABLE_VIRTUAL_TERMINAL_PROCESSING
            | DISABLE_NEWLINE_AUTO_RETURN;
        // SAFETY: the handles of this process's console, and a handler that only answers.
        unsafe {
            sys::check(SetConsoleMode(handle(STD_INPUT_HANDLE), keys))?;
            if let Err(e) = sys::check(SetConsoleMode(handle(STD_OUTPUT_HANDLE), drawing)) {
                before.leave();
                return Err(e);
            }
            SetConsoleCP(UTF8);
            SetConsoleOutputCP(UTF8);
            SetConsoleCtrlHandler(Some(stay), 1);
        }
        Ok(before)
    }

    pub fn leave(&self) {
        // SAFETY: the handles of this process's console.
        unsafe {
            SetConsoleMode(handle(STD_INPUT_HANDLE), self.input);
            SetConsoleMode(handle(STD_OUTPUT_HANDLE), self.output);
            SetConsoleCP(self.input_page);
            SetConsoleOutputCP(self.output_page);
        }
    }
}

/// The end of a write that stopped in the middle of a character.
static HALF: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Writes to the console at once.
pub fn write(bytes: &[u8]) -> io::Result<()> {
    let mut half = HALF.lock().unwrap_or_else(PoisonError::into_inner);
    half.extend_from_slice(bytes);
    let mut text = Vec::with_capacity(half.len());
    let mut done = 0;
    for chunk in half.utf8_chunks() {
        text.extend(chunk.valid().encode_utf16());
        done += chunk.valid().len();
        let bad = chunk.invalid();
        // Only the very end can be a character that the rest of is still to come.
        let unfinished = done + bad.len() == half.len()
            && std::str::from_utf8(bad).is_err_and(|e| e.error_len().is_none());
        if !bad.is_empty() && !unfinished {
            text.push(0xfffd);
            done += bad.len();
        }
    }
    half.drain(..done);
    let mut left = &text[..];
    while !left.is_empty() {
        let mut length = left.len().min(16 * 1024);
        // Not between the two halves of one character.
        if length < left.len() && (0xd800..0xdc00).contains(&left[length - 1]) {
            length -= 1;
        }
        let mut written = 0;
        // SAFETY: as many units as the call is told.
        sys::check(unsafe {
            WriteConsoleW(
                handle(STD_OUTPUT_HANDLE),
                left.as_ptr(),
                length as u32,
                &mut written,
                std::ptr::null(),
            )
        })?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        left = &left[written as usize..];
    }
    Ok(())
}

/// What happens at the terminal.
pub enum Event {
    /// This much was typed into the buffer.
    Typed(usize),
    Resized,
    /// Windows asks no window to end with a signal. The same shape as on other systems.
    #[allow(dead_code)]
    Stop(i32),
    /// The terminal is gone.
    Gone,
}

pub struct Events {
    size: Option<TermSize>,
    /// Typed and not given out yet.
    typed: Vec<u8>,
    /// The first half of a character that takes two units.
    half: Option<u16>,
}

/// From here on what happens at the terminal is told by [`Events::next`].
pub fn events() -> io::Result<Events> {
    Ok(Events { size: size().map(|(size, _)| size), typed: Vec::new(), half: None })
}

impl Events {
    /// Waits for the next thing. Typed bytes are put into `buffer`.
    pub fn next(&mut self, buffer: &mut [u8]) -> Event {
        loop {
            let now = size().map(|(size, _)| size);
            if now != self.size {
                self.size = now;
                return Event::Resized;
            }
            if !self.typed.is_empty() {
                let length = self.typed.len().min(buffer.len());
                buffer[..length].copy_from_slice(&self.typed[..length]);
                self.typed.drain(..length);
                return Event::Typed(length);
            }
            if more(LOOK) && !self.read() {
                return Event::Gone;
            }
        }
    }

    /// Takes what the console has, with all of an answer of the terminal's. False if there is no
    /// console any more.
    fn read(&mut self) -> bool {
        if !self.take() {
            return false;
        }
        // Counted from the first piece: each report of a moving mouse is spelled out like an
        // answer, and would be waited for as long as the mouse moves.
        let until = Instant::now() + REST;
        while unfinished(&self.typed)
            && more(until.saturating_duration_since(Instant::now()).as_millis() as u32)
        {
            if !self.take() {
                return false;
            }
        }
        spell_back(&mut self.typed);
        true
    }

    fn take(&mut self) -> bool {
        // SAFETY: plain data, and all zeroes is a record of nothing.
        let mut records: Vec<INPUT_RECORD> = vec![unsafe { std::mem::zeroed() }; 4096];
        let mut count = 0;
        // SAFETY: as many records as the call is told.
        let read = unsafe {
            ReadConsoleInputW(
                handle(STD_INPUT_HANDLE),
                records.as_mut_ptr(),
                records.len() as u32,
                &mut count,
            )
        };
        if read == 0 {
            return false;
        }
        let mut units: Vec<u16> = self.half.take().into_iter().collect();
        for record in &records[..count as usize] {
            if u32::from(record.EventType) != KEY_EVENT {
                continue;
            }
            // SAFETY: the record says that it is a key.
            let (key, unit) = unsafe {
                let key = record.Event.KeyEvent;
                (key, key.uChar.UnicodeChar)
            };
            // What a key types comes when it goes down. A character that was composed with Alt
            // comes when Alt goes up. A key that types nothing has no unit, but Ctrl+Space types a
            // NUL, which comes without a key.
            let pressed = key.bKeyDown != 0 && (unit != 0 || key.wVirtualKeyCode == 0);
            let composed = key.bKeyDown == 0 && key.wVirtualKeyCode == ALT && unit != 0;
            if pressed || composed {
                units.extend(std::iter::repeat_n(unit, usize::from(key.wRepeatCount.max(1))));
            }
        }
        if units.last().is_some_and(|unit| (0xd800..0xdc00).contains(unit)) {
            self.half = units.pop();
        }
        for unit in char::decode_utf16(units) {
            let mut bytes = [0; 4];
            let unit = unit.unwrap_or(char::REPLACEMENT_CHARACTER);
            self.typed.extend_from_slice(unit.encode_utf8(&mut bytes).as_bytes());
        }
        true
    }
}

/// Whether the console has something to read, waited for this long.
fn more(milliseconds: u32) -> bool {
    // SAFETY: the handle of this process's console.
    unsafe { WaitForSingleObject(handle(STD_INPUT_HANDLE), milliseconds) == WAIT_OBJECT_0 }
}

/// How a key that no keyboard has begins, spelled out.
const NO_KEY: &[u8] = b"\x1b[0;0;";

/// The keys of one answer of the terminal's can arrive in more than one piece, and half of it
/// would be typed at the prompt. So while what came ends in such a key, or in part of one, the
/// rest is waited for.
fn unfinished(typed: &[u8]) -> bool {
    let Some(last) = typed.iter().rposition(|&byte| byte == 0x1b) else { return false };
    let tail = &typed[last..];
    NO_KEY.starts_with(tail)
        || tail.starts_with(NO_KEY) && (tail.ends_with(b"_") || !tail.contains(&b'_'))
}

/// What the terminal answers to a question, such as where the cursor is, can come here as keys
/// that no keyboard has, each spelled out as `ESC [0;0;<character>;<down>;<state>;<times>_`,
/// because the session asked for its keys in full. The session's console knows an answer only by
/// its own bytes and would type such keys at the prompt, so they are turned back into those.
fn spell_back(typed: &mut Vec<u8>) {
    if !typed.windows(NO_KEY.len()).any(|part| part == NO_KEY) {
        return;
    }
    let mut spelled = Vec::with_capacity(typed.len());
    let mut units = Vec::new();
    let mut rest = &typed[..];
    let characters = |units: &mut Vec<u16>, spelled: &mut Vec<u8>| {
        spelled.extend_from_slice(String::from_utf16_lossy(units).as_bytes());
        units.clear();
    };
    while let Some(&byte) = rest.first() {
        let key = rest.strip_prefix(NO_KEY).and_then(|fields| {
            let end = fields.iter().position(|&byte| byte == b'_')?;
            let text = std::str::from_utf8(&fields[..end]).ok()?;
            let mut numbers = text.split(';').map(str::parse::<u16>);
            let (unit, down) = (numbers.next()?.ok()?, numbers.next()?.ok()?);
            let (_state, times) = (numbers.next()?.ok()?, numbers.next()?.ok()?);
            Some((unit, down != 0, times, NO_KEY.len() + end + 1))
        });
        match key {
            Some((unit, down, times, length)) => {
                if down {
                    units.extend(std::iter::repeat_n(unit, usize::from(times.max(1))));
                }
                rest = &rest[length..];
            }
            None => {
                characters(&mut units, &mut spelled);
                spelled.push(byte);
                rest = &rest[1..];
            }
        }
    }
    characters(&mut units, &mut spelled);
    *typed = spelled;
}

/// Leaves at once, without running anything else.
pub fn leave_now(code: i32) -> ! {
    std::process::exit(code)
}

#[cfg(test)]
mod tests {
    use super::{spell_back, unfinished};

    #[test]
    fn an_answer_spelled_out_as_keys_is_its_own_bytes_again() {
        // As Windows Terminal answers where the cursor is, once the keys are asked for in full.
        let keys = |text: &str| -> String {
            text.chars()
                .flat_map(|c| [1, 0].map(|down| format!("\x1b[0;0;{};{down};0;1_", u32::from(c))))
                .collect()
        };
        // More is waited for after a part of the answer, and not after a key that a keyboard has.
        assert!(unfinished(keys("\x1b[12;").as_bytes()));
        assert!(unfinished(b"a\x1b[0;") && unfinished(b"\x1b[0;0;91;1"));
        assert!(!unfinished(b"\x1b[65;30;97;1;0;1_") && !unfinished(b"a"));
        let mut typed = format!("a{}\x1b[65;30;97;1;0;1_", keys("\x1b[12;1R")).into_bytes();
        spell_back(&mut typed);
        assert_eq!(typed, b"a\x1b[12;1R\x1b[65;30;97;1;0;1_");
        // Half a key stays as it is.
        let mut half = b"\x1b[0;0;91;1".to_vec();
        spell_back(&mut half);
        assert_eq!(half, b"\x1b[0;0;91;1");
    }
}
