// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Opening a terminal window on this computer's screen that shows a session, in the terminal app
//! that the person uses. The window runs `kr`, so what runs in it has the app's environment and
//! permissions.

use super::environment;
use crate::paths;
use anyhow::{Context, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Which terminal app `kr` is running in, kept for the next window that a phone asks for.
pub fn remember_terminal() {
    // Over SSH the terminal is on another computer.
    if std::env::var_os("SSH_CONNECTION").is_some() {
        return;
    }
    let env = |name| std::env::var(name).unwrap_or_default();
    // On a Mac every app says which it is to what it starts, also through tmux.
    let app = match env("__CFBundleIdentifier").as_str() {
        "com.apple.Terminal" => "terminal",
        "com.googlecode.iterm2" => "iterm",
        "com.mitchellh.ghostty" => "ghostty",
        "com.github.wez.wezterm" => "wezterm",
        "org.alacritty" => "alacritty",
        "net.kovidgoyal.kitty" => "kitty",
        "dev.warp.Warp-Stable" => "warp",
        _ if !env("KITTY_PID").is_empty() => "kitty",
        _ if !env("ALACRITTY_WINDOW_ID").is_empty() => "alacritty",
        _ if !env("PTYXIS_VERSION").is_empty() => "ptyxis",
        _ if !env("KONSOLE_VERSION").is_empty() => "konsole",
        _ if !env("GNOME_TERMINAL_SCREEN").is_empty() => "gnome-terminal",
        _ if env("TERM") == "foot" => "foot",
        _ => return,
    };
    if std::fs::read_to_string(paths::terminal()).unwrap_or_default() != app {
        let _ = std::fs::write(paths::terminal(), app);
    }
}

fn remembered() -> String {
    std::fs::read_to_string(paths::terminal()).unwrap_or_default().trim().to_owned()
}

/// Somebody is logged in at a screen, so `open_window` can work.
pub fn can_open_windows() -> bool {
    if cfg!(target_os = "macos") {
        let manager = Command::new("/bin/launchctl").arg("managername").output();
        manager.is_ok_and(|out| out.stdout.starts_with(b"Aqua"))
    } else if cfg!(target_os = "linux") {
        !display().is_empty()
    } else {
        #[cfg(windows)]
        let at_a_screen = in_a_logon_session();
        #[cfg(not(windows))]
        let at_a_screen = false;
        at_a_screen
    }
}

/// A window that runs `kr window <session> --new --folder <folder>`.
pub fn open_window(session: &str, folder: &Path) -> anyhow::Result<()> {
    let kr = paths::this_kr();
    let folder = folder.to_string_lossy();
    let args = ["window", session, "--new", "--folder", &folder];
    if cfg!(target_os = "macos") {
        open_mac(&kr, &args, session)
    } else if cfg!(target_os = "linux") {
        open_linux(&kr, &args)
    } else {
        #[cfg(windows)]
        open_windows(&kr, &args)?;
        Ok(())
    }
}

/// Services and logins over SSH run in session 0, which has no screen.
#[cfg(windows)]
fn in_a_logon_session() -> bool {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut session = 0;
    // SAFETY: a pointer to the number that the call fills in.
    let got = unsafe { ProcessIdToSessionId(std::process::id(), &mut session) };
    got != 0 && session != 0
}

/// A window of Windows Terminal, or else a console window of its own.
#[cfg(windows)]
fn open_windows(kr: &Path, args: &[&str]) -> anyhow::Result<()> {
    if !in_a_logon_session() {
        bail!("nobody is logged in at a screen");
    }
    let env = environment();
    let terminal = std::env::var_os("LOCALAPPDATA")
        .map(|folder| PathBuf::from(folder).join(r"Microsoft\WindowsApps\wt.exe"));
    // The file there is a link of a kind that only starting it follows.
    if let Some(wt) = terminal.filter(|file| file.symlink_metadata().is_ok()) {
        // Windows Terminal reads ";" as the end of one command and the start of another.
        let plain = |word: &str| word.replace(';', "\\;");
        let mut command = Command::new(wt);
        command.args(["-w", "new", "new-tab"]).arg(plain(&kr.to_string_lossy()));
        command.args(args.iter().map(|arg| plain(arg)));
        command.env_clear().envs(env.iter().cloned());
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if command.spawn().is_ok() {
            return Ok(());
        }
    }
    let args: Vec<&std::ffi::OsStr> = args.iter().map(std::ffi::OsStr::new).collect();
    kr_hold::windows::spawn::new_window(kr, &args, &env, &paths::home())?;
    Ok(())
}

fn open_mac(kr: &Path, args: &[&str], session: &str) -> anyhow::Result<()> {
    let app = remembered();
    // These run a program in a new window themselves, and close it when the program ends.
    let direct: Option<(&str, &[&str])> = match app.as_str() {
        "ghostty" => Some(("Ghostty", &["--quit-after-last-window-closed=true", "-e"])),
        "kitty" => Some(("kitty", &[])),
        "wezterm" => Some(("WezTerm", &["start", "--always-new-process", "--"])),
        "alacritty" => Some(("Alacritty", &["-e"])),
        _ => None,
    };
    if let Some((name, before)) = direct {
        let mut open = open();
        open.args(["-na", name, "--args"]).args(before).arg(kr).args(args);
        if run(&mut open) {
            return Ok(());
        }
    }
    // Terminal, iTerm2 and Warp open a file that can be run, without asking for permission.
    let name = match app.as_str() {
        "iterm" => "iTerm",
        "warp" => "Warp",
        _ => "Terminal",
    };
    let file = command_file(session);
    std::fs::create_dir_all(paths::run().join("open"))?;
    let line: Vec<String> = std::iter::once(kr.to_string_lossy().as_ref())
        .chain(args.iter().copied())
        .map(quoted)
        .collect();
    // A home of its own is only for tests and development, but the window has to know it.
    let home = std::env::var("KR_HOME")
        .map(|home| format!("export KR_HOME={}\n", quoted(&home)))
        .unwrap_or_default();
    std::fs::write(&file, format!("#!/bin/sh\n{home}exec {}\n", line.join(" ")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700))?;
    }
    if !run(open().args(["-a", name]).arg(&file)) {
        forget_window(session);
        bail!("couldn't open a {name} window");
    }
    Ok(())
}

