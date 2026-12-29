// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Starting processes: the words and variables as Windows takes them, and processes that don't
//! belong to whoever starts them.

use super::sys::{check, owned, wide};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, HANDLE,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_CONSOLE, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
};

/// The list of extra things that a new process gets.
pub(crate) struct Attributes {
    /// Words, so that it is aligned.
    memory: Vec<u64>,
}

impl Attributes {
    pub fn new(count: u32) -> io::Result<Attributes> {
        let mut size = 0;
        // SAFETY: the first call only says how much is needed, the second sets that much up.
        unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), count, 0, &mut size);
            let mut list = Attributes { memory: vec![0; size.div_ceil(8)] };
            check(InitializeProcThreadAttributeList(list.list(), count, 0, &mut size))?;
            Ok(list)
        }
    }

    pub fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.memory.as_mut_ptr().cast()
    }

    /// `value` has to live as long as this list.
    pub fn set(&mut self, what: usize, value: *const c_void, size: usize) -> io::Result<()> {
        // SAFETY: the list was set up, and the caller keeps the value.
        check(unsafe {
            UpdateProcThreadAttribute(
                self.list(),
                0,
                what,
                value,
                size,
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the list was set up in `new`.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

/// The program and its words as one line, quoted the way the C runtime takes it apart again.
pub fn command_line(program: &Path, args: &[&OsStr]) -> Vec<u16> {
    let mut line = Vec::new();
    for word in std::iter::once(program.as_os_str()).chain(args.iter().copied()) {
        if !line.is_empty() {
            line.push(u16::from(b' '));
        }
        quote(&mut line, word);
    }
    line.push(0);
    line
}

fn quote(line: &mut Vec<u16>, word: &OsStr) {
    let (space, quote_mark, slash) = (u16::from(b' '), u16::from(b'"'), u16::from(b'\\'));
    let units: Vec<u16> = word.encode_wide().collect();
    if !units.is_empty() && !units.iter().any(|&u| u == space || u == 9 || u == quote_mark) {
        line.extend(units);
        return;
    }
    line.push(quote_mark);
    let mut slashes = 0;
    for unit in units {
        if unit == slash {
            slashes += 1;
        } else {
            if unit == quote_mark {
                // Each backslash before a quote counts twice, and one more for the quote.
                line.extend(std::iter::repeat_n(slash, slashes + 1));
            }
            slashes = 0;
        }
        line.push(unit);
    }
    line.extend(std::iter::repeat_n(slash, slashes));
    line.push(quote_mark);
}

/// Variables as Windows takes them: "name=value" after each other, sorted without regard to case,
/// which is also how two names are the same. The last one counts.
pub fn environment(env: &[(OsString, OsString)]) -> Vec<u16> {
    let sorted: BTreeMap<String, (&OsStr, &OsStr)> = env
        .iter()
        .map(|(name, value)| {
            (name.to_string_lossy().to_uppercase(), (name.as_os_str(), value.as_os_str()))
        })
        .collect();
    let mut block = Vec::new();
    for (name, value) in sorted.values() {
        block.extend(name.encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

/// What a detached process has of a console.
#[derive(Clone, Copy)]
pub enum Console {
    /// None at all. It may look at the consoles of others.
    None,
    /// One that nobody sees, which the programs that it starts use too. Without it, each of
    /// those would open a window.
    Hidden,
}

/// What a detached process reads from and writes to. Nothing where there is none.
#[derive(Default)]
pub struct Stdio<'a> {
    pub input: Option<&'a dyn AsRawHandle>,
    pub output: Option<&'a dyn AsRawHandle>,
    pub errors: Option<&'a dyn AsRawHandle>,
}

/// Starts a program that lives on when its starter is gone: apart from the starter's console, out
/// of the job that would end it with an SSH login, and with no handle but these three. Without the
/// last, a script that reads what `kr` says would wait as long as the session lives.
pub fn detached(
    program: &Path,
    args: &[&OsStr],
    env: &[(OsString, OsString)],
    folder: &Path,
    stdio: Stdio<'_>,
    console: Console,
) -> io::Result<(OwnedHandle, u32)> {
    let nothing = std::fs::File::options().read(true).write(true).open("NUL")?;
    // Copies that the new process inherits, gone again when this returns.
    let pass = |given: Option<&dyn AsRawHandle>| {
        inheritable(given.map_or(nothing.as_raw_handle(), |handle| handle.as_raw_handle()))
    };
    let copies = [pass(stdio.input)?, pass(stdio.output)?, pass(stdio.errors)?];
    let handles: [HANDLE; 3] = [0, 1, 2].map(|i| copies[i].as_raw_handle());
    let mut attributes = Attributes::new(1)?;
    attributes.set(
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
        handles.as_ptr().cast(),
        size_of_val(&handles),
    )?;
    // SAFETY: plain data, and all zeroes is its start.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = attributes.list();
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        startup.StartupInfo.hStdInput,
        startup.StartupInfo.hStdOutput,
        startup.StartupInfo.hStdError,
    ] = handles;
    let name = wide(program);
    let mut line = command_line(program, args);
    let block = environment(env);
    let folder = wide(folder);
    let flags = match console {
        Console::None => DETACHED_PROCESS,
        Console::Hidden => CREATE_NO_WINDOW,
    } | CREATE_NEW_PROCESS_GROUP
        | CREATE_UNICODE_ENVIRONMENT
        | EXTENDED_STARTUPINFO_PRESENT;
    // Not every job lets go, and then this is as much as can be done.
    for breakaway in [CREATE_BREAKAWAY_FROM_JOB, 0] {
        // SAFETY: plain data.
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: texts that end in NUL and structures that live through the call.
        let made = unsafe {
            CreateProcessW(
                name.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                flags | breakaway,
                block.as_ptr().cast(),
                folder.as_ptr(),
                &startup.StartupInfo,
                &mut process,
            )
        };
        if made != 0 {
            drop(owned(process.hThread)?);
            return Ok((owned(process.hProcess)?, process.dwProcessId));
        }
        let error = io::Error::last_os_error();
        if breakaway == 0 || error.raw_os_error() != Some(ERROR_ACCESS_DENIED as i32) {
            return Err(error);
        }
    }
    Err(io::ErrorKind::PermissionDenied.into())
}

/// Starts a program in a console window of its own, on the screen. It gets the handles of that
/// window, so none are given.
pub fn new_window(
    program: &Path,
    args: &[&OsStr],
    env: &[(OsString, OsString)],
    folder: &Path,
) -> io::Result<()> {
    // SAFETY: plain data, and all zeroes is its start.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb =
        size_of::<windows_sys::Win32::System::Threading::STARTUPINFOW>() as u32;
    let name = wide(program);
    let mut line = command_line(program, args);
    let block = environment(env);
    let folder = wide(folder);
    let flags = CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT;
    for breakaway in [CREATE_BREAKAWAY_FROM_JOB, 0] {
        // SAFETY: plain data.
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: texts that end in NUL and structures that live through the call.
        let made = unsafe {
            CreateProcessW(
                name.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                flags | breakaway,
                block.as_ptr().cast(),
                folder.as_ptr(),
                &startup.StartupInfo,
                &mut process,
            )
        };
        if made != 0 {
            drop(owned(process.hThread)?);
            drop(owned(process.hProcess)?);
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if breakaway == 0 || error.raw_os_error() != Some(ERROR_ACCESS_DENIED as i32) {
            return Err(error);
        }
    }
    Err(io::ErrorKind::PermissionDenied.into())
}

fn inheritable(handle: HANDLE) -> io::Result<OwnedHandle> {
    let mut copy = std::ptr::null_mut();
    // SAFETY: a handle that lives, copied within this process.
    check(unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle,
            GetCurrentProcess(),
            &mut copy,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    })?;
    owned(copy)
}

#[cfg(test)]
mod tests {
    use super::command_line;
    use std::ffi::OsStr;
    use std::path::Path;

    #[test]
    fn words_stay_words() {
        let words = ["plain", "two words", r#"say "hi""#, r"C:\dir\", r"C:\my dir\", ""];
        let words: Vec<&OsStr> = words.iter().map(OsStr::new).collect();
        let line = command_line(Path::new(r"C:\Program Files\x.exe"), &words);
        let line = String::from_utf16_lossy(&line[..line.len() - 1]);
        let want =
            r#""C:\Program Files\x.exe" plain "two words" "say \"hi\"" C:\dir\ "C:\my dir\\" """#;
        assert_eq!(line, want);
    }
}
