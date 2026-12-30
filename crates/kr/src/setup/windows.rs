// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What setup and uninstall do only on Windows: `kr` on the person's PATH, so that a cmd window and
//! the Run box find it, the entry under Settings > Apps, and taking away a folder that holds a
//! program that still runs.

use crate::paths;
use crate::update::VERSION;
use kr_hold::windows::sys;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    ERROR_DIR_NOT_EMPTY, ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_SUCCESS,
};
use windows_sys::Win32::System::Console::GetConsoleProcessList;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RRF_NOEXPAND,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegDeleteKeyW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};

/// Puts `bin` at the end of the person's PATH. Says whether it wasn't there.
pub fn add_to_path() -> io::Result<bool> {
    let ours = paths::program_root().join("bin").display().to_string();
    let (path, kind) = read_path()?;
    if path.split(';').any(|entry| same(entry, &ours)) {
        return Ok(false);
    }
    let gap = if path.is_empty() || path.ends_with(';') { "" } else { ";" };
    write_path(&format!("{path}{gap}{ours}"), kind)?;
    Ok(true)
}

pub fn remove_from_path() -> io::Result<()> {
    // Either place, as this runs when the folders are gone already. Another `KR_HOME` has only its
    // own, and leaves the other where it is.
    let real = std::env::var_os("KR_HOME").is_none();
    let ours: Vec<String> = [Some(paths::root()), paths::windows_program_root().filter(|_| real)]
        .into_iter()
        .flatten()
        .map(|folder| folder.join("bin").display().to_string())
        .collect();
    let (path, kind) = read_path()?;
    let kept: Vec<&str> =
        path.split(';').filter(|entry| !ours.iter().any(|ours| same(entry, ours))).collect();
    if kept.len() == path.split(';').count() {
        return Ok(());
    }
    write_path(&kept.join(";"), kind)
}

fn same(entry: &str, ours: &str) -> bool {
    entry.trim_end_matches('\\').eq_ignore_ascii_case(ours)
}

/// The value as it is written, with its variables, and what kind of value it is.
fn read_path() -> io::Result<(String, REG_VALUE_TYPE)> {
    let (key, value) = (sys::wide("Environment"), sys::wide("Path"));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut units = vec![0u16; 32 * 1024];
    let (mut kind, mut size) = (REG_EXPAND_SZ, (units.len() * 2) as u32);
    // SAFETY: two names that end with a NUL, and a buffer of the size that is said.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            flags,
            &mut kind,
            units.as_mut_ptr().cast(),
            &mut size,
        )
    };
    match code {
        ERROR_SUCCESS => {
            let length = units.iter().position(|&unit| unit == 0).unwrap_or(0);
            Ok((String::from_utf16_lossy(&units[..length]), kind))
        }
        ERROR_FILE_NOT_FOUND => Ok((String::new(), REG_EXPAND_SZ)),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn write_path(path: &str, kind: REG_VALUE_TYPE) -> io::Result<()> {
    let (key, value) = (sys::wide("Environment"), sys::wide("Path"));
    let data = sys::wide(path);
    // SAFETY: names that end with a NUL, and as many bytes of data as are said.
    let code = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            kind,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    // So that windows that are opened from now on have it.
    let what = sys::wide("Environment");
    // SAFETY: a name that ends with a NUL, which stays for as long as the call waits.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            what.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            2000,
            std::ptr::null_mut(),
        );
    }
    Ok(())
}

/// Where Settings > Apps looks for the programs of one person.
const APP: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\KalaReach";

/// Lists KalaReach under Settings > Apps, where Uninstall runs `kr uninstall`.
pub fn list_app(version: &str) -> io::Result<()> {
    let program = paths::bin().display().to_string();
    let folder = paths::program_root().display().to_string();
    let size = std::fs::metadata(paths::bin()).map_or(0, |file| file.len() / 1024) as u32;
    let text = [
        ("DisplayName", kr_brand::NAME),
        ("DisplayVersion", version),
        ("Publisher", kr_brand::COMPANY),
        ("DisplayIcon", &program),
        ("InstallLocation", &folder),
        ("UninstallString", &format!("\"{program}\" uninstall")),
        ("URLInfoAbout", kr_brand::SITE),
    ];
    for (name, value) in text {
        let data = sys::wide(value);
        set_value(name, REG_SZ, data.as_ptr().cast(), data.len() * 2)?;
    }
    for (name, value) in [("NoModify", 1u32), ("NoRepair", 1), ("EstimatedSize", size)] {
        set_value(name, REG_DWORD, (&raw const value).cast(), size_of::<u32>())?;
    }
    Ok(())
}

