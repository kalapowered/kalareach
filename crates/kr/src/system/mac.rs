// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What only macOS does.

use std::ffi::{CStr, CString, c_void};
use std::path::PathBuf;

/// The processes of a process group.
pub fn members(group: u32) -> Vec<u32> {
    let mut pids = [0i32; 256];
    // SAFETY: the buffer is as long as we say.
    let count = unsafe {
        libc::proc_listpgrppids(
            group as libc::pid_t,
            pids.as_mut_ptr().cast::<c_void>(),
            size_of_val(&pids) as i32,
        )
    };
    let count = usize::try_from(count).unwrap_or(0).min(pids.len());
    pids[..count].iter().filter(|pid| **pid > 0).map(|pid| *pid as u32).collect()
}

pub fn exe(pid: u32) -> Option<PathBuf> {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is as long as we say.
    let len = unsafe {
        libc::proc_pidpath(pid as i32, path.as_mut_ptr().cast::<c_void>(), path.len() as u32)
    };
    let len = usize::try_from(len).ok().filter(|len| *len > 0)?;
    Some(PathBuf::from(String::from_utf8_lossy(&path[..len]).into_owned()))
}

/// The command line of a process.
pub fn args(pid: u32) -> Vec<String> {
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
    let mut len = 0;
    // SAFETY: a null buffer only asks for the length.
    let asked = unsafe {
        libc::sysctl(name.as_mut_ptr(), 3, std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0)
    };
    if asked != 0 || len < 4 {
        return Vec::new();
    }
    let mut buffer = vec![0u8; len];
    // SAFETY: the buffer is `len` bytes long.
    let read = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast::<c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return Vec::new();
    }
    // The number of arguments, the path of the program, some zero bytes, then the arguments.
    let count = i32::from_ne_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]);
    let rest = &buffer[4..len];
    let Some(path_end) = rest.iter().position(|byte| *byte == 0) else { return Vec::new() };
    let rest = &rest[path_end..];
    let start = rest.iter().position(|byte| *byte != 0).unwrap_or(rest.len());
    rest[start..]
        .split(|byte| *byte == 0)
        .take(usize::try_from(count).unwrap_or(0))
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect()
}

pub fn cwd(pid: u32) -> Option<PathBuf> {
    // SAFETY: a zeroed proc_vnodepathinfo is valid, and proc_pidinfo fills at most its size.
    let info = unsafe {
        let mut info: libc::proc_vnodepathinfo = std::mem::zeroed();
        let size = size_of::<libc::proc_vnodepathinfo>() as i32;
        let got = libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&raw mut info).cast::<c_void>(),
            size,
        );
        (got == size).then_some(info)
    }?;
    // SAFETY: the path ends with a zero byte.
    let path = unsafe { CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr().cast()) };
    Some(PathBuf::from(path.to_string_lossy().into_owned()))
}

fn sysctl_text(name: &str) -> String {
    let Ok(name) = CString::new(name) else { return String::new() };
    let mut buffer = [0u8; 256];
    let mut len = buffer.len();
    // SAFETY: the buffer is `len` bytes long.
    let got = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast::<c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if got != 0 {
        return String::new();
    }
    let text = &buffer[..len];
    String::from_utf8_lossy(text).trim_end_matches('\0').to_owned()
}

pub fn boot_id() -> String {
    sysctl_text("kern.bootsessionuuid")
}

pub fn system_version() -> String {
    format!("macOS {}", sysctl_text("kern.osproductversion"))
}

pub fn machine_name() -> String {
    // The name in System Settings, which is not the host name.
    let said = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_default();
    if said.is_empty() { sysctl_text("kern.hostname") } else { said }
}
