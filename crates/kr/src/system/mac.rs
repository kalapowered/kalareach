// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What only macOS does.

use std::ffi::{CStr, CString, c_void};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// Every TCP port that is listened on, with its address, and whether one of these processes does it.
pub fn listeners(ours: impl Fn(u32) -> bool) -> Vec<(bool, IpAddr, u16)> {
    let mut lsof = Command::new("/usr/sbin/lsof");
    // It gives up a file system that doesn't answer after two seconds.
    lsof.args(["-nP", "-S", "2", "-a", "-iTCP", "-sTCP:LISTEN", "-Ftn"]);
    let list = lsof.stdin(Stdio::null()).stderr(Stdio::null()).output();
    let list = list.map(|list| list.stdout).unwrap_or_default();
    // One field a line: "p123" for a process, and "tIPv4" and "n127.0.0.1:8765" for what it listens
    // on. "*" stands for every address of that kind.
    let mut all = Vec::new();
    let (mut theirs, mut over_v6) = (false, false);
    for line in String::from_utf8_lossy(&list).lines() {
        let Some((field, value)) = line.split_at_checked(1) else { continue };
        match field {
            "p" => theirs = value.parse().is_ok_and(&ours),
            "t" => over_v6 = value == "IPv6",
            "n" => {
                let Some((address, port)) = value.rsplit_once(':') else { continue };
                let address = match address {
                    "*" if over_v6 => Ok(Ipv6Addr::UNSPECIFIED.into()),
                    "*" => Ok(Ipv4Addr::UNSPECIFIED.into()),
                    address => address.trim_matches(['[', ']']).parse::<IpAddr>(),
                };
                if let (Ok(address), Ok(port)) = (address, port.parse()) {
                    all.push((theirs, address.to_canonical(), port));
                }
            }
            _ => {}
        }
    }
    all
}

/// Every process of a group.
pub fn all(group: u32) -> Vec<u32> {
    members(group)
}

/// It has started no process that still runs.
pub fn childless(pid: u32) -> bool {
    let mut pids = [0i32; 8];
    // SAFETY: the buffer is as long as we say.
    let count = unsafe {
        libc::proc_listchildpids(
            pid as libc::pid_t,
            pids.as_mut_ptr().cast::<c_void>(),
            size_of_val(&pids) as i32,
        )
    };
    count == 0
}

/// A Mac says where the file of every program is, so there is none to go by its name alone.
pub fn called(_pid: u32) -> Option<String> {
    None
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
    let (count, words) = started_with(pid).unwrap_or_default();
    words.into_iter().take(count).collect()
}

/// One variable that a process was started with.
pub fn variable(pid: u32, name: &str) -> Option<String> {
    let (count, words) = started_with(pid)?;
    let value = |word: &String| Some(word.strip_prefix(name)?.strip_prefix('=')?.to_owned());
    words.iter().skip(count).find_map(value)
}

/// How many arguments a process was given, and these with its variables behind them.
fn started_with(pid: u32) -> Option<(usize, Vec<String>)> {
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
    let mut len = 0;
    // SAFETY: a null buffer only asks for the length.
    let asked = unsafe {
        libc::sysctl(name.as_mut_ptr(), 3, std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0)
    };
    if asked != 0 || len < 4 {
        return None;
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
        return None;
    }
    // The number of arguments, the path of the program, some zero bytes, then the arguments.
    let count = i32::from_ne_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]);
    let rest = &buffer[4..len];
    let rest = &rest[rest.iter().position(|byte| *byte == 0)?..];
    let start = rest.iter().position(|byte| *byte != 0).unwrap_or(rest.len());
    let words = rest[start..].split(|byte| *byte == 0);
    let words = words.map(|word| String::from_utf8_lossy(word).into_owned()).collect();
    Some((usize::try_from(count).unwrap_or(0), words))
}

/// The name of the program that is in front in this shell's terminal, or `None` while the shell
/// itself is.
pub fn in_front(shell: u32) -> Option<String> {
    // SAFETY: a zeroed proc_bsdinfo is valid, and proc_pidinfo fills at most its size.
    let info = unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = size_of::<libc::proc_bsdinfo>() as i32;
        let got = libc::proc_pidinfo(
            shell as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast::<c_void>(),
            size,
        );
        (got == size).then_some(info)
    }?;
    if info.e_tpgid == 0 || info.e_tpgid == info.pbi_pgid {
        return None;
    }
    // The group's leader, or whoever is left when that has gone, as in `ls | less`.
    name_of(info.e_tpgid).or_else(|| members(info.e_tpgid).into_iter().find_map(name_of))
}

