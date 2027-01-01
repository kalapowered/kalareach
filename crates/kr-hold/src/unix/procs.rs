// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Who runs in a terminal session: every process of the session that the shell leads, whether in
//! front, in the background or disowned. A process that detached with `setsid` has left it.

#[cfg(target_os = "linux")]
use std::io;

pub struct Process {
    pub pid: i32,
    pub group: i32,
}

/// One of them, as it was at one moment.
pub struct Member {
    pub pid: u32,
    /// The process that started it, or that took it over when that one ended.
    pub parent: u32,
    /// As [`started`] gives it.
    pub started: u64,
}

/// Every process of the session that this shell leads, the shell too. None if one of them couldn't
/// be read, which isn't said of one that has just ended or that is somebody else's.
#[cfg(target_os = "linux")]
pub fn members(shell: u32) -> Option<Vec<Member>> {
    let mut members = Vec::new();
    for entry in std::fs::read_dir("/proc").ok()? {
        let name = entry.ok()?.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse().ok()) else { continue };
        let stat = match std::fs::read(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(e) if is_gone(&e) || e.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(_) => return None,
        };
        let after = stat.iter().rposition(|&byte| byte == b')')? + 1;
        let fields: Vec<&str> =
            std::str::from_utf8(&stat[after..]).ok()?.split_ascii_whitespace().collect();
        let &[state, parent, _, session, ..] = &fields[..] else { return None };
        if session.parse() == Ok(shell) && state != "Z" && state != "X" {
            let (parent, started) = (parent.parse().ok()?, fields.get(19)?.parse().ok()?);
            members.push(Member { pid, parent, started });
        }
    }
    Some(members)
}

#[cfg(target_os = "linux")]
fn is_gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH)
}

#[cfg(target_os = "macos")]
pub fn members(shell: u32) -> Option<Vec<Member>> {
    let leader = i32::try_from(shell).ok()?;
    // SAFETY: takes no pointer.
    let is_one = |pid: i32| unsafe { libc::getsid(pid) } == leader;
    let mut members = Vec::new();
    for pid in everybody()?.into_iter().filter(|&pid| pid > 0 && is_one(pid)) {
        let number = u32::try_from(pid).ok()?;
        match (short_info(pid), started(number)) {
            (Some(info), _) if info.status == libc::SZOMB => {}
            (Some(info), Some(started)) => {
                members.push(Member { pid: number, parent: info.parent, started });
            }
            _ if is_one(pid) => return None,
            // It has just ended.
            _ => {}
        }
    }
    Some(members)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn members(_shell: u32) -> Option<Vec<Member>> {
    None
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

/// The process that started `pid`, or that took it over when that one ended.
#[cfg(target_os = "linux")]
pub fn parent(pid: u32) -> Option<u32> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.iter().rposition(|&byte| byte == b')')? + 1;
    let fields = std::str::from_utf8(&stat[after..]).ok()?;
    fields.split_ascii_whitespace().nth(1)?.parse().ok()
}

#[cfg(target_os = "macos")]
pub fn parent(pid: u32) -> Option<u32> {
    Some(short_info(i32::try_from(pid).ok()?)?.parent)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn parent(_pid: u32) -> Option<u32> {
    None
}

/// The process group of a process that still runs. Nothing for a dead one.
#[cfg(target_os = "linux")]
pub fn group(pid: u32) -> Option<u32> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.iter().rposition(|&byte| byte == b')')? + 1;
    let mut fields = std::str::from_utf8(&stat[after..]).ok()?.split_ascii_whitespace();
    let state = fields.next()?;
    let _parent = fields.next()?;
    let group = fields.next()?.parse().ok()?;
    (state != "Z" && state != "X").then_some(group)
}

#[cfg(target_os = "macos")]
pub fn group(pid: u32) -> Option<u32> {
    let info = short_info(i32::try_from(pid).ok()?)?;
    (info.status != libc::SZOMB).then_some(info.group)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn group(pid: u32) -> Option<u32> {
    // SAFETY: takes no pointer.
    let group = unsafe { libc::getpgid(i32::try_from(pid).ok()?) };
    u32::try_from(group).ok()
}

/// This program of the shell was stopped, as Ctrl+Z does it, and the shell hasn't taken the terminal
/// back from it.
#[cfg(target_os = "macos")]
pub fn stopped_in_front(program: u32, shell: i32) -> bool {
    let info = i32::try_from(program).ok().and_then(short_info);
    info.is_some_and(|info| {
        info.status == libc::SSTOP
            && i32::try_from(info.parent) == Ok(shell)
            && front(shell) == Some(info.group)
    })
}

/// The process group in front in this process's terminal.
#[cfg(target_os = "macos")]
fn front(pid: i32) -> Option<u32> {
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: the structure is plain data and the call gets its size.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let into = std::ptr::from_mut(&mut info).cast();
        let got = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, into, size);
        (got == size).then_some(info.e_tpgid)
    }
}

