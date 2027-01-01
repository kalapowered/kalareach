// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Opening a terminal window on this computer's screen that shows a session, in the terminal app
//! that the person uses. The window runs `kr`, which has the main process start the session, so
//! what runs in it has the app's environment and `kr`'s permissions.

use super::environment;
use crate::paths;
use crate::plugins::apps;
#[cfg(windows)]
use crate::shells::Shell;
use anyhow::bail;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The terminal apps that a window can be opened in on Linux, each with what goes between its name
/// and the program to run. Where the person's own isn't known, the first that is there is taken.
const APPS: [(&str, &[&str]); 16] = [
    ("ptyxis", &["--new-window", "--"]),
    ("gnome-terminal", &["--"]),
    ("konsole", &["-e"]),
    ("kgx", &["--"]),
    ("xfce4-terminal", &["-x"]),
    ("mate-terminal", &["-x"]),
    ("lxterminal", &["-e"]),
    ("qterminal", &["-e"]),
    ("cosmic-term", &["-e"]),
    ("tilix", &["-e"]),
    ("kitty", &[]),
    ("ghostty", &["-e"]),
    ("alacritty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("foot", &[]),
    ("xterm", &["-e"]),
];

/// How long a window that `kr` is opening may take to start.
const OPENING: Duration = Duration::from_secs(15);

/// A window for a phone is on its way, so the lines in the start files must leave another window
/// alone: it would get a session that nobody asked for. A terminal app that opens a file runs those
/// files first and only then types the file's name. One that opens a folder may have left it again
/// by the time the lines run, and then nothing tells its window apart.
pub fn opening_a_window() -> bool {
    let mut entries = std::fs::read_dir(paths::run().join("open")).into_iter().flatten().flatten();
    entries.any(|entry| {
        let made = entry.metadata().and_then(|entry| entry.modified());
        made.is_ok_and(|at| at.elapsed().is_ok_and(|age| age < OPENING))
    })
}

/// Which terminal app `kr` is running in, kept for the next window that a phone asks for.
pub fn remember_terminal() {
    // Over SSH the terminal is on another computer. A window that is opened with a file may be in
    // another app than the person's.
    if std::env::var_os("SSH_CONNECTION").is_some() || opening_a_window() {
        return;
    }
    let env = |name: &str| std::env::var(name).unwrap_or_default();
    let Some(app) = started_by().or_else(|| told_by(env)) else { return };
    if std::fs::read_to_string(paths::terminal()).unwrap_or_default() != app {
        let _ = std::fs::write(paths::terminal(), app);
    }
}

/// Most terminals on Linux say nothing about themselves, and one that was started from another
/// carries the other's variables. What started this process is the surer sign.
fn started_by() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    return super::linux::above()
        .find_map(|program| APPS.iter().find(|(app, _)| program.starts_with(app)))
        .map(|(app, _)| *app);
    #[cfg(not(target_os = "linux"))]
    None
}

/// A terminal inside another program that says so in no variable, such as a file manager.
pub fn in_a_panel() -> bool {
    #[cfg(target_os = "linux")]
    return super::linux::above()
        .find(|program| !crate::plugins::is_shell(program.trim_start_matches('-')))
        .is_some_and(|program| crate::plugins::is_parent(&program));
    #[cfg(not(target_os = "linux"))]
    false
}

/// What the terminal put in the environment. Warp isn't named: the lines in the start files leave its
/// windows alone, so none that is opened for a phone could show its session there.
fn told_by(env: impl Fn(&str) -> String) -> Option<&'static str> {
    // On a Mac every app says which it is to what it starts, also through tmux.
    Some(match env("__CFBundleIdentifier").as_str() {
        "com.apple.Terminal" => "terminal",
        "com.googlecode.iterm2" => "iterm",
        "com.mitchellh.ghostty" => "ghostty",
        "com.github.wez.wezterm" => "wezterm",
        "org.alacritty" => "alacritty",
        "net.kovidgoyal.kitty" => "kitty",
        _ if !env("KITTY_PID").is_empty() => "kitty",
        _ if !env("ALACRITTY_WINDOW_ID").is_empty() => "alacritty",
        _ if !env("PTYXIS_VERSION").is_empty() => "ptyxis",
        _ if !env("KONSOLE_VERSION").is_empty() => "konsole",
        _ if !env("GNOME_TERMINAL_SCREEN").is_empty() => "gnome-terminal",
        _ if env("TERM_PROGRAM") == "ghostty" => "ghostty",
        _ if env("TERM_PROGRAM") == "WezTerm" => "wezterm",
        _ if env("TERM") == "foot" => "foot",
        _ => return None,
    })
}

