// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The pseudoconsole: the one that came inside this program, if it carries one, otherwise the one
//! in Windows. The newer one passes on pictures and more, and echoes keys ten times sooner.

use super::console;
use super::spawn::{Attributes, command_line, environment};
use super::sys::{check, owned, wide};
use kr_wire::TermSize;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, EXTENDED_STARTUPINFO_PRESENT,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// The three calls, from either place.
#[derive(Clone, Copy)]
struct Api {
    create: unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> i32,
    resize: unsafe extern "system" fn(HPCON, COORD) -> i32,
    close: unsafe extern "system" fn(HPCON),
}

const INBOX: Api =
    Api { create: CreatePseudoConsole, resize: ResizePseudoConsole, close: ClosePseudoConsole };

/// `root` is `kr`'s folder, where the files that it carries are unpacked.
#[cfg(not(bundled_conpty))]
fn api(_root: &Path) -> Api {
    INBOX
}

#[cfg(bundled_conpty)]
fn api(root: &Path) -> Api {
    // A virus scanner can take the files away. The one in Windows is still there then.
    bundled::load(root).unwrap_or(INBOX)
}

#[cfg(bundled_conpty)]
mod bundled {
    use super::{Api, wide};
    use std::io;
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };

    const FILES: [(&str, &[u8]); 2] = [
        ("conpty.dll", include_bytes!(concat!(env!("OUT_DIR"), "/conpty.dll"))),
        ("OpenConsole.exe", include_bytes!(concat!(env!("OUT_DIR"), "/OpenConsole.exe"))),
    ];

    /// A folder for each version of the files, because running sessions hold them.
    fn unpack(root: &Path) -> io::Result<PathBuf> {
        let all = root.join("conpty");
        let folder = all.join(env!("KR_CONPTY_ID"));
        let whole = || {
            FILES.iter().all(|(name, bytes)| {
                folder.join(name).metadata().is_ok_and(|file| file.len() == bytes.len() as u64)
            })
        };
        if whole() {
            return Ok(folder);
        }
        let new = all.join(format!(".new-{}", std::process::id()));
        std::fs::create_dir_all(&new)?;
        for (name, bytes) in FILES {
            std::fs::write(new.join(name), bytes)?;
        }
        let _ = std::fs::remove_dir_all(&folder);
        // Another holder may have been quicker, which is as good.
        let moved = std::fs::rename(&new, &folder);
        if moved.is_err() {
            let _ = std::fs::remove_dir_all(&new);
        }
        if whole() {
            Ok(folder)
        } else {
            Err(moved.err().unwrap_or(io::ErrorKind::NotFound.into()))
        }
    }

    pub fn load(root: &Path) -> io::Result<Api> {
        // By its full path, so that no other file of that name can stand in for it.
        let file = wide(unpack(root)?.join("conpty.dll"));
        // SAFETY: a path that ends in NUL. The library stays loaded as long as the process.
        let library = unsafe {
            LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH)
        };
        if library.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: names that end in NUL.
        let find = |name: &[u8]| unsafe { GetProcAddress(library, name.as_ptr()) };
        let (Some(create), Some(resize), Some(close)) = (
            find(b"ConptyCreatePseudoConsole\0"),
            find(b"ConptyResizePseudoConsole\0"),
            find(b"ConptyClosePseudoConsole\0"),
        ) else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        // SAFETY: the exports of conpty.dll have the signatures of the calls that they replace.
        unsafe {
            Ok(Api {
                create: std::mem::transmute(create),
                resize: std::mem::transmute(resize),
                close: std::mem::transmute(close),
            })
        }
    }
}

pub struct Pseudoconsole {
    api: Api,
    /// Nothing once it is closed.
    handle: Mutex<Option<HPCON>>,
}

impl Pseudoconsole {
    /// Also the end that takes what is typed and the end that gives what comes out.
    pub fn open(root: &Path, size: TermSize) -> io::Result<(Pseudoconsole, File, File)> {
        let api = api(root);
        let (typed_out, typed_in) = io::pipe()?;
        let (printed_out, printed_in) = io::pipe()?;
        let (typed_out, typed_in) = (OwnedHandle::from(typed_out), OwnedHandle::from(typed_in));
        let (printed_out, printed_in) =
            (OwnedHandle::from(printed_out), OwnedHandle::from(printed_in));
        let mut handle: HPCON = 0;
        // SAFETY: two handles that live through the call, which keeps its own copies.
        let result = unsafe {
            (api.create)(
                coord(size),
                typed_out.as_raw_handle(),
                printed_in.as_raw_handle(),
                0,
                &mut handle,
            )
        };
        if result < 0 {
            return Err(io::Error::other(format!("no pseudoconsole (0x{result:08x})")));
        }
        let console = Pseudoconsole { api, handle: Mutex::new(Some(handle)) };
        Ok((console, File::from(typed_in), File::from(printed_out)))
    }

    fn handle(&self) -> std::sync::MutexGuard<'_, Option<HPCON>> {
        self.handle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a program in it. Its handle and its number.
    pub fn spawn(
        &self,
        program: &Path,
        args: &[&OsStr],
        env: &[(OsString, OsString)],
        folder: &Path,
    ) -> io::Result<(OwnedHandle, u32)> {
        let guard = self.handle();
        let console = guard.ok_or(io::ErrorKind::NotConnected)?;
        let mut attributes = Attributes::new(1)?;
        // The attribute is the handle itself, not a pointer to it.
        attributes.set(
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            console as *const _,
            size_of::<HPCON>(),
        )?;
        // SAFETY: plain data, and all zeroes is its start.
        let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = attributes.list();
        // Null handles, or a holder's own redirected ones would reach the shell instead.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        let name = wide(program);
        let mut line = command_line(program, args);
        let block = environment(env);
        let folder = wide(folder);
        // SAFETY: plain data.
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: texts that end in NUL and structures that live through the call.
        check(unsafe {
            CreateProcessW(
                name.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                block.as_ptr().cast(),
                folder.as_ptr(),
                &startup.StartupInfo,
                &mut process,
            )
        })?;
        drop(owned(process.hThread)?);
        Ok((owned(process.hProcess)?, process.dwProcessId))
    }

    pub fn resize(&self, size: TermSize) {
        if let Some(handle) = *self.handle() {
            // SAFETY: a pseudoconsole that isn't closed, because the lock is held.
            unsafe { (self.api.resize)(handle, coord(size)) };
        }
    }

    /// Ends every program that still uses it, the way closing a terminal window does. Whoever
    /// reads the output goes on until it ends: older Windows waits for that here.
    pub fn close(&self) {
        let handle = self.handle().take();
        if let Some(handle) = handle {
            // SAFETY: taken out, so it is closed once.
            console::closing(|| unsafe { (self.api.close)(handle) });
        }
    }
}

fn coord(size: TermSize) -> COORD {
    let fit = |n: u16| n.clamp(1, i16::MAX as u16) as i16;
    COORD { X: fit(size.cols), Y: fit(size.rows) }
}
