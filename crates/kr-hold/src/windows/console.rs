// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which processes use a console, and which of them a person would say is running there. Windows has
//! no group of processes in front, so this goes by who uses the console and who started whom.

use super::sys::owned;
use kr_wire::TermSize;
use std::collections::{HashMap, HashSet};
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_GEN_FAILURE, ERROR_INVALID_FUNCTION, FILETIME, GENERIC_READ, GENERIC_WRITE, HANDLE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::{
    AttachConsole, CONSOLE_SCREEN_BUFFER_INFO, FlushConsoleInputBuffer, FreeConsole,
    GetConsoleProcessList, GetConsoleScreenBufferInfo, GetNumberOfConsoleInputEvents, INPUT_RECORD,
    INPUT_RECORD_0, KEY_EVENT, MENU_EVENT, MENU_EVENT_RECORD, PeekConsoleInputW,
    SetConsoleCtrlHandler, WriteConsoleInputW,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThread, GetProcessTimes, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, SetThreadPriority, THREAD_PRIORITY_NORMAL,
    THREAD_PRIORITY_TIME_CRITICAL, WaitForSingleObject,
};

/// The longest that `follow` stays with a program that doesn't read.
const LONGEST: Duration = Duration::from_secs(5);

/// The longest that a console is asked again when it refuses to be taken. It does so for some
/// milliseconds now and then, above all to one that has only just left it.
const REFUSES: Duration = Duration::from_millis(500);

/// The longest that anybody waits for a new size. The console host itself waits for half a second, if
/// the terminal doesn't tell it where the cursor is.
pub const RESIZES: Duration = Duration::from_secs(1);

/// The console that this process has taken to look at it, and how many looks hold it now. A
/// process can use one console at a time.
static TAKEN: Mutex<(u32, usize)> = Mutex::new((0, 0));

/// Set once the console is being closed: no look stays with it then.
static CLOSING: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn stay(_event: u32) -> i32 {
    1
}

/// Nothing that happens to a console that we look at ends us, and Ctrl-C works for what we start: a
/// process group of its own, which a holder has, turns it off for its children.
pub fn keep_running() {
    // SAFETY: the first call turns Ctrl-C back on, the second adds a handler that only returns.
    unsafe {
        SetConsoleCtrlHandler(None, 0);
        SetConsoleCtrlHandler(Some(stay), 1);
    }
}