/// `open` hands its environment to an app that it starts, so it gets a clean one.
fn open() -> Command {
    let mut open = Command::new("/usr/bin/open");
    open.env_clear().envs(environment());
    open
}

/// While this file is there, `kr` knows that a new shell belongs to a window that it opened.
fn command_file(session: &str) -> PathBuf {
    paths::run().join("open").join(format!("{session}.command"))
}

/// The window didn't come.
pub fn forget_window(session: &str) {
    let _ = std::fs::remove_file(command_file(session));
}

fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The variables that a program needs to show a window. The main process may have been started
/// before the desktop, so ask the user's systemd too.
fn display() -> Vec<(String, String)> {
    const NAMES: [&str; 3] = ["WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY"];
    let mut found: Vec<(String, String)> = NAMES
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), std::env::var(name).ok()?)))
        .collect();
    if !found.iter().any(|(name, _)| name != "XAUTHORITY") {
        let shown = Command::new("systemctl").args(["--user", "show-environment"]).output();
        let shown = shown.map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
        found = shown
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(name, _)| NAMES.contains(name))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
    }
    if found.iter().any(|(name, _)| name != "XAUTHORITY") { found } else { Vec::new() }
}

fn open_linux(kr: &Path, args: &[&str]) -> anyhow::Result<()> {
    // Each with what goes between its name and the program to run.
    const APPS: [(&str, &[&str]); 8] = [
        ("ptyxis", &["--new-window", "--"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("kitty", &[]),
        ("ghostty", &["-e"]),
        ("alacritty", &["-e"]),
        ("foot", &[]),
        ("xterm", &["-e"]),
    ];
    let screen = display();
    if screen.is_empty() {
        bail!("nobody is logged in at a screen");
    }
    let mine = remembered();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let (app, before) = APPS
        .iter()
        .filter(|(app, _)| std::env::split_paths(&path).any(|dir| dir.join(app).is_file()))
        .min_by_key(|(app, _)| *app != mine)
        .context("no terminal app was found")?;
    let mut command = Command::new(app);
    command.args(*before).arg(kr).args(args).env_clear().envs(environment());
    command.envs(screen.iter().cloned());
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn()?;
    // Some stay as long as their window does.
    std::thread::spawn(move || child.wait());
    Ok(())
}

fn run(command: &mut Command) -> bool {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command.status().is_ok_and(|status| status.success())
}