/// What a terminal calls a process: what it was started as, or else the name of its file, which is
/// all that can be read of another user's, as under `sudo` or `top`.
fn name_of(pid: u32) -> Option<String> {
    let started_as = args(pid).into_iter().next().filter(|arg| !arg.is_empty());
    let started_as = started_as.or_else(|| Some(exe(pid)?.to_string_lossy().into_owned()))?;
    started_as.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_owned)
}

/// What a window of ours was called first: its shell's name.
static WINDOW: OnceLock<String> = OnceLock::new();

/// Calls a window of ours after its shell, as a terminal names one without us. Call it before
/// there is a thread that could read this process's arguments.
pub fn name_window(shell: &Path, login: bool) {
    let Some(name) = shell.file_name() else { return };
    let dash = if login { "-" } else { "" };
    let name = format!("{dash}{}", name.to_string_lossy());
    write_name(&name);
    let _ = WINDOW.set(name);
}

/// The name that [`name_window`] gave, or `None` if this process isn't such a window.
pub fn window_name() -> Option<&'static str> {
    WINDOW.get().map(String::as_str)
}

/// Calls this process by another name, and has the terminal read it.
pub fn rename(name: &str) {
    write_name(name);
    // iTerm2 reads the name again when a process starts or ends under the tab, and the programs
    // in the session don't run under it. So a child that does nothing comes and goes, outside the
    // group in front.
    let _ = Command::new("/usr/bin/true")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Writes over this process's first argument, where a terminal reads the name for its tab. There
/// is room for as much as the process was started with: the lines in a start file leave some.
fn write_name(name: &str) {
    static ROOM: Mutex<Option<usize>> = Mutex::new(None);
    let mut room = ROOM.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // SAFETY: the first argument is this process's own memory, where it was put when the process
    // started. Its first length is kept, nothing is written past it, so it always ends in a zero
    // byte, and the lock keeps a second writer out.
    unsafe {
        let first = **libc::_NSGetArgv();
        let room = *room.get_or_insert_with(|| libc::strlen(first));
        let len = name.floor_char_boundary(room);
        std::ptr::copy_nonoverlapping(name.as_ptr(), first.cast::<u8>(), len);
        std::ptr::write_bytes(first.add(len), 0, room + 1 - len);
    }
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

/// In the first minutes after somebody logs in macOS opens the windows from before again, where
/// "Reopen windows when logging back in" is ticked, as it is unless somebody unticked it.
pub fn windows_coming_back() -> bool {
    if !just_logged_in() {
        return false;
    }
    let said = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "com.apple.loginwindow", "TALLogoutSavesState"])
        .output();
    said.map_or(true, |said| said.stdout.trim_ascii() != b"0")
}

/// Somebody logged in at the screen within the last minutes, so they are likely still there.
pub fn just_logged_in() -> bool {
    // A login that the clock puts in the future counts as one just now.
    logged_in().is_some_and(|at| at.elapsed().map_or(true, |since| since.as_secs() < 180))
}

/// A logout ends the sessions that windows started, and the next login has another time. It is the
/// same one wherever `kr` was started, also over SSH, and nothing while nobody is logged in.
pub fn sign_in() -> String {
    // The logout takes the record away, and a list may be written in that moment.
    static KNOWN: OnceLock<String> = OnceLock::new();
    if let Some(known) = KNOWN.get() {
        return known.clone();
    }
    let since = logged_in().and_then(|at| at.duration_since(UNIX_EPOCH).ok());
    let Some(since) = since else { return String::new() };
    KNOWN.get_or_init(|| since.as_secs().to_string()).clone()
}

/// When this person logged in at the screen: what `who` says for "console". After a restart that
/// can be long after the computer started.
fn logged_in() -> Option<SystemTime> {
    static READING: Mutex<()> = Mutex::new(());
    let _one = READING.lock().unwrap_or_else(PoisonError::into_inner);
    let me = kr_hold::user()?.name;
    let said = |field: &[libc::c_char], is: &[u8]| {
        field.iter().map(|byte| *byte as u8).take_while(|byte| *byte != 0).eq(is.iter().copied())
    };
    let mut at = None;
    // SAFETY: the library gives one record after another, each good until the next is asked for,
    // and only one of us reads them at a time.
    unsafe {
        libc::setutxent();
        while let Some(record) = libc::getutxent().as_ref() {
            let there = said(&record.ut_line, b"console") && said(&record.ut_user, me.as_bytes());
            if record.ut_type == libc::USER_PROCESS && there {
                let since = u64::try_from(record.ut_tv.tv_sec).ok().map(Duration::from_secs);
                at = since.map(|since| UNIX_EPOCH + since);
            }
        }
        libc::endutxent();
    }
    at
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