/// There is a screen that a window can open on.
fn has_screen(environment: &[(std::ffi::OsString, std::ffi::OsString)]) -> bool {
    environment.iter().any(|(name, _)| name == "WAYLAND_DISPLAY" || name == "DISPLAY")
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
        has_screen(&environment())
    } else {
        #[cfg(windows)]
        let at_a_screen = in_a_logon_session();
        #[cfg(not(windows))]
        let at_a_screen = false;
        at_a_screen
    }
}

/// Somebody will log in at a screen: this computer has a login screen.
pub fn expects_screen() -> bool {
    // Most systems link the one in use in /etc; openSUSE ships a unit of that name itself.
    cfg!(target_os = "linux")
        && ["/etc", "/usr/lib"]
            .iter()
            .any(|at| Path::new(at).join("systemd/system/display-manager.service").exists())
}

/// A window that runs `kr window <session>`, or that the lines in the shells' start files make run
/// it. False if no terminal app was found.
pub fn open_window(session: &str) -> anyhow::Result<bool> {
    let kr = paths::this_kr();
    let args = ["window", session];
    if cfg!(target_os = "linux") {
        return open_linux(&kr, &args);
    }
    if cfg!(target_os = "macos") {
        open_mac(&kr, &args, session)?;
    } else {
        #[cfg(windows)]
        open_windows(&kr, &args)?;
    }
    Ok(true)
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
        // Without a title of its own the tab is called by the path of kr.
        command.args(["-w", "new", "new-tab", "--title", Shell::login().name()]);
        command.arg(plain(&kr.to_string_lossy()));
        command.args(args.iter().map(|arg| plain(arg)));
        command.env_clear().envs(env.iter().cloned());
        // Windows Terminal stays in the folder that it starts in, and ours couldn't be removed
        // for as long as it runs.
        command.current_dir(paths::home());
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
        // Named after its shell, as a login window is.
        open.args(["-na", name, "--args"]).args(before).arg(kr).args(args).arg("--login");
        if run(&mut open) {
            return Ok(());
        }
    }
    // Terminal and iTerm2 open a folder with the person's own shell in it and ask nothing, where
    // iTerm2 asks at the screen before it runs a file. The lines in the shell's start file see which
    // folder they are in and show that session.
    let name = opens_a_folder(&app);
    let folder = window_folder(session);
    std::fs::create_dir_all(&folder)?;
    if !run(open().args(["-a", name]).arg(&folder)) {
        forget_window(session);
        bail!("couldn't open a {name} window");
    }
    Ok(())
}

/// The app that gets a session's folder. An older version may have noted one that isn't here.
fn opens_a_folder(noted: &str) -> &'static str {
    if noted == "iterm" { "iTerm" } else { "Terminal" }
}

/// A file that runs `kr window <session>`, opened in Terminal, which runs it without asking. It is
/// for a window that didn't come from its folder: a terminal app with a command of its own instead
/// of the shell, or start files without `kr`'s lines. False if it couldn't be opened.
pub fn open_window_file(session: &str) -> bool {
    // The folder goes first, so that a window that still comes from it takes nothing: the window
    // of the file has the session alone.
    cfg!(target_os = "macos")
        && std::fs::remove_dir(window_folder(session)).is_ok()
        && write_window_file(&paths::this_kr(), session).is_ok()
}

