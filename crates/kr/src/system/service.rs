// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Keeping the main process running: launchd on macOS, the user's systemd on Linux, a scheduled
//! task on Windows, and where there is none of these, `kr` starts it itself, under a watcher of its
//! own.

#[cfg(windows)]
use super::task;
use crate::{hub, paths};
use anyhow::{Context, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Starts the main process at login, and now.
pub fn install_service() -> anyhow::Result<()> {
    if cfg!(target_os = "macos") {
        install_launchd()
    } else if cfg!(target_os = "linux") {
        // First, so that Windows starts it also where this first start fails.
        #[cfg(target_os = "linux")]
        if std::env::var_os("KR_HOME").is_none() {
            super::wsl::start_at_sign_in(&paths::this_kr());
        }
        install_systemd()
    } else {
        #[cfg(windows)]
        task::install()?;
        ensure_main()
    }
}

pub fn remove_service() -> anyhow::Result<()> {
    if cfg!(target_os = "macos") {
        let _ = quiet(Command::new("/bin/launchctl").args(["bootout", &launchd_target()]));
        remove(plist())
    } else if cfg!(target_os = "linux") {
        #[cfg(target_os = "linux")]
        if std::env::var_os("KR_HOME").is_none() {
            super::wsl::no_start_at_sign_in();
        }
        let _ = quiet(Command::new("systemctl").args(["--user", "disable", "--now", UNIT]));
        remove(unit())?;
        let _ = quiet(Command::new("systemctl").args(["--user", "daemon-reload"]));
        Ok(())
    } else {
        #[cfg(windows)]
        task::remove()?;
        Ok(())
    }
}

/// What a person reads while they have it switched off.
pub const OFF: &str = "KalaReach is off. Turn it on with kr start.";

pub fn switched_off() -> bool {
    paths::off().exists()
}

/// Off stays off: after a restart of the computer and after an update too, because `kr main` and
/// [`ensure_main`] look for this mark.
pub fn switch(on: bool) -> anyhow::Result<()> {
    if on {
        return remove(paths::off());
    }
    super::private_folder(&paths::root())?;
    std::fs::write(paths::off(), "").context("couldn't write that down")
}

/// Starts the main process if it isn't running, and waits until it answers. While KalaReach is
/// off it starts nothing.
pub fn ensure_main() -> anyhow::Result<()> {
    // First, because one that runs answers nobody but its own person.
    if crate::setup::under_sudo() {
        bail!("Run this again without sudo, so that KalaReach belongs to you.");
    }
    if answers() || switched_off() {
        return Ok(());
    }
    // Where the main process can't have its lock or its folders, it never answers, and waiting for it
    // only delays saying why.
    not_elsewhere()?;
    hub::folders().map(drop).with_context(|| {
        format!("KalaReach didn't start. It can't write in {}", paths::root().display())
    })?;
    // A test has a home of its own, which the installed service doesn't serve.
    let service = std::env::var_os("KR_HOME").is_none();
    // The system checks a program that it has not run before, which takes seconds. A copy of our
    // own that started meanwhile would keep the service's one from ever running.
    let until = Instant::now() + Duration::from_secs(15);
    let started = service
        && if cfg!(target_os = "macos") {
            launchd_starts(until)
        } else if cfg!(target_os = "linux") {
            unit().exists() && quiet(Command::new("systemctl").args(["--user", "start", UNIT]))
        } else {
            #[cfg(windows)]
            let started = task::run();
            #[cfg(not(windows))]
            let started = false;
            started
        };
    if !started || !answers_by(until) {
        detach().context("KalaReach didn't start")?;
        if !answers_by(Instant::now() + Duration::from_secs(5)) {
            // Two computers may have started it at once.
            not_elsewhere()?;
            bail!("KalaReach didn't start. Restart this computer. Log: {}", log());
        }
    }
    Ok(())
}

/// Has launchd start the main process. A window that macOS opens again at a login can be ahead of
/// launchd, which reads its jobs some seconds later, so the job is loaded here then. What the window
/// started itself would belong to the app of the window, and macOS would ask about the person's
/// folders in the name of that app.
///
/// For a program that can't start, a damaged or deleted one for example, `kickstart` waits for ever,
/// as no other command of `launchctl` does. So it ends at `until`, and has been asked all the same.
fn launchd_starts(until: Instant) -> bool {
    let kick = || {
        let mut command = Command::new("/bin/launchctl");
        ends_by(until, command.args(["kickstart", &launchd_target()])).unwrap_or(true)
    };
    // Of two windows only one loads it. The other one is refused, and finds it loaded.
    plist().exists() && (kick() || load_agent() || kick())
}

/// Whether it did what it was for. One that still runs at `until` is ended, and gives None.
fn ends_by(until: Instant, command: &mut Command) -> Option<bool> {
    let Ok(mut runs) = silent(command).spawn() else { return Some(false) };
    loop {
        match runs.try_wait() {
            Ok(Some(status)) => return Some(status.success()),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(2)),
            _ => break,
        }
    }
    let _ = runs.kill();
    let _ = runs.wait();
    None
}

