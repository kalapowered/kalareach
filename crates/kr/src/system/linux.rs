// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What only Linux does.

use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The processes of a process group.
pub fn members(group: u32) -> Vec<u32> {
    // The leader and what it started. Looking at every process on a big machine costs too much to
    // do it each time, so that is only for a group whose leader has gone.
    if group_of(group) == Some(group) { started_by(group, group) } else { all(group) }
}

/// This process and what it has started in the group.
fn started_by(pid: u32, group: u32) -> Vec<u32> {
    let mut found = vec![pid];
    let mut next = 0;
    while next < found.len() && found.len() < 256 {
        let pid = found[next];
        next += 1;
        let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"));
        for child in children.unwrap_or_default().split_ascii_whitespace() {
            if let Ok(child) = child.parse()
                && group_of(child) == Some(group)
            {
                found.push(child);
            }
        }
    }
    found
}

/// Every process of a group, also one that its leader did not start: a pipeline's are the shell's.
pub fn all(group: u32) -> Vec<u32> {
    processes().filter(|pid| group_of(*pid) == Some(group)).collect()
}

fn processes() -> impl Iterator<Item = u32> {
    let all = fs::read_dir("/proc").into_iter().flatten();
    all.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
}

/// One variable that a process was started with.
pub fn variable(pid: u32, name: &str) -> Option<String> {
    let all = fs::read(format!("/proc/{pid}/environ")).ok()?;
    let mut all = all.split(|byte| *byte == 0);
    let value = all.find_map(|one| one.strip_prefix(name.as_bytes())?.strip_prefix(b"="))?;
    String::from_utf8(value.to_vec()).ok()
}

/// Every process with the one that started it. A small container has no `ps` to ask.
pub fn parents() -> Vec<(u32, u32)> {
    processes().filter_map(|pid| Some((pid, kr_hold::parent(pid)?))).collect()
}

fn tcp_tables() -> [String; 2] {
    // Without IPv6 the second one doesn't exist.
    ["/proc/net/tcp", "/proc/net/tcp6"].map(|table| fs::read_to_string(table).unwrap_or_default())
}

/// Every TCP port that is listened on, with its address, and whether one of these processes does it.
/// Many containers have no `ss` to ask. What another person's process has open can't be read, so that
/// is never one of these.
pub fn listeners(ours: impl Fn(u32) -> bool) -> Vec<(bool, IpAddr, u16)> {
    let tables = tcp_tables();
    let all: Vec<_> = tables.iter().flat_map(|table| table.lines()).filter_map(listens).collect();
    if all.is_empty() {
        return Vec::new();
    }
    let files = |pid| fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten();
    let socket = |file: fs::DirEntry| {
        let file = fs::read_link(file.path()).ok()?;
        Some(file.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.to_owned())
    };
    let theirs: HashSet<String> =
        processes().filter(|pid| ours(*pid)).flat_map(files).filter_map(socket).collect();
    all.into_iter().map(|(socket, at, port)| (theirs.contains(socket), at, port)).collect()
}

/// The socket, the address and the port in a line of the kernel's table, if something listens there:
/// "0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000 1000 0 48213 1 …"
fn listens(line: &str) -> Option<(&str, IpAddr, u16)> {
    let fields: Vec<&str> = line.split_ascii_whitespace().collect();
    let (address, port) = fields.get(1)?.split_once(':')?;
    let listens = *fields.get(3)? == "0A";
    let port = u16::from_str_radix(port, 16).ok()?;
    listens.then_some((*fields.get(9)?, address_of(address)?, port))
}

/// The table has an address as words of 32 bits, each in the order of the processor.
fn address_of(words: &str) -> Option<IpAddr> {
    let word = |at: usize| {
        u32::from_str_radix(words.get(at * 8..at * 8 + 8)?, 16).ok().map(u32::to_ne_bytes)
    };
    if words.len() == 8 {
        return Some(Ipv4Addr::from(word(0)?).into());
    }
    let mut all = [0; 16];
    for (at, part) in all.chunks_mut(4).enumerate() {
        part.copy_from_slice(&word(at)?);
    }
    // One over IPv4 can stand there as "::ffff:127.0.0.1".
    Some(IpAddr::from(all).to_canonical())
}

/// It has started no process that still runs. Anybody may look, also at another person's.
pub fn childless(pid: u32) -> bool {
    let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"));
    children.is_ok_and(|children| children.trim().is_empty())
}

