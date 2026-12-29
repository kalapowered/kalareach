// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which processes use a console, and which of them a person would say is running there. Windows has
//! no group of processes in front, so this goes by who uses the console and who started whom.

use super::sys::owned;
use std::collections::{HashMap, HashSet};
use std::os::windows::io::AsRawHandle;
use std::sync::{Mutex, PoisonError};
use windows_sys::Win32::Foundation::{FILETIME, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::{
    AttachConsole, FlushConsoleInputBuffer, FreeConsole, GetConsoleProcessList,
    GetNumberOfConsoleInputEvents, INPUT_RECORD, KEY_EVENT, PeekConsoleInputW,
    SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// A process can use one console at a time, so one look at a time.
static LOOKING: Mutex<()> = Mutex::new(());

/// Nothing that happens to a console that we look at ends us, and Ctrl-C works for what we start: a
/// process group of its own, which a holder has, turns it off for its children.
pub fn keep_running() {
    unsafe extern "system" fn stay(_event: u32) -> i32 {
        1
    }
    // SAFETY: the first call turns Ctrl-C back on, the second adds a handler that only returns.
    unsafe {
        SetConsoleCtrlHandler(None, 0);
        SetConsoleCtrlHandler(Some(stay), 1);
    }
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
    let _one = LOOKING.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: no pointers.
    unsafe {
        FreeConsole();
        if AttachConsole(member) == 0 {
            return None;
        }
    }
    let mut list = mine();
    // SAFETY: no pointers.
    unsafe {
        FreeConsole();
        list.retain(|&process| process != GetCurrentProcessId());
    }
    (!list.is_empty()).then_some(list)
}

/// Runs `look` with the input of the console that `member` uses.
fn input<T>(member: u32, look: impl FnOnce(HANDLE) -> T) -> Option<T> {
    let _one = LOOKING.lock().unwrap_or_else(PoisonError::into_inner);
    let name: Vec<u16> = "CONIN$\0".encode_utf16().collect();
    // SAFETY: a name that ends in zero, and a handle that is closed before the console is left.
    unsafe {
        FreeConsole();
        if AttachConsole(member) == 0 {
            return None;
        }
        let both = GENERIC_READ | GENERIC_WRITE;
        let shared = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let none = std::ptr::null_mut();
        let opened =
            CreateFileW(name.as_ptr(), both, shared, std::ptr::null(), OPEN_EXISTING, 0, none);
        let looked = owned(opened).ok().map(|input| look(input.as_raw_handle()));
        FreeConsole();
        looked
    }
}

/// How many characters typed at the console that `member` uses nothing has read yet. Keys that
/// are let go and other events don't count: a program may leave one of those for later.
pub fn unread(member: u32) -> usize {
    input(member, |input| {
        let mut count = 0;
        // SAFETY: a handle that lives, and as many records as the call is told.
        unsafe {
            if GetNumberOfConsoleInputEvents(input, &mut count) == 0 || count == 0 {
                return 0;
            }
            let mut records: Vec<INPUT_RECORD> = vec![std::mem::zeroed(); count as usize];
            if PeekConsoleInputW(input, records.as_mut_ptr(), count, &mut count) == 0 {
                return 0;
            }
            records.truncate(count as usize);
            records
                .iter()
                .filter(|record| u32::from(record.EventType) == KEY_EVENT)
                .map(|record| record.Event.KeyEvent)
                .filter(|key| key.bKeyDown != 0 && key.uChar.UnicodeChar != 0)
                .count()
        }
    })
    .unwrap_or(0)
}

/// Throws away what was typed and not read.
pub fn flush(member: u32) {
    // SAFETY: a handle that lives through the call.
    input(member, |input| unsafe { FlushConsoleInputBuffer(input) });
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

/// The process in front of the shell's console: the newest of those that were not started by
/// another one of them, or the shell when it is alone. Git Bash's programs have no starter that
/// is still there, which makes them such ones too.
pub fn front(shell: u32) -> u32 {
    let Some(users) = users(shell) else { return shell };
    let all = processes();
    let others: HashSet<u32> = users.into_iter().filter(|&process| process != shell).collect();
    others
        .iter()
        .filter(|process| all.get(process).is_none_or(|(parent, _)| !others.contains(parent)))
        .max_by_key(|&&process| started(process))
        .copied()
        .unwrap_or(shell)
}

/// Nothing but the shell uses its console. No, when that can't be told.
pub fn alone(shell: u32) -> bool {
    users(shell).is_some_and(|users| users.iter().all(|&process| process == shell))
}