/// When a process started, as [`crate::proto::Program`] has it. Nothing for one that isn't there.
#[cfg(target_os = "linux")]
pub fn started(pid: u32) -> Option<u64> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.iter().rposition(|&byte| byte == b')')? + 1;
    let fields = std::str::from_utf8(&stat[after..]).ok()?;
    // The 22nd, and the third is the first after the name.
    fields.split_ascii_whitespace().nth(19)?.parse().ok()
}

#[cfg(target_os = "macos")]
pub fn started(pid: u32) -> Option<u64> {
    let info = kinfo(i32::try_from(pid).ok()?)?;
    // `kp_proc.p_starttime`, a `timeval`, comes first.
    let seconds = i64::from_ne_bytes(info[..8].try_into().ok()?);
    let micros = i32::from_ne_bytes(info[8..12].try_into().ok()?);
    Some(seconds as u64 * 1_000_000 + micros as u64)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn started(_pid: u32) -> Option<u64> {
    None
}

/// The name of the program that a process runs. BusyBox is many programs in one, so there it is the
/// one that was asked for.
#[cfg(target_os = "linux")]
pub fn program(pid: i32) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let name = path.file_name()?.to_str()?;
    let name = name.strip_suffix(" (deleted)").unwrap_or(name);
    if name != "busybox" {
        return Some(name.to_owned());
    }
    let args = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let mut args = args.split(|&byte| byte == 0).map(String::from_utf8_lossy);
    let called = args.next()?;
    let called = called.rsplit('/').next()?.trim_start_matches('-');
    let applet = if called == "busybox" { args.next()? } else { called.into() };
    Some(applet.into_owned())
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

/// The number of every process that there is.
#[cfg(target_os = "macos")]
fn everybody() -> Option<Vec<i32>> {
    // SAFETY: a null buffer only asks how many there are.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let mut pids = vec![0i32; count.max(0) as usize + 64];
    let bytes = (pids.len() * size_of::<i32>()) as i32;
    // SAFETY: the buffer is `bytes` long.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(usize::try_from(count).ok().filter(|&count| count > 0)?);
    Some(pids)
}

#[cfg(target_os = "macos")]
pub fn session(leader: i32) -> Vec<Process> {
    everybody()
        .unwrap_or_default()
        .into_iter()
        // SAFETY: takes no pointer.
        .filter(|&pid| pid > 0 && unsafe { libc::getsid(pid) } == leader)
        .filter_map(|pid| {
            let info = short_info(pid)?;
            // A dead process that nobody has collected.
            (info.status != libc::SZOMB).then_some(Process { pid, group: info.group as i32 })
        })
        .collect()
}

/// `struct proc_bsdshortinfo` of <sys/proc_info.h>, which `libc` doesn't have. Unlike the long one,
/// the system gives it out for other people's processes too, and what `sudo` runs counts.
#[cfg(target_os = "macos")]
#[repr(C)]
struct ShortInfo {
    pid: u32,
    parent: u32,
    group: u32,
    status: u32,
    /// The name, flags and users.
    rest: [u32; 12],
}

#[cfg(target_os = "macos")]
fn short_info(pid: i32) -> Option<ShortInfo> {
    /// `PROC_PIDT_SHORTBSDINFO`.
    const SHORT: i32 = 13;
    let size = size_of::<ShortInfo>() as i32;
    // SAFETY: the structure is plain data and the call gets its size.
    unsafe {
        let mut info: ShortInfo = std::mem::zeroed();
        let got = libc::proc_pidinfo(pid, SHORT, 0, std::ptr::from_mut(&mut info).cast(), size);
        (got == size).then_some(info)
    }
}

#[cfg(target_os = "macos")]
pub fn ignores_hangup(pid: i32) -> bool {
    let Some(info) = kinfo(pid) else { return false };
    // `kp_proc.p_sigignore`.
    let mask = u32::from_ne_bytes([info[232], info[233], info[234], info[235]]);
    mask & (1 << (libc::SIGHUP - 1)) != 0
}

/// `struct kinfo_proc` of <sys/sysctl.h>, which `libc` doesn't have: 648 bytes. It is the same on
/// both kinds of Mac and part of the system's stable interface.
#[cfg(target_os = "macos")]
fn kinfo(pid: i32) -> Option<[u8; 648]> {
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
    (got == 0 && len == info.len()).then_some(info)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn session(_leader: i32) -> Vec<Process> {
    Vec::new()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn ignores_hangup(_pid: i32) -> bool {
    false
}