pub fn unlist_app() {
    let key = sys::wide(APP);
    // SAFETY: a name that ends with a NUL. A key that isn't there is left alone.
    unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, key.as_ptr()) };
}

/// After an update, Settings shows the version that runs.
pub fn show_version() {
    // A test copy, or a new version on trial in a home of its own, says nothing about the real one.
    if std::env::var_os("KR_HOME").is_some() {
        return;
    }
    let (key, value) = (sys::wide(APP), sys::wide("DisplayVersion"));
    let mut units = [0u16; 64];
    let mut size = size_of_val(&units) as u32;
    // SAFETY: names that end with a NUL, and a buffer of the size that is said.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            units.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let length = units.iter().position(|&unit| unit == 0).unwrap_or(0);
    if code == ERROR_SUCCESS && String::from_utf16_lossy(&units[..length]) != VERSION {
        let data = sys::wide(VERSION);
        let _ = set_value("DisplayVersion", REG_SZ, data.as_ptr().cast(), data.len() * 2);
    }
}

fn set_value(name: &str, kind: REG_VALUE_TYPE, data: *const u8, size: usize) -> io::Result<()> {
    let (key, name) = (sys::wide(APP), sys::wide(name));
    // SAFETY: names that end with a NUL, and as many bytes of data as are said.
    let code = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            kind,
            data.cast(),
            size as u32,
        )
    };
    match code {
        ERROR_SUCCESS => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// Settings > Apps runs us in a console of our own, which closes when we end. So that what we said
/// can be read, it waits for Enter there.
pub fn keep_window() {
    let mut list = [0u32; 2];
    // SAFETY: a buffer of the length that is said.
    if unsafe { GetConsoleProcessList(list.as_mut_ptr(), 2) } == 1 {
        println!("Press Enter to close this window.");
        let _ = io::stdin().read_line(&mut String::new());
    }
}

/// Removes a folder and what is in it. A program that runs can't be deleted, only moved, so what
/// open terminals still run goes to the temporary folder. Where a link stands for the folder, only
/// the link goes: reading through it would take what it points at.
pub fn remove_tree(root: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(root)?.is_symlink() {
        return std::fs::remove_dir(root);
    }
    let aside = temporary(root).join(format!("kalareach-removed-{}", std::process::id()));
    remove_into(root, &aside)
}

/// A program that runs can be moved within its drive only, and TEMP may be on another one. Then
/// it is Windows' own temporary folder, which is on the drive of the person's folders.
fn temporary(root: &Path) -> PathBuf {
    let temp = std::env::temp_dir();
    let drive =
        |path: &Path| path.components().next().map(|at| at.as_os_str().to_ascii_uppercase());
    match std::env::var_os("LOCALAPPDATA") {
        Some(local) if drive(&temp) != drive(root) => Path::new(&local).join("Temp"),
        _ => temp,
    }
}

fn remove_into(folder: &Path, aside: &Path) -> io::Result<()> {
    // One count for the whole run: a second folder must not take the names of the first one's
    // programs, which still run.
    static MOVED: AtomicU32 = AtomicU32::new(0);
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        // A link to a folder is removed, not followed.
        if entry.file_type()?.is_dir() {
            remove_into(&path, aside)?;
        } else if std::fs::remove_file(&path).is_err() && std::fs::remove_dir(&path).is_err() {
            std::fs::create_dir_all(aside)?;
            let moved = MOVED.fetch_add(1, Ordering::Relaxed);
            std::fs::rename(&path, aside.join(moved.to_string()))?;
        }
    }
    // A folder that a process has as its own stays, and so does one with a file whose removal
    // waits for somebody to let go of it. The process that watched the main process is still
    // leaving, so this waits a moment for it.
    let held = [ERROR_SHARING_VIOLATION, ERROR_DIR_NOT_EMPTY];
    for _ in 0..50 {
        match std::fs::remove_dir(folder) {
            Err(error) if held.iter().any(|&held| error.raw_os_error() == Some(held as i32)) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            done => return done,
        }
    }
    std::fs::remove_dir(folder)
}
