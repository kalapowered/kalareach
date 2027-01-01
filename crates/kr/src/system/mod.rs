// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What differs between macOS, Linux and Windows.

#[cfg_attr(windows, path = "awake_windows.rs")]
mod awake;
#[cfg(unix)]
mod env;
mod folders;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
mod names;
mod ports;
mod service;
#[cfg(windows)]
mod task;
mod terminal;
pub mod tools;
#[cfg(unix)]
mod unix;
mod whole;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
mod wsl;
#[cfg(windows)]
use windows::owned;

#[cfg(unix)]
pub use awake::let_sleep;
#[cfg(target_os = "linux")]
pub use awake::login_screen_sleeps;
pub use awake::{Awake, keep_awake, on_battery_now};
#[cfg(unix)]
pub use env::environment;
pub use folders::{aside, ask_for_folders, why_no_folder};
#[cfg(target_os = "linux")]
pub use linux::{exe, front_rests, listeners, name_process, new_groups, parents, variable};
#[cfg(target_os = "macos")]
pub use mac::{
    exe, in_front, just_logged_in, listeners, name_window, rename, variable, window_name,
};
pub use names::{
    meant as program_meant, name as program_name, own_args, plain as plain_name, shows_another,
};
pub use ports::{answers_at, below, local as local_ports, of_all as ports_of_all};
#[cfg(target_os = "macos")]
pub use service::refresh_service;
#[cfg(windows)]
pub use service::replace_main;
#[cfg(target_os = "linux")]
pub use service::starts_at_login;
pub use service::{
    OFF, answers, ensure_main, install_service, remove_service, switch, switched_off,
};
#[cfg(windows)]
pub use task::refresh as refresh_task;
pub use terminal::{
    can_open_windows, claim_window, expects_screen, forget_window, in_a_panel, open_window,
    open_window_file, opening_a_window, remember_terminal,
};
#[cfg(unix)]
pub use unix::{
    Unshown, alive, append_private, copies, edits, end, end_shell, folder_of, forget_typed, group,
    has_panes, is_main, is_on_its_own, line_mode, login_shell, make_private, member, modes,
    on_its_own, only_copies, password_asked, picking, private_folder, process, program, random,
    replace, room_for_files, same_terminal, unshown,
};
pub use whole::write_whole;
#[cfg(windows)]
pub use windows::{
    alive, append_private, ask, asked, end, end_with_us, environment, exe, folder_of, forget_typed,
    has_started, kill, let_go, listeners, login_shell, make_private, parent_shell, private_folder,
    process, program, random, read_codes, replace, same_file, same_terminal,
};
#[cfg(target_os = "linux")]
pub use wsl::{
    distro as wsl_distro, starts_at_sign_in as wsl_starts_at_sign_in,
    windows_programs as wsl_windows_programs,
};

use kr_wire::Os;
use std::path::{Path, PathBuf};

/// How the terminal reads now, in the words of its holder. None where nobody can say.
pub fn reads(tty: &str) -> Option<kr_hold::Reads> {
    modes(tty).map(|now| match now {
        Modes { lines: false, .. } => kr_hold::Reads::Keys,
        Modes { echo: true, .. } => kr_hold::Reads::Lines,
        Modes { echo: false, .. } => kr_hold::Reads::Unshown,
    })
}

/// How a terminal takes what is typed into it: a whole line at a time or key by key, and whether
/// it shows it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Modes {
    pub lines: bool,
    pub echo: bool,
}

#[cfg(windows)]
pub fn modes(_tty: &str) -> Option<Modes> {
    None
}

/// Windows doesn't say whether what is typed shows.
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Unshown {
    Lines,
}

#[cfg(windows)]
pub fn unshown(_tty: &str) -> Option<Unshown> {
    None
}

/// Nor who has it.
#[cfg(windows)]
pub fn edits(_tty: &str) -> Option<bool> {
    None
}

#[cfg(windows)]
pub fn has_panes(_group: u32) -> bool {
    false
}

/// No program here can make a copy of itself.
#[cfg(windows)]
pub fn copies(_shell: u32) -> Vec<kr_hold::Program> {
    Vec::new()
}

#[cfg(windows)]
pub fn only_copies(_shell: u32, _copies: &[kr_hold::Program]) -> bool {
    false
}

#[cfg(windows)]
pub fn end_shell(_shell: &Program) {}

/// Nothing here has groups of processes.
#[cfg(windows)]
pub fn group(pid: u32) -> Option<u32> {
    Some(pid)
}

/// What a process has in its environment is not for others to read here.
#[cfg(windows)]
pub fn variable(_pid: u32, _name: &str) -> Option<String> {
    None
}

/// Nor whether it keeps typing until a line ends.
#[cfg(windows)]
pub fn line_mode(_tty: &str) -> bool {
    true
}

#[cfg(windows)]
pub fn password_asked(_front: u32) -> bool {
    false
}

#[cfg(windows)]
pub fn member(_front: u32) -> Option<u32> {
    None
}