/// Gives launchd the job, which starts at once. It fails where the job is loaded or switched off,
/// and without a login at the screen.
fn load_agent() -> bool {
    let domain = format!("gui/{}", user());
    quiet(Command::new("/bin/launchctl").args(["bootstrap", &domain]).arg(plist()))
}

/// Only one computer with this home folder can run it.
fn not_elsewhere() -> anyhow::Result<()> {
    match hub::elsewhere() {
        Some(name) => bail!(
            "KalaReach runs on {name}, which shares this home folder. Your phones can connect only \
             to that computer."
        ),
        None => Ok(()),
    }
}

fn log() -> String {
    paths::log().display().to_string()
}

fn answers_by(until: Instant) -> bool {
    while !answers() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

pub fn answers() -> bool {
    #[cfg(unix)]
    return std::os::unix::net::UnixStream::connect(paths::main_socket()).is_ok();
    #[cfg(windows)]
    kr_hold::windows::pipe::Stream::connect(&paths::main_socket()).is_ok()
}

/// The main process on its own, so that it outlives the terminal that started it, with a watcher
/// that starts it again when it dies.
#[cfg(unix)]
fn detach() -> std::io::Result<()> {
    super::private_folder(&paths::root())?;
    let log = super::append_private(&paths::log())?;
    let mut command = Command::new(paths::this_kr());
    command
        .args(["main", "--watch"])
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // The session of the terminal that this one happens to be in is none of its business.
    command.env_remove("KR_SESSION").env_remove("KR_TTY");
    // Nobody's child: a window starts it too, and goes on to be a shell, which would never wait
    // for it.
    super::on_its_own(&mut command);
    command.spawn()?.wait().map(drop)
}

#[cfg(windows)]
fn detach() -> std::io::Result<()> {
    start_main(&paths::this_kr(), &["main", "--watch"])
}

/// Starts the installed `kr main`, which waits for this one to leave. Windows has no way for a
/// process to become another program.
#[cfg(windows)]
pub fn replace_main() -> std::io::Result<()> {
    start_main(&paths::this_kr(), &["main", "--replace"])
}

#[cfg(windows)]
fn start_main(kr: &std::path::Path, args: &[&str]) -> std::io::Result<()> {
    use kr_hold::windows::spawn::{Console, Stdio, detached};
    super::private_folder(&paths::root())?;
    let log = super::append_private(&paths::log())?;
    let env: Vec<_> =
        std::env::vars_os().filter(|(name, _)| !name.eq_ignore_ascii_case("KR_SESSION")).collect();
    let stdio = Stdio { input: None, output: Some(&log), errors: Some(&log) };
    let args: Vec<&std::ffi::OsStr> = args.iter().map(std::ffi::OsStr::new).collect();
    detached(kr, &args, &env, &paths::root(), stdio, Console::Hidden).map(drop)
}

pub(super) fn quiet(command: &mut Command) -> bool {
    silent(command).status().is_ok_and(|status| status.success())
}

fn silent(command: &mut Command) -> &mut Command {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
}

fn remove(file: PathBuf) -> anyhow::Result<()> {
    match std::fs::remove_file(&file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("couldn't remove {}", file.display()))
        }
        _ => Ok(()),
    }
}

fn user() -> u32 {
    #[cfg(unix)]
    // SAFETY: getuid has no conditions.
    return unsafe { libc::getuid() };
    #[cfg(not(unix))]
    0
}

fn plist() -> PathBuf {
    paths::home().join("Library/LaunchAgents").join(format!("{}.plist", kr_brand::SERVICE))
}

fn launchd_target() -> String {
    format!("gui/{}/{}", user(), kr_brand::SERVICE)
}

/// What tells launchd to start this `kr`.
fn agent(kr: &Path) -> String {
    let text = |path: &Path| {
        path.display().to_string().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    };
    let (bin, log) = (text(kr), text(&paths::log()));
    let label = kr_brand::SERVICE;
    // AbandonProcessGroup: sessions outlive the main process. Interactive: not slowed down while a
    // phone waits. SuccessfulExit: a second copy that leaves at once isn't started again and again.
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key><array><string>{bin}</string><string>main</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>5</integer>
  <key>AbandonProcessGroup</key><true/>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#
    )
}