/// Leaves the console that this process has and takes the one that `member` uses. Windows forgets
/// the handlers whenever that changes, so ours goes in again: a Ctrl-C there mustn't end us.
fn attach(member: u32) -> bool {
    let since = Instant::now();
    loop {
        // SAFETY: no pointers, and a handler that only returns.
        unsafe {
            FreeConsole();
            if AttachConsole(member) != 0 {
                return SetConsoleCtrlHandler(Some(stay), 1) != 0;
            }
        }
        let code = io::Error::last_os_error().raw_os_error().map(|code| code as u32);
        let refused = matches!(code, Some(ERROR_GEN_FAILURE | ERROR_INVALID_FUNCTION));
        if !refused || since.elapsed() >= REFUSES {
            return false;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// A hold on the console that a process uses, for as long as it lives. Looks share it, so that a
/// long one doesn't keep the others waiting.
struct Look;

impl Look {
    fn at(member: u32) -> Option<Look> {
        let mut taken = TAKEN.lock().unwrap_or_else(PoisonError::into_inner);
        let (at, looks) = &mut *taken;
        if *looks == 0 {
            if !attach(member) {
                return None;
            }
            *at = member;
        } else if *at != member {
            return None;
        }
        *looks += 1;
        Some(Look)
    }
}

impl Drop for Look {
    fn drop(&mut self) {
        let mut taken = TAKEN.lock().unwrap_or_else(PoisonError::into_inner);
        taken.1 -= 1;
        if taken.1 == 0 {
            // SAFETY: no pointers.
            unsafe { FreeConsole() };
        }
    }
}

/// Runs `close`, which closes the console that this process looks at, while nothing has it taken:
/// closing a console ends whoever is attached to it.
pub fn closing(close: impl FnOnce()) {
    CLOSING.store(true, Ordering::SeqCst);
    let mut taken = TAKEN.lock().unwrap_or_else(PoisonError::into_inner);
    while taken.1 > 0 {
        drop(taken);
        thread::sleep(Duration::from_millis(1));
        taken = TAKEN.lock().unwrap_or_else(PoisonError::into_inner);
    }
    close();
}

/// The processes that use the console of this process.
pub fn mine() -> Vec<u32> {
    let mut list = vec![0u32; 64];
    loop {
        // SAFETY: the list is as long as the call is told.
        let count = unsafe { GetConsoleProcessList(list.as_mut_ptr(), list.len() as u32) } as usize;
        if count <= list.len() {
            list.truncate(count);
            return list;
        }
        list.resize(count + 16, 0);
    }
}

/// The processes that use the console that `member` uses, without this one. Only for a process
/// that has no console of its own.
pub fn users(member: u32) -> Option<Vec<u32>> {
    let _look = Look::at(member)?;
    let mut list = mine();
    // SAFETY: no pointers.
    list.retain(|&process| process != unsafe { GetCurrentProcessId() });
    (!list.is_empty()).then_some(list)
}

/// Runs `look` with the input of the console that `member` uses.
fn input<T>(member: u32, look: impl FnOnce(HANDLE) -> T) -> Option<T> {
    open("CONIN$\0", member, look)
}

fn open<T>(name: &str, member: u32, look: impl FnOnce(HANDLE) -> T) -> Option<T> {
    let name: Vec<u16> = name.encode_utf16().collect();
    let _look = Look::at(member)?;
    // SAFETY: a name that ends in zero, and a handle that is closed before the console is left.
    unsafe {
        let both = GENERIC_READ | GENERIC_WRITE;
        let shared = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let none = std::ptr::null_mut();
        let opened =
            CreateFileW(name.as_ptr(), both, shared, std::ptr::null(), OPEN_EXISTING, 0, none);
        owned(opened).ok().map(|end| look(end.as_raw_handle()))
    }
}

/// How many keys were typed and not read. Only presses count, and not Shift, Ctrl or Alt alone: a
/// program may leave a release, a change of focus or of size for later.
fn keys(input: HANDLE) -> usize {
    let mut count = 0;
    // SAFETY: a handle that lives, and as many records as the call is told.
    unsafe {
        // A look that fails counts as a key: it is no proof that all was read.
        if GetNumberOfConsoleInputEvents(input, &mut count) == 0 {
            return 1;
        }
        if count == 0 {
            return 0;
        }
        let mut records: Vec<INPUT_RECORD> = vec![std::mem::zeroed(); count as usize];
        if PeekConsoleInputW(input, records.as_mut_ptr(), count, &mut count) == 0 {
            return 1;
        }
        records.truncate(count as usize);
        records
            .iter()
            .filter(|record| u32::from(record.EventType) == KEY_EVENT)
            .map(|record| record.Event.KeyEvent)
            // 0x10 to 0x12 are Shift, Ctrl and Alt. An arrow has no character and counts.
            .filter(|key| key.bKeyDown != 0 && !(0x10..=0x12).contains(&key.wVirtualKeyCode))
            .count()
    }
}

/// How many keys typed at the console that `member` uses nothing has read yet.
pub fn unread(member: u32) -> usize {
    // A console that can't be looked at counts as not read.
    input(member, keys).unwrap_or(1)
}

/// Stays while `program` has keys to read on the console that `member` uses: until it has read
/// them, or, where none show, for `arrives`, or until the console is closed. If it ends meanwhile,
/// what it left is thrown away at once: the input is open already, so one call does that, before a
/// shell that waited for the program reads. It doesn't come back in between, as the program could
/// end just then and the shell be first. It stays no longer with keys that wait once `stopped` says
/// that so many are to be dropped.
pub fn follow(
    member: u32,
    program: &OwnedHandle,
    arrives: Duration,
    stopped: &dyn Fn(usize) -> bool,
) {
    input(member, |input| {
        // Ahead of the shell, which the end of the program wakes at the same moment.
        // SAFETY: this thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
        let (start, mut seen) = (Instant::now(), false);
        loop {
            let left = keys(input);
            seen |= left > 0;
            let read = left == 0 && (seen || start.elapsed() >= arrives);
            let over = start.elapsed() >= LONGEST || CLOSING.load(Ordering::SeqCst);
            // Only with keys there: ours may not have arrived, and would be left for the shell.
            if read || over || left > 0 && stopped(left) {
                break;
            }
            // SAFETY: handles that live through the calls.
            if unsafe { WaitForSingleObject(program.as_raw_handle(), 1) } == WAIT_OBJECT_0 {
                unsafe { FlushConsoleInputBuffer(input) };
                break;
            }
        }
        // SAFETY: this thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL) };
    });
}

/// Returns when the console that `member` uses has this size, which its host was told, and an event
/// that means nothing lies behind it. Cygwin, up to 3.6.12 at least, can take one event too many off
/// the input when the size changes, the next one that comes, and that would be a key. Without the
/// size it returns after `RESIZES`, or once `newest` says that there is another size.
pub fn settle(member: u32, size: TermSize, newest: &dyn Fn() -> bool) {
    let start = Instant::now();
    let goes_on = || newest() && !CLOSING.load(Ordering::SeqCst);
    open("CONOUT$\0", member, |output| {
        while goes_on() && start.elapsed() < RESIZES && !has_size(output, size) {
            thread::sleep(Duration::from_millis(1));
        }
    });
    if goes_on() {
        input(member, |input| {
            // Windows keeps this one for itself, and programs are told to ignore it. A key that is
            // let go would not do: newer console hosts make no event of that.
            let nothing = INPUT_RECORD {
                EventType: MENU_EVENT as u16,
                Event: INPUT_RECORD_0 { MenuEvent: MENU_EVENT_RECORD { dwCommandId: 0 } },
            };
            // SAFETY: a handle that lives, one record and a pointer to the count of it.
            unsafe { WriteConsoleInputW(input, &nothing, 1, &mut 0) };
        });
    }
}

fn has_size(output: HANDLE, size: TermSize) -> bool {
    // SAFETY: a handle that lives, and a pointer to what the call fills.
    let window = unsafe {
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(output, &mut info) == 0 {
            return false;
        }
        info.srWindow
    };
    let is =
        |from: i16, to: i16, count: u16| i32::from(to) - i32::from(from) + 1 == i32::from(count);
    is(window.Left, window.Right, size.cols) && is(window.Top, window.Bottom, size.rows)
}

/// Throws away what was typed and not read.
pub fn flush(member: u32) {
    // SAFETY: a handle that lives through the call.
    input(member, |input| unsafe { FlushConsoleInputBuffer(input) });
}

/// The same, and the characters that it was, but for a key that came without one. Nobody has taken
/// those out. In one call, as a shell that comes to read between two would run the end of a line.
pub fn take(member: u32) -> Vec<u16> {
    let taken = input(member, |input| {
        let mut count = 0;
        // SAFETY: a handle that lives, and as many records as the call is told. Without waiting,
        // because somebody else may have read them just now.
        let records = unsafe {
            let known = GetNumberOfConsoleInputEvents(input, &mut count) != 0;
            // Some more may have come since.
            let mut records: Vec<INPUT_RECORD> = vec![std::mem::zeroed(); count as usize + 64];
            let most = records.len() as u32;
            let into = records.as_mut_ptr();
            let read = known
                && ReadConsoleInputExW(input, into, most, &mut count, CONSOLE_READ_NOWAIT) != 0;
            if !read || count >= most {
                FlushConsoleInputBuffer(input);
                return Vec::new();
            }
            records.truncate(count as usize);
            records
        };
        let mut all = Vec::new();
        for record in records.iter().filter(|record| u32::from(record.EventType) == KEY_EVENT) {
            // SAFETY: the record says that it is a key, and either form of its character is one.
            let (key, character) = unsafe {
                let key = record.Event.KeyEvent;
                (key, key.uChar.UnicodeChar)
            };
            // What the keyboard has no key for comes with the release of Alt.
            if character != 0 && (key.bKeyDown != 0 || key.wVirtualKeyCode == 0x12) {
                all.extend(std::iter::repeat_n(character, key.wRepeatCount.into()));
            }
        }
        all
    });
    taken.unwrap_or_default()
}

const CONSOLE_READ_NOWAIT: u16 = 2;

// `windows-sys` doesn't have it.
#[link(name = "kernel32.dll", kind = "raw-dylib", modifiers = "+verbatim")]
unsafe extern "system" {
    fn ReadConsoleInputExW(
        input: HANDLE,
        records: *mut INPUT_RECORD,
        most: u32,
        count: *mut u32,
        flags: u16,
    ) -> i32;
}

/// Every process with the one that started it and the name of its file.
pub fn processes() -> HashMap<u32, (u32, String)> {
    let mut all = HashMap::new();
    // SAFETY: a snapshot of the processes, walked with the structure that it takes.
    unsafe {
        let Ok(snapshot) = owned(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)) else {
            return all;
        };
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
        while more != 0 {
            let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            all.insert(entry.th32ProcessID, (entry.th32ParentProcessID, name));
            more = Process32NextW(snapshot.as_raw_handle(), &mut entry);
        }
    }
    all
}

/// When a process started, to tell which of two is newer.
pub fn started(process: u32) -> u64 {
    // SAFETY: a handle that closes itself, and four times that the call fills in.
    unsafe {
        let Ok(handle) = owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process)) else {
            return 0;
        };
        let mut times: [FILETIME; 4] = std::mem::zeroed();
        let [created, exited, kernel, user] = &mut times;
        if GetProcessTimes(handle.as_raw_handle(), created, exited, kernel, user) == 0 {
            return 0;
        }
        (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)
    }
}