#[cfg(windows)]
pub fn picking(_shell: u32) -> Option<Program> {
    None
}

/// Only scripts on Windows need it.
#[cfg(unix)]
pub fn has_started(_pid: u32) -> bool {
    false
}

/// Nothing in front of this program's terminal can be reading it now. Only Linux tells.
#[cfg(not(target_os = "linux"))]
pub fn front_rests(_program: u32) -> bool {
    false
}

/// A program that runs in front of a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub pid: u32,
    /// Tells it from a later one with its number, see [`kr_hold::Program`].
    pub started: u64,
    /// Its command without the folder: "claude", also when node runs it.
    pub name: String,
    pub path: PathBuf,
    pub args: Vec<String>,
}

impl Program {
    /// macOS keeps the arguments of another person's program, such as `sudo`, to itself. Then the line
    /// that started it says them.
    pub fn started_by(mut self, line: &str) -> Program {
        let mut words = line.split_whitespace();
        if self.args.is_empty() && words.next() == Some(self.name.as_str()) {
            self.args = line.split_whitespace().map(str::to_owned).collect();
        }
        self
    }

    pub fn id(&self) -> kr_hold::Program {
        kr_hold::Program { pid: self.pid, started: self.started }
    }
}

/// A path on another computer, or what only looks like a path. Windows logs the person in at a
/// server just to look at a file there, which hands it something to break the password with.
pub fn elsewhere(path: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        match path.components().next() {
            Some(Component::Prefix(start)) => {
                !matches!(start.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            // Windows takes `\\server\\share` for the same as `\\server\share`, Rust for no share.
            _ => {
                let name = path.as_os_str().to_string_lossy().replace('/', r"\");
                name.starts_with(r"\\") || name.starts_with(r"\??\")
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

pub fn os() -> Os {
    if cfg!(target_os = "macos") {
        Os::Mac
    } else if cfg!(windows) {
        Os::Windows
    } else {
        Os::Linux
    }
}

/// "Riley's Mac mini", or the host name.
pub fn machine_name() -> String {
    #[cfg(target_os = "macos")]
    let name = mac::machine_name();
    #[cfg(target_os = "linux")]
    let name = linux::machine_name();
    #[cfg(windows)]
    let name = windows::machine_name();
    if name.is_empty() { "This computer".to_owned() } else { name }
}

/// "macOS 27.2.1".
pub fn system_version() -> String {
    #[cfg(target_os = "macos")]
    return mac::system_version();
    #[cfg(target_os = "linux")]
    return linux::system_version();
    #[cfg(windows)]
    return windows::system_version();
}

/// Whether terminal windows from before a restart are on their way back by themselves.
pub fn windows_coming_back() -> bool {
    #[cfg(target_os = "macos")]
    return mac::windows_coming_back();
    #[cfg(not(target_os = "macos"))]
    false
}

/// Opens a file to lock it, for reading and writing: NFSv4 gives an exclusive lock only on what was
/// opened for writing, and a shared one only on what was opened for reading.
pub fn lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::options().create(true).truncate(false).read(true).write(true).open(path)
}

/// Changes with every start of the computer.
pub fn boot_id() -> String {
    #[cfg(target_os = "macos")]
    return mac::boot_id();
    #[cfg(target_os = "linux")]
    return linux::boot_id();
    #[cfg(windows)]
    return windows::boot_id();
}

/// Which sign-in of the person this process belongs to, where their programs end with it. Empty
/// where they don't, and where that isn't known. A test names those that last, its own first.
pub fn sign_in() -> String {
    #[cfg(windows)]
    return windows::sign_in();
    #[cfg(not(windows))]
    if let Ok(named) = std::env::var("KR_TEST_SIGN_INS") {
        return named.split(' ').next().unwrap_or_default().to_owned();
    }
    #[cfg(target_os = "linux")]
    return linux::sign_in();
    #[cfg(target_os = "macos")]
    return mac::sign_in();
}

/// Whether an earlier one than ours lasts beside it, which only Windows has.
pub fn signed_in(sign_in: &str) -> bool {
    #[cfg(windows)]
    return windows::signed_in(sign_in);
    #[cfg(not(windows))]
    std::env::var("KR_TEST_SIGN_INS").is_ok_and(|named| named.split(' ').any(|one| one == sign_in))
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::time::Duration;

    #[test]
    fn sees_who_listens_without_a_connection() {
        for address in ["127.0.0.1", "0.0.0.0", "::1", "::"] {
            // A machine may have no IPv6.
            let socket = match TcpListener::bind((address, 0)) {
                Err(_) if address.contains(':') => continue,
                socket => socket.expect("a port"),
            };
            let port = socket.local_addr().expect("an address").port();
            assert!(super::local_ports().contains(&port), "{address}");
            drop(socket);
            // A program that another test starts just then has it too, until it runs.
            let closed = (0..100).any(|_| {
                std::thread::sleep(Duration::from_millis(20));
                !super::local_ports().contains(&port)
            });
            assert!(closed, "{address} is closed");
        }
    }
}