/// Computers set up by an earlier version start `bin/kr`, which leads to another place after every
/// update, and macOS then asks about the person's folders anew. launchd reads this at the next login.
/// Remove it once no version up to 0.1.1968 is left to update from.
#[cfg(target_os = "macos")]
pub fn refresh_service() {
    use crate::update::versions;
    // What launchd reads isn't for the home of a test.
    if std::env::var_os("KR_HOME").is_some() {
        return;
    }
    let file = plist();
    let Ok(now) = std::fs::read_to_string(&file) else { return };
    // One that runs from another place may do so because launchd's copy doesn't.
    if now == agent(&paths::main_kr()) && versions::runs_from_main() {
        return;
    }
    let placed = versions::place_main().map_err(anyhow::Error::from);
    if let Err(error) = placed.and_then(|main| write(&file, &agent(&main))) {
        tracing::warn!("macOS will ask about folders again after an update: {error:#}");
    }
}

fn install_launchd() -> anyhow::Result<()> {
    let kr = paths::this_kr();
    #[cfg(target_os = "macos")]
    let kr = crate::update::versions::place_main().unwrap_or(kr);
    let file = plist();
    write(&file, &agent(&kr))?;
    let target = launchd_target();
    let _ = quiet(Command::new("/bin/launchctl").args(["bootout", &target]));
    // The one that was there takes a moment to stop, and launchd refuses a new one until then.
    for _ in 0..100 {
        if !quiet(Command::new("/bin/launchctl").args(["print", &target])) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !load_agent() {
        // Somebody may have switched it off. Without a login at the screen there is no such
        // domain, over SSH for example, and it starts at the next login then.
        let _ = quiet(Command::new("/bin/launchctl").args(["enable", &target]));
        if !load_agent() {
            ensure_main()?;
        }
    }
    Ok(())
}

/// In the place of the old one in one step, so that a full disk doesn't leave half a file.
fn write(file: &Path, content: &str) -> anyhow::Result<()> {
    std::fs::create_dir_all(file.parent().context("no home folder")?)?;
    let new = file.with_extension("new");
    let mut out = std::fs::File::create(&new)?;
    out.write_all(content.as_bytes())?;
    out.sync_all()?;
    super::replace(&new, file)?;
    Ok(())
}

const UNIT: &str = "kalareach.service";

fn unit() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| paths::home().join(".config"));
    config.join("systemd/user").join(UNIT)
}

/// The person's systemd starts it at each login, and stops it after the last logout unless their
/// services stay.
#[cfg(target_os = "linux")]
pub fn starts_at_login() -> bool {
    quiet(Command::new("systemctl").args(["--user", "is-enabled", "--quiet", UNIT]))
}

/// systemd refuses a program with a quote or a backslash in its path, as below `/home/o'brien`, but
/// takes such a path as a word that it hands on.
fn unit_command(kr: &str) -> String {
    let kr = kr.replace('%', "%%");
    if !kr.contains(['\'', '"', '\\']) {
        return format!("\"{kr}\" main");
    }
    let kr = kr.replace('\\', r"\\").replace('"', "\\\"").replace('$', "$$");
    format!("/usr/bin/env \"{kr}\" main")
}

fn install_systemd() -> anyhow::Result<()> {
    // Containers, WSL and Alpine have no systemd for the user. There `kr` starts it itself.
    if !quiet(Command::new("systemctl").args(["--user", "show-environment"])) {
        return ensure_main();
    }
    let run = unit_command(&paths::this_kr().display().to_string());
    // KillMode=process: stopping or updating the main process never ends a session.
    let content = format!(
        "[Unit]\nDescription=KalaReach\n\n[Service]\nExecStart={run}\nRestart=on-failure\n\
         RestartSec=2\nKillMode=process\n\n[Install]\nWantedBy=default.target\n"
    );
    write(&unit(), &content)?;
    let _ = quiet(Command::new("systemctl").args(["--user", "daemon-reload"]));
    // So that it runs without a login. Allowed for oneself on an ordinary system, and where it
    // isn't, nobody is asked for a password in the middle of the install.
    let _ = quiet(Command::new("loginctl").args(["--no-ask-password", "enable-linger"]));
    if !quiet(Command::new("systemctl").args(["--user", "enable", "--now", UNIT])) {
        ensure_main()?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_command_that_never_ends_is_ended() {
        let after = |seconds| Instant::now() + Duration::from_secs(seconds);
        assert_eq!(ends_by(after(20), &mut Command::new("true")), Some(true));
        assert_eq!(ends_by(after(20), &mut Command::new("false")), Some(false));
        assert_eq!(ends_by(after(20), &mut Command::new("/no/such/program")), Some(false));
        let late = after(30);
        assert_eq!(ends_by(after(1), Command::new("sleep").arg("60")), None);
        assert!(Instant::now() < late);
    }
}