/// Nothing in front of this program's terminal can be reading it now: all of that sleeps, or waits
/// for a child or a lock. False where the system doesn't say, as for another person's.
pub fn front_rests(program: u32) -> bool {
    let rests = |thread: fs::DirEntry| {
        let waits_in = fs::read_to_string(thread.path().join("wchan")).unwrap_or_default();
        waits_in == "do_wait" || ["nanosleep", "futex"].iter().any(|rest| waits_in.contains(rest))
    };
    let threads = |pid| fs::read_dir(format!("/proc/{pid}/task"));
    // From the shell on, because all that is in a pipeline is the shell's.
    let Some(group) = stat(program, 5) else { return false };
    let Some(shell) = kr_hold::parent(group) else { return false };
    // The shell itself comes first and isn't in front.
    let front = started_by(shell, group);
    front.len() > 1
        && front[1..].iter().all(|pid| threads(*pid).is_ok_and(|all| all.flatten().all(rests)))
}

fn group_of(pid: u32) -> Option<u32> {
    stat(pid, 2)
}

/// A field of `/proc/<pid>/stat`, counted from the one behind the name.
fn stat(pid: u32, field: usize) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The second field is the name in brackets and may hold spaces.
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_ascii_whitespace().nth(field)?.parse().ok()
}

/// The file names of the programs that started this process, the nearest first.
pub fn above() -> impl Iterator<Item = String> {
    let parent = |pid: u32| -> Option<u32> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after = &stat[stat.rfind(')')? + 1..];
        after.split_ascii_whitespace().nth(1)?.parse().ok().filter(|pid| *pid > 1)
    };
    let ancestors = std::iter::successors(parent(std::process::id()), move |pid| parent(*pid));
    // The command line, not the file: another person's program, such as a server, hides its file.
    ancestors.take(16).filter_map(|pid| {
        let first = args(pid).into_iter().next()?;
        let name = Path::new(&first).file_name()?.to_string_lossy().into_owned();
        Some(name)
    })
}

/// The groups that the person was added to since the main process started. With lingering the
/// person's systemd stays when they log out, so what it starts gets them after a restart only.
/// Without it nobody is told: a container that was started for a user by number has none of the
/// groups that its image names for that user, and a restart changes nothing of that.
pub fn new_groups() -> Vec<String> {
    let Some(user) = kr_hold::user() else { return Vec::new() };
    let has = crate::update::main_process()
        .and_then(|pid| fs::read_to_string(format!("/proc/{pid}/status")).ok());
    match (has, fs::read_to_string("/etc/group")) {
        (Some(has), Ok(all)) if crate::setup::lingers() => {
            missing(&user.name.to_string_lossy(), &has, &all)
        }
        _ => Vec::new(),
    }
}

/// The groups of `/etc/group` that name this person and that the process of this status lacks.
fn missing(user: &str, status: &str, groups: &str) -> Vec<String> {
    let Some(has) = status.lines().find_map(|line| line.strip_prefix("Groups:")) else {
        return Vec::new();
    };
    let has: Vec<&str> = has.split_ascii_whitespace().collect();
    let entry = |line: &str| {
        let mut parts = line.split(':');
        let (name, id, members) = (parts.next()?, parts.nth(1)?, parts.next()?);
        (members.split(',').any(|member| member == user) && !has.contains(&id))
            .then(|| name.to_owned())
    };
    groups.lines().filter_map(entry).collect()
}

/// The name of a process that runs, also of one whose file it doesn't let anybody ask for.
pub fn called(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name is in brackets and may hold anything. What has ended has one too.
    let (before, after) = stat.rsplit_once(')')?;
    if after.trim_start().starts_with(['Z', 'X']) {
        return None;
    }
    Some(before.split_once('(')?.1.to_owned())
}

pub fn exe(pid: u32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/exe")).ok()
}

pub fn args(pid: u32) -> Vec<String> {
    let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    // Nothing for a process that is gone, or that has ended and is not yet taken away: not one
    // empty word, which would count as running.
    if line.is_empty() {
        return Vec::new();
    }
    let line = line.strip_suffix(&[0]).unwrap_or(&line);
    line.split(|byte| *byte == 0).map(|arg| String::from_utf8_lossy(arg).into_owned()).collect()
}

/// Gives this process the name of `program` where the kernel's name for it is shown, as in a tab
/// of Konsole. The name is otherwise that of the program's file, however it was started.
pub fn name_process(program: &Path) {
    let name = program.file_name().and_then(|name| CString::new(name.as_bytes()).ok());
    if let Some(name) = name {
        // SAFETY: the name ends in a zero byte, and the kernel copies at most 16 bytes of it.
        unsafe { libc::prctl(libc::PR_SET_NAME, name.as_ptr()) };
    }
}

pub fn cwd(pid: u32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// The kernel's id for this start of the computer, and when the first process started. A container
/// that starts again keeps the kernel, so only the second tells that its sessions are gone.
pub fn boot_id() -> String {
    let kernel = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    // Unreadable where processes of others are hidden. A container doesn't do that.
    let first = fs::read_to_string("/proc/1/stat").unwrap_or_default();
    // The 22nd field, and the name before it may hold anything.
    let started = first.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(19));
    format!("{} {}", kernel.trim(), started.unwrap_or_default())
}

