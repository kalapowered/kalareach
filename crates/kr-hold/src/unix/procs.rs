// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Who runs in a terminal session: every process of the session that the shell leads, whether in
//! front, in the background or disowned. A process that detached with `setsid` has left it.

pub struct Process {
    pub pid: i32,
    pub group: i32,
}

/// The processes of the session that `leader` leads, without the dead ones.
#[cfg(target_os = "linux")]
pub fn session(leader: i32) -> Vec<Process> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .filter_map(|entry| {
            let pid: i32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
            // The name is in parentheses and may hold anything.
            let after = stat.iter().rposition(|&byte| byte == b')')? + 1;
            let mut fields = std::str::from_utf8(&stat[after..]).ok()?.split_ascii_whitespace();
            let state = fields.next()?;
            let _parent = fields.next()?;
            let group = fields.next()?.parse().ok()?;
            let sid: i32 = fields.next()?.parse().ok()?;
            (sid == leader && state != "Z" && state != "X").then_some(Process { pid, group })
        })
        .collect()
}

/// The name of the program that a process runs.
#[cfg(target_os = "linux")]
pub fn program(pid: i32) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let name = path.file_name()?.to_str()?;
    Some(name.strip_suffix(" (deleted)").unwrap_or(name).to_owned())
}

#[cfg(target_os = "macos")]
pub fn program(pid: i32) -> Option<String> {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is as long as the call is told.
    let len = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let path = std::str::from_utf8(path.get(..usize::try_from(len).ok()?)?).ok()?;
    path.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_owned)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn program(_pid: i32) -> Option<String> {
    None
}

/// It asked not to hear a hangup, the way `nohup` does.
#[cfg(target_os = "linux")]
pub fn ignores_hangup(pid: i32) -> bool {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let mask = status.lines().find_map(|line| line.strip_prefix("SigIgn:"));
    let mask = mask.and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok()).unwrap_or(0);
    mask & (1 << (libc::SIGHUP - 1)) != 0
}

#[cfg(target_os = "macos")]
pub fn session(leader: i32) -> Vec<Process> {
    // SAFETY: a null buffer only asks how many there are.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let mut pids = vec![0i32; count.max(0) as usize + 64];
    let bytes = (pids.len() * size_of::<i32>()) as i32;
    // SAFETY: the buffer is `bytes` long.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(count.max(0) as usize);
    pids.into_iter()
        // SAFETY: takes no pointer.
        .filter(|&pid| pid > 0 && unsafe { libc::getsid(pid) } == leader)
        .filter_map(|pid| {
            // SAFETY: the structure is plain data and the call gets its size.
            unsafe {
                let mut info: libc::proc_bsdinfo = std::mem::zeroed();
                let size = size_of::<libc::proc_bsdinfo>() as i32;
                let got = libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    std::ptr::from_mut(&mut info).cast(),
                    size,
                );
                // A dead process that nobody has collected gives nothing.
                (got == size && info.pbi_status != libc::SZOMB)
                    .then_some(Process { pid, group: info.pbi_pgid as i32 })
            }
        })
        .collect()
}

#[cfg(target_os = "macos")]
pub fn ignores_hangup(pid: i32) -> bool {
    // `struct kinfo_proc` of <sys/sysctl.h>, which `libc` doesn't have: 648 bytes, with
    // `kp_proc.p_sigignore` at 232. It is the same on both kinds of Mac and part of the system's
    // stable interface.
    let mut info = [0u8; 648];
    let mut len = info.len();
    let mut name = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    // SAFETY: the buffer is `len` long and the name has four parts.
    let got = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            4,
            info.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if got != 0 || len != info.len() {
        return false;
    }
    let mask = u32::from_ne_bytes([info[232], info[233], info[234], info[235]]);
    mask & (1 << (libc::SIGHUP - 1)) != 0
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn session(_leader: i32) -> Vec<Process> {
    Vec::new()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn ignores_hangup(_pid: i32) -> bool {
    false
}