fn write_window_file(kr: &Path, session: &str) -> anyhow::Result<()> {
    let file = command_file(session);
    std::fs::create_dir_all(paths::run().join("open"))?;
    // A home of its own is only for tests and development, but the window has to know it.
    let home = std::env::var("KR_HOME")
        .map(|home| format!("export KR_HOME={}\n", quoted(&home)))
        .unwrap_or_default();
    // A terminal names a window after its program and the program's arguments, so `kr` gets the
    // shell's name and none, as from the lines in a start file, and the spaces make room for the
    // names of programs.
    let shell = super::login_shell();
    let shell =
        shell.file_name().map_or("shell".into(), |name| name.to_string_lossy().into_owned());
    let line = format!(
        "KR_WINDOW={} KR_LOGIN=1 exec -a {} {}",
        quoted(session),
        quoted(&format!("-{shell}{:48}", "")),
        quoted(&kr.to_string_lossy()),
    );
    std::fs::write(&file, format!("#!{}\n{home}{line}\n", super::tools::TERMINAL_FILES))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700))?;
    }
    if !run(open().args(["-a", "Terminal"]).arg(&file)) {
        bail!("couldn't open a Terminal window");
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

/// The folder that a terminal app on a Mac opens for a session, until its window has come.
fn window_folder(session: &str) -> PathBuf {
    paths::run().join("open").join(session)
}

/// How long after it was made a session's folder still stands for its window.
const FRESH: Duration = Duration::from_secs(60);

/// The session whose window this terminal is: a terminal app opened the session's folder for it a
/// moment ago. Taking it removes the folder, so that one terminal gets it and no other. A folder
/// that was left behind is a folder like any other.
pub fn claim_window() -> Option<String> {
    // All as the system names them, without the links on the way.
    let open = paths::run().join("open").canonicalize().ok()?;
    // A start file may go somewhere before our lines run. The shell then says where it was.
    let before = std::env::var_os("KR_BEFORE").map(PathBuf::from);
    std::env::current_dir().ok().into_iter().chain(before).find_map(|folder| {
        let folder = folder.canonicalize().ok().filter(|folder| folder.parent() == Some(&open))?;
        let made = folder.metadata().ok()?.modified().ok()?;
        if made.elapsed().is_ok_and(|age| age > FRESH) {
            return None;
        }
        let session = folder.file_name()?.to_str()?.to_owned();
        std::fs::remove_dir(&folder).ok()?;
        Some(session)
    })
}

/// The window has come, or won't any more.
pub fn forget_window(session: &str) {
    let _ = std::fs::remove_file(command_file(session));
    let _ = std::fs::remove_dir(window_folder(session));
}

fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

fn open_linux(kr: &Path, args: &[&str]) -> anyhow::Result<bool> {
    let environment = environment();
    if !has_screen(&environment) {
        bail!("nobody is logged in at a screen");
    }
    let mine = remembered();
    let Some((app, before, program)) = APPS
        .iter()
        .filter_map(|(app, before)| Some((*app, *before, apps::program(app)?)))
        .min_by_key(|(app, ..)| *app != mine)
    else {
        return Ok(false);
    };
    let mut command = Command::new(program);
    command.args(before).env_clear().envs(environment);
    // Tilix takes a program and its arguments as one line, which it splits as a shell would.
    if app == "tilix" {
        let kr = kr.to_string_lossy();
        let words = std::iter::once(&*kr).chain(args.iter().copied());
        command.arg(words.map(quoted).collect::<Vec<_>>().join(" "));
    } else {
        command.arg(kr).args(args);
    }
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // Some stay as long as their window does, also longer than this version of the main process.
    #[cfg(unix)]
    super::on_its_own(&mut command);
    command.spawn()?.wait()?;
    Ok(true)
}

fn run(command: &mut Command) -> bool {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command.status().is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::{opens_a_folder, told_by};

    /// Its windows are left alone, so a phone's session could never be shown in one.
    #[test]
    fn no_window_for_a_phone_opens_in_warp() {
        let bundle = |id: &'static str| {
            move |name: &str| if name == "__CFBundleIdentifier" { id.into() } else { String::new() }
        };
        assert_eq!(told_by(bundle("dev.warp.Warp-Stable")), None);
        assert_eq!(told_by(bundle("com.googlecode.iterm2")), Some("iterm"));
        // As 0.1.3074 and older ones noted it.
        assert_eq!(opens_a_folder("warp"), "Terminal");
        assert_eq!(opens_a_folder("iterm"), "iTerm");
    }
}