/// Where the person's programs don't linger, they end soon after the last log-out, with the person's
/// own systemd. The next login starts another one, whose control group has another number.
pub fn sign_in() -> String {
    // SAFETY: getuid has no conditions.
    let me = unsafe { libc::getuid() };
    let theirs = format!("/sys/fs/cgroup/user.slice/user-{me}.slice/user@{me}.service");
    fs::metadata(theirs).map(|group| group.ino().to_string()).unwrap_or_default()
}

pub fn system_version() -> String {
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let field = |key: &str| {
        release
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .map(|value| value.trim_matches('"').to_owned())
    };
    match (field("NAME"), field("VERSION_ID")) {
        (Some(name), Some(version)) => {
            format!("{} {version}", name.trim_end_matches(" GNU/Linux"))
        }
        _ => field("PRETTY_NAME").unwrap_or_else(|| "Linux".to_owned()),
    }
}

pub fn machine_name() -> String {
    let name = host_name();
    // Windows may run KalaReach itself under the same name, and others inside it.
    match super::wsl::distro() {
        Some(distro) if !name.is_empty() => format!("{name} ({distro})"),
        _ => name,
    }
}

fn host_name() -> String {
    let pretty = fs::read_to_string("/etc/machine-info").unwrap_or_default();
    let pretty = pretty.lines().find_map(|line| line.strip_prefix("PRETTY_HOSTNAME="));
    match pretty {
        Some(name) if !name.trim_matches('"').is_empty() => name.trim_matches('"').to_owned(),
        _ => fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default().trim().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{listeners, listens, missing, parents};
    use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};

    #[test]
    fn finds_what_listens_and_who_started_it() {
        let us = std::process::id();
        assert!(parents().contains(&(us, std::os::unix::process::parent_id())));
        let of = |ours: &dyn Fn(u32) -> bool| -> Vec<u16> {
            let all = listeners(ours).into_iter();
            all.filter(|(theirs, ..)| *theirs).map(|(.., port)| port).collect()
        };
        let ours = || of(&|pid| pid == us);
        // A program that another test starts has a copy of the socket until it runs.
        let soon = |so: &dyn Fn() -> bool| {
            (0..100).any(|_| {
                so() || {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    false
                }
            })
        };
        for address in ["127.0.0.1", "0.0.0.0", "::1", "::", "::ffff:127.0.0.1"] {
            // A machine may have no IPv6.
            let socket = match TcpListener::bind((address, 0)) {
                Err(_) if address.contains(':') => continue,
                socket => socket.expect("a port"),
            };
            let port = socket.local_addr().expect("an address").port();
            assert!(ours().contains(&port), "{address}");
            let theirs = || of(&|pid| pid != us);
            assert!(soon(&|| !theirs().contains(&port)), "{address} is not theirs");
            drop(socket);
            assert!(!ours().contains(&port), "{address} is closed");
        }
        // What only connects listens to nobody.
        let socket = TcpListener::bind("127.0.0.1:0").expect("a port");
        let open = TcpStream::connect(socket.local_addr().expect("an address")).expect("connects");
        assert!(!ours().contains(&open.local_addr().expect("an address").port()));
    }

    #[test]
    fn reads_the_kernels_table() {
        let head = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   \
                    uid  timeout inode";
        assert_eq!(listens(head), None);
        let rest =
            "00000000:00000000 00:00000000 00000000  1000        0 48213 1 0000 100 0 0 10 0";
        let mapped = "0000000000000000FFFF00000100007F:1F90 00000000000000000000000000000000:0000";
        let own = "00000000000000000000000001000000:1F90 00000000000000000000000000000000:0000";
        for (addresses, address) in [
            ("0100007F:1F90 00000000:0000", IpAddr::from(Ipv4Addr::LOCALHOST)),
            ("00000000:1F90 00000000:0000", Ipv4Addr::UNSPECIFIED.into()),
            ("0501A8C0:1F90 00000000:0000", Ipv4Addr::new(192, 168, 1, 5).into()),
            (mapped, Ipv4Addr::LOCALHOST.into()),
            (own, std::net::Ipv6Addr::LOCALHOST.into()),
        ] {
            let line = |state: &str| format!("   0: {addresses} {state} {rest}");
            assert_eq!(listens(&line("0A")), Some(("48213", address, 8080)));
            assert_eq!(listens(&line("01")), None);
        }
    }

    #[test]
    fn a_group_that_the_main_process_lacks_is_named() {
        let status = "Name:\tkr\nGid:\t1000\t1000\nGroups:\t27 1000 \nVmPeak:\t9 kB\n";
        let groups = "root:x:0:\nsudo:x:27:riley\ndocker:x:990:sam,riley\nriley:x:1000:\n\
                      riley2:x:1001:riley2\n";
        assert_eq!(missing("riley", status, groups), ["docker"]);
        assert!(missing("riley", "Name:\tkr\n", groups).is_empty());
    }
}
