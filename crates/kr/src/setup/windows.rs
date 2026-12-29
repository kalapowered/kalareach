// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What setup and uninstall do only on Windows: `kr` on the person's PATH, so that a cmd window and
//! the Run box find it, and taking away a folder that holds a program that still runs.

use crate::paths;
use kr_hold::windows::sys;
use std::io;
use std::path::Path;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};

/// Puts `bin` at the end of the person's PATH. Says whether it wasn't there.
pub fn add_to_path() -> io::Result<bool> {
    let ours = paths::root().join("bin").display().to_string();
    let (path, kind) = read_path()?;
    if path.split(';').any(|entry| same(entry, &ours)) {
        return Ok(false);
    }
    let gap = if path.is_empty() || path.ends_with(';') { "" } else { ";" };
    write_path(&format!("{path}{gap}{ours}"), kind)?;
    Ok(true)
}

pub fn remove_from_path() -> io::Result<()> {
    let ours = paths::root().join("bin").display().to_string();
    let (path, kind) = read_path()?;
    let kept: Vec<&str> = path.split(';').filter(|entry| !same(entry, &ours)).collect();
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

/// Removes a folder and what is in it. A program that runs can't be deleted, only moved, so what
/// open terminals still run goes to the temporary folder.
pub fn remove_tree(root: &Path) -> io::Result<()> {
    let aside = std::env::temp_dir().join(format!("kalareach-removed-{}", std::process::id()));
    remove_into(root, &aside, &mut 0)
}

fn remove_into(folder: &Path, aside: &Path, moved: &mut u32) -> io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        // A link to a folder is removed, not followed.
        if entry.file_type()?.is_dir() {
            remove_into(&path, aside, moved)?;
        } else if std::fs::remove_file(&path).is_err() && std::fs::remove_dir(&path).is_err() {
            std::fs::create_dir_all(aside)?;
            *moved += 1;
            std::fs::rename(&path, aside.join(format!("{moved}")))?;
        }
    }
    std::fs::remove_dir(folder)
}