/// The process in front of the shell's console. A shell waits for the program that it runs, so
/// that is the newest one that the shell started itself. A program that lost whoever started it,
/// such as a server that a coding agent left running, doesn't come before it. Where the shell
/// started none that is there (programs of MSYS have no starter that is still there), it is the
/// newest of those that no other one of them started, and the shell when it is alone.
pub fn front(shell: u32) -> u32 {
    let Some(users) = users(shell) else { return shell };
    front_of(shell, &users, &processes())
}

fn front_of(shell: u32, users: &[u32], all: &HashMap<u32, (u32, String)>) -> u32 {
    // The list can still hold one that has gone.
    let there = users.iter().copied().filter(|process| all.contains_key(process));
    let others: HashSet<u32> = there.filter(|&process| process != shell).collect();
    let born = started(shell);
    let newest = |these: Vec<u32>| these.into_iter().max_by_key(|&process| started(process));
    let by = |process: &u32| all.get(process).map(|&(parent, _)| parent);
    let own = others.iter().filter(|&process| by(process) == Some(shell)).copied();
    newest(own.filter(|&process| started(process) >= born).collect())
        .or_else(|| {
            let roots = others
                .iter()
                .filter(|&process| by(process).is_none_or(|parent| !others.contains(&parent)));
            newest(roots.copied().collect())
        })
        .unwrap_or(shell)
}

/// Whether `program` is what is in front on the shell's console, or was started by it, as a coding
/// agent that a script runs is.
pub fn reads(shell: u32, program: u32) -> bool {
    let Some(users) = users(shell) else { return false };
    let all = processes();
    let front = front_of(shell, &users, &all);
    let mut at = program;
    // More steps than any program is deep, so that numbers that were used again can't loop.
    for _ in 0..64 {
        if at == front {
            return true;
        }
        // The shell reads again once nothing is before it.
        if at == shell {
            return false;
        }
        let Some(&(parent, _)) = all.get(&at) else { return false };
        // An older number that was used again is not what started it.
        if started(parent) > started(at) {
            return false;
        }
        at = parent;
    }
    false
}

/// Nothing but the shell uses its console. No, when that can't be told.
pub fn alone(shell: u32) -> bool {
    users(shell).is_some_and(|users| users.iter().all(|&process| process == shell))
}
