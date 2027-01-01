// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The lines in the shells' start files, in real shells on a terminal: a session while `kr` works,
//! and the person's own prompt when it is gone or stuck. Linux only: there `kr setup` finds the
//! service manager by name, so a stand-in keeps the test away from the real one.

#![cfg(target_os = "linux")]

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(20);
const DID_NOT: &str = "KalaReach did not start. This is a normal terminal.";

/// A home folder of its own with `kr` set up in it.
struct Home(PathBuf);

impl Home {
    fn new(shell: &str) -> Home {
        let name = Path::new(shell).file_name().unwrap().to_string_lossy().into_owned();
        static HOMES: AtomicU32 = AtomicU32::new(0);
        let number = HOMES.fetch_add(1, Ordering::Relaxed);
        let path = format!("/tmp/kr-lines-{}-{number}-{name}", std::process::id());
        let home = Home(PathBuf::from(path));
        fs::create_dir_all(home.0.join("stubs")).unwrap();
        for manager in ["systemctl", "loginctl"] {
            script(&home.0.join("stubs").join(manager), "exit 1");
        }
        let key = "export PUSHARY_API_KEY=not-a-key\n";
        fs::write(home.0.join(".bashrc"), format!("PS1='PS> '\n{key}")).unwrap();
        fs::write(home.0.join(".zshrc"), format!("PROMPT='PS> '\n{key}")).unwrap();
        let fish = home.0.join(".config/fish");
        fs::create_dir_all(&fish).unwrap();
        let prompt =
            "function fish_prompt; echo -n 'PS> '; end\nset -gx PUSHARY_API_KEY not-a-key\n";
        fs::write(fish.join("config.fish"), prompt).unwrap();
        let setup = home.command(env!("CARGO_BIN_EXE_kr"), shell).arg("setup").output().unwrap();
        assert!(setup.status.success(), "{}", String::from_utf8_lossy(&setup.stderr));
        home
    }

    fn command(&self, program: &str, shell: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.join("stubs").display()))
            .env("HOME", &self.0)
            .env("SHELL", shell)
            .env("TERM", "xterm")
            .env("KR_DOWNLOADS", "http://127.0.0.1:1")
            .current_dir(&self.0)
            .stdin(Stdio::null());
        command
    }

    fn kr(&self) -> PathBuf {
        self.0.join(".kalareach/bin/kr")
    }

    fn sessions(&self) -> Vec<String> {
        let names = fs::read_dir(self.0.join(".kalareach/run/s")).into_iter().flatten().flatten();
        names.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let mut uninstall = self.command(env!("CARGO_BIN_EXE_kr"), "/bin/sh");
        let _ = uninstall.args(["uninstall", "--yes"]).output();
        // Whatever a failed test left. Only processes of this home have its path.
        let _ = Command::new("pkill").args(["-9", "-f"]).arg(&self.0).status();
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn script(path: &Path, does: &str) {
    fs::write(path, format!("#!/bin/sh\n{does}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A terminal that a terminal app on a Mac opens for a phone is a folder of kr's, named after the
/// session: the lines find that out from `kr`, within the time that they give it. Any other folder,
/// also one of ours that was left behind, is a folder like any other.
fn a_window_for_a_phone(home: &Home, shell: &str) {
    let open = home.0.join(".kalareach/run/open");
    let mut first = Window::open(home, shell);
    first.expect("PS> ");
    let session = home.sessions().pop().unwrap();
    // What the lines told kr is not the session's to see.
    first.line("echo before=\"$KR_BEFORE\".");
    first.expect("before=.");

    // A fresh folder of the session's: its window, which closes with it.
    let folder = open.join(&session);
    fs::create_dir_all(&folder).unwrap();
    let mut window = Window::at(home, shell, &["-i"], &folder);
    // It shows the screen as it is, so the space after the prompt isn't sent.
    window.expect("PS>");
    window.line("echo in=$KR_SESSION.");
    window.expect(&format!("in={session}."));
    assert!(!folder.exists(), "{shell}: the folder is still there for another window");
    assert_eq!(home.sessions().len(), 1, "{shell}");

    // Left behind, and folders that only look like it.
    let old = open.join(&session);
    fs::create_dir_all(&old).unwrap();
    let past = std::time::SystemTime::now() - Duration::from_secs(120);
    File::open(&old).unwrap().set_modified(past).unwrap();
    let elsewhere = home.0.join("run/open").join(&session);
    fs::create_dir_all(&elsewhere).unwrap();
    for folder in [&old, &elsewhere, &open] {
        let mut other = Window::at(home, shell, &["-i"], folder);
        other.expect("PS> ");
        other.line("echo in=$KR_SESSION.");
        other.expect("in=");
        other.expect(".");
        assert_eq!(home.sessions().len(), 2, "{shell}: {}", folder.display());
        other.line("exit");
        assert_eq!(other.closed().code(), Some(0), "{shell}");
        // The session ends a moment after its window.
        let until = Instant::now() + SOON;
        while home.sessions().len() > 1 {
            assert!(Instant::now() < until, "{shell}: the session stayed after its window");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(old.exists() && elsewhere.exists(), "{shell}");

    window.line("exit");
    window.closed();
    first.closed();
    fs::remove_dir(&old).unwrap();
    no_session_stays(home, shell);

    // While a phone's window is on its way, another window keeps its prompt.
    let mut first = Window::open(home, shell);
    first.expect("PS> ");
    let session = home.sessions().pop().unwrap();
    let folder = open.join(&session);
    fs::create_dir_all(&folder).unwrap();
    // (Quoted, because fish leaves out a whole word that has an unset name in it.)
    let mut other = Window::open(home, shell);
    other.expect("PS> ");
    other.line("echo out=\"$KR_SESSION\".");
    other.expect("out=.");
    other.line("exit");
    other.closed();
    assert_eq!(home.sessions().len(), 1, "{shell}");

    // A start file that goes somewhere else before our lines: still the phone's window. (fish runs
    // our lines before the person's own start file.)
    if !shell.ends_with("fish") {
        let rc = home.0.join(if shell.ends_with("zsh") { ".zshrc" } else { ".bashrc" });
        let was = fs::read_to_string(&rc).unwrap();
        fs::write(&rc, format!("cd /usr/share\n{was}")).unwrap();
        let mut window = Window::at(home, shell, &["-i"], &folder);
        window.expect("PS>");
        window.line("echo in=$KR_SESSION.");
        window.expect(&format!("in={session}."));
        fs::write(&rc, was).unwrap();
        assert_eq!(home.sessions().len(), 1, "{shell}");
        window.line("exit");
        window.closed();
    } else {
        first.line("exit");
    }
    first.closed();
    let _ = fs::remove_dir(&folder);
    no_session_stays(home, shell);
}

/// The holder of a session that ended still knows the name of its terminal, which the next window
/// may get, and would take that window for one of its own.
fn no_session_stays(home: &Home, shell: &str) {
    let until = Instant::now() + SOON;
    while !home.sessions().is_empty() {
        assert!(Instant::now() < until, "{shell}: a session stayed");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A terminal window with a shell in it.
struct Window {
    master: File,
    shell: Child,
    seen: Vec<u8>,
    at: usize,
}

impl Window {
    fn open(home: &Home, shell: &str) -> Window {
        Window::with(home, shell, &["-i"])
    }

    fn with(home: &Home, shell: &str, args: &[&str]) -> Window {
        Window::at(home, shell, args, &home.0)
    }

    fn at(home: &Home, shell: &str, args: &[&str], folder: &Path) -> Window {
        let mut command = home.command(shell, shell);
        command.args(args).current_dir(folder);
        Window::spawn(command)
    }

    fn spawn(mut command: Command) -> Window {
        let (mut master, mut slave) = (0, 0);
        let size = libc::winsize { ws_row: 24, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: fills in the two descriptors and reads the size.
        let opened = unsafe {
            libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), &size)
        };
        assert_eq!(opened, 0);
        // SAFETY: both were just opened, and nothing else owns them.
        let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
        // SAFETY: sets a flag on a descriptor of our own.
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        command.stdin(slave.try_clone().unwrap()).stdout(slave.try_clone().unwrap()).stderr(slave);
        // SAFETY: both calls are allowed between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY, 0);
                Ok(())
            })
        };
        let shell = command.spawn().unwrap();
        Window { master, shell, seen: Vec::new(), at: 0 }
    }

    fn pump(&mut self) {
        let mut ready =
            libc::pollfd { fd: self.master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one entry, as said.
        if unsafe { libc::poll(&mut ready, 1, 50) } > 0 {
            let mut buffer = [0; 4096];
            // An error is a terminal with nobody left in it.
            let n = self.master.read(&mut buffer).unwrap_or(0);
            self.seen.extend_from_slice(&buffer[..n]);
        }
    }

    fn expect(&mut self, text: &str) {
        let until = Instant::now() + SOON;
        loop {
            let found = self.seen[self.at..].windows(text.len()).position(|w| w == text.as_bytes());
            if let Some(found) = found {
                self.at += found + text.len();
                return;
            }
            let all = String::from_utf8_lossy(&self.seen);
            assert!(Instant::now() < until, "no {text:?} in {all:?}");
            self.pump();
        }
    }

    /// The terminal goes, as with a closed window.
    fn hang_up(self) {
        let Window { master, mut shell, .. } = self;
        drop(master);
        let until = Instant::now() + SOON;
        while shell.try_wait().unwrap().is_none() {
            assert!(Instant::now() < until, "the window stayed after its terminal");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn line(&mut self, text: &str) {
        self.master.write_all(format!("{text}\r").as_bytes()).unwrap();
    }

    fn closed(&mut self) -> ExitStatus {
        let until = Instant::now() + SOON;
        loop {
            if let Some(status) = self.shell.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < until, "the window stayed open");
            self.pump();
        }
    }
}

/// The person's own prompt, in no session.
fn plain(window: &mut Window) {
    window.expect("PS> ");
    // Quoted for fish, which drops a whole word with an unset variable in it.
    window.line("echo \"out=$KR_SESSION.\"");
    window.expect("out=.");
    window.line("exit");
    window.closed();
}

/// The names of the shell's variables, as `list` prints them.
fn variables(home: &Home, window: &mut Window, list: &str) -> BTreeSet<String> {
    window.line(&format!("{list} >names; echo li''sted"));
    window.expect("listed");
    fs::read_to_string(home.0.join("names")).unwrap().lines().map(str::to_owned).collect()
}

/// An agent that is started by its full path, past our own `claude`, gets no key of Pushary's. The
/// shell has it again at the next prompt, and nothing of ours stays behind. Each program misses only
/// what is hidden from it.
fn no_pushary_by_path(home: &Home, window: &mut Window, shell: &str) {
    for name in ["claude", "mine"] {
        script(&home.0.join(name), "echo key=$PUSHARY_API_KEY,$MINE.");
    }
    // What a match leaves behind in zsh and bash, with something of the person's own in it, and in
    // zsh the option that counts an array from another number.
    let (list, mine, kept) = match Path::new(shell).file_name().and_then(|name| name.to_str()) {
        Some("zsh") => (
            "print -l ${(k)parameters}",
            "MATCH=mine match=(mine); setopt ksharrays",
            Some(("echo m=$MATCH/$match.", "m=mine/mine.")),
        ),
        Some("bash") => {
            ("compgen -v", "[[ abc =~ b ]]", Some(("echo m=${BASH_REMATCH[0]}.", "m=b.")))
        }
        _ => ("set -n", "true", None),
    };
    window.line(mine);
    // As from a plugin of another program that hides another variable.
    let more = match Path::new(shell).file_name().and_then(|name| name.to_str()) {
        Some("fish") => "set -ga __kr_hides mine MINE=",
        // bash made its quick test from the names that were there when it started.
        Some("bash") => "__kr_hides+=(mine MINE=); __kr_named() { :; }",
        _ => "__kr_hides+=(mine MINE=)",
    };
    window.line(&format!("{more}; export MINE=own"));
    let before = variables(home, window, list);
    for (name, gets) in [("claude", "key=,own."), ("mine", "key=not-a-key,.")] {
        window.line(&format!("{}/{name}", home.0.display()));
        window.expect(gets);
        window.line("echo then=$PUSHARY_API_KEY,$MINE.");
        window.expect("then=not-a-key,own.");
    }
    if let Some((line, shows)) = kept {
        window.line(line);
        window.expect(shows);
    }
    // The name twice on one line, which bash's trap sees once for each command.
    let agent = format!("{}/claude", home.0.display());
    let other = format!("{}/mine", home.0.display());
    for (line, gets) in [
        (format!("{agent}; {agent}"), "key=,own."),
        (format!("{agent} | grep -v claude"), "key=,own."),
        (format!("{agent}; {other}"), "key=,."),
    ] {
        window.line(&line);
        window.expect(gets);
        window.line("echo \"then=$PUSHARY_API_KEY.$PUSHARY_CONFIG_FILE.$MINE.\"");
        window.expect("then=not-a-key..own.");
    }
    let after = variables(home, window, list);
    assert_eq!(after.symmetric_difference(&before).collect::<Vec<_>>(), [""; 0], "{shell}");
}

fn check(shell: &str) {
    let home = Home::new(shell);

    let mut window = Window::open(&home, shell);
    window.expect("PS> ");
    let sessions = home.sessions();
    assert_eq!(sessions.len(), 1, "{shell}");
    window.line("echo in=$KR_SESSION.");
    window.expect(&format!("in={}.", sessions[0]));
    // A shell in the session that lost the variables, as after `sudo -s`, is in it all the same.
    window.line(&format!("env -u KR_SESSION -u KR_TTY {shell} -i"));
    window.expect("PS> ");
    window.line("echo in''ner=$KR_SESSION.");
    window.expect("inner=.");
    assert_eq!(home.sessions().len(), 1, "{shell}");
    window.line("exit");
    window.expect("PS> ");
    // And so it is where the session has too much to do to say in time that it is one.
    let socket = home.0.join(".kalareach/run/s").join(&sessions[0]);
    fs::rename(&socket, home.0.join("aside")).unwrap();
    let busy = UnixListener::bind(&socket).unwrap();
    window.line(&format!("env -u KR_SESSION -u KR_TTY {shell} -i"));
    window.expect("PS> ");
    window.line("echo bu''sy=$KR_SESSION.");
    window.expect("busy=.");
    window.line("exit");
    window.expect("PS> ");
    drop(busy);
    fs::rename(home.0.join("aside"), &socket).unwrap();
    // A terminal opens a new tab where its program is. That is in the shell's folder by the time
    // the terminal has the output that came after the cd.
    window.line("cd /usr/share && echo mo''ved");
    window.expect("moved");
    let program = format!("/proc/{}/cwd", window.shell.id());
    assert_eq!(fs::read_link(&program).unwrap(), Path::new("/usr/share"), "{shell}");
    window.line("cd");
    no_pushary_by_path(&home, &mut window, shell);
    // The window ends as the shell in the session does, and nothing stays.
    window.line("exit 3");
    assert_eq!(window.closed().code(), Some(3), "{shell}");

    // What is typed before the shell is there, as when a terminal app opens a file, runs in the
    // session.
    let mut window = Window::open(&home, shell);
    window.line("[ -n \"$KR_SESSION\" ] && echo early$((6*7)); exit");
    window.expect("early42");
    assert_eq!(window.closed().code(), Some(0), "{shell}");

    // A terminal that is opened to run something runs it, in no session.
    let mut window = Window::with(&home, shell, &["-ic", "echo ran=$KR_SESSION."]);
    window.expect("ran=.");
    assert_eq!(window.closed().code(), Some(0), "{shell}");

    if shell.ends_with("bash") {
        fs::write(home.0.join("job.sh"), "echo ran=$KR_SESSION.\n").unwrap();
        let mut window = Window::with(&home, shell, &["-i", "job.sh"]);
        window.expect("ran=.");
        assert_eq!(window.closed().code(), Some(0), "{shell}");
        // What an option takes is no script.
        let mut window = Window::with(&home, shell, &["-o", "physical", "-i"]);
        window.line("[ -n \"$KR_SESSION\" ] && echo opt$((6*7)); exit");
        window.expect("opt42");
        assert_eq!(window.closed().code(), Some(0), "{shell}");
    }

    a_window_for_a_phone(&home, shell);
    without_kr(&home, shell);
    a_slow_answer(&home, shell);
    some_windows_are_left_alone(&home, shell);
    a_login_says_what_still_runs(&home, shell);
}

/// A terminal in an editor or in a pane of tmux keeps its shell, and so does the one that Midnight
/// Commander works with, which stops itself to say that it is ready. Over SSH from Linux's own
/// console the terminal is one like any other.
fn some_windows_are_left_alone(home: &Home, shell: &str) {
    for (name, value, alone) in [
        ("MC_SID", "7", true),
        ("TMUX", "/tmp/tmux-1000/default,1,0", true),
        ("TERM_PROGRAM", "vscode", true),
        ("TERM_PROGRAM", "vscodium", false),
        ("TERMINAL_EMULATOR", "JetBrains-JediTerm", true),
        ("TERM", "dumb", true),
        ("TERM", "linux", false),
    ] {
        let mut command = home.command(shell, shell);
        command.env(name, value).arg("-i");
        let mut window = Window::spawn(command);
        window.expect("PS> ");
        assert_eq!(home.sessions().is_empty(), alone, "{shell}: {name}={value}");
        window.line("exit");
        window.closed();
        no_session_stays(home, shell);
    }

    // Dolphin tells by the process that it started whether something runs in its panel.
    let mut panel = home.command("/bin/sh", shell);
    panel.arg0("dolphin").args(["-c", "\"$0\" -i; exit $?", shell]);
    let mut window = Window::spawn(panel);
    window.expect("PS> ");
    assert!(home.sessions().is_empty(), "{shell}: in Dolphin's panel");
    window.line("exit");
    window.closed();
}

/// A login over SSH says what already runs here, also while the window that started it is still
/// there, as over a connection that hangs.
fn a_login_says_what_still_runs(home: &Home, shell: &str) {
    let mut first = Window::open(home, shell);
    first.expect("PS> ");
    first.line("echo run''ning; sleep 600");
    first.expect("running");
    let until = Instant::now() + SOON;
    loop {
        let mut login = home.command(shell, shell);
        login.env("SSH_CONNECTION", "192.0.2.1 50000 192.0.2.2 22").arg("-i");
        let mut next = Window::spawn(login);
        next.expect("PS> ");
        let said = String::from_utf8_lossy(&next.seen).into_owned();
        next.line("exit");
        next.closed();
        if said.contains("1 session is still running here: kr open ") {
            break;
        }
        assert!(Instant::now() < until, "{shell}: {said:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
    first.hang_up();
}

/// A window with a session of its own, at its first prompt: the window and the session's id.
fn joined(home: &Home, shell: &str) -> (Window, String) {
    let before = home.sessions();
    let mut window = Window::open(home, shell);
    window.expect("PS> ");
    let id = home.sessions().into_iter().find(|id| !before.contains(id)).unwrap();
    (window, id)
}

/// The main process of a home, as an update leaves it: the old one is asked to end, and another
/// takes its place.
fn replace_main(home: &Home, shell: &str) -> Child {
    let pid = home.0.join(".kalareach/run/update.pid");
    let old = fs::read_to_string(&pid).unwrap();
    let mut new = home.command(env!("CARGO_BIN_EXE_kr"), shell);
    let new = new.args(["main", "--replace"]).stdout(Stdio::null()).stderr(Stdio::null());
    let new = new.spawn().unwrap();
    assert!(Command::new("kill").arg(&old).status().unwrap().success());
    let until = Instant::now() + SOON;
    while fs::read_to_string(&pid).ok().is_none_or(|now| now != new.id().to_string()) {
        assert!(Instant::now() < until, "{shell}: no new main process");
        std::thread::sleep(Duration::from_millis(50));
    }
    new
}

/// A command that runs need not have a program of its own, as a loop of the shell's and `read`
/// have not: its session stays when the window goes. A window that goes at its prompt takes its
/// session along, also after a command ended or was stopped, and after the main process was
/// replaced in the middle of a loop.
fn a_closed_window_keeps_what_the_shell_itself_runs(shell: &str) {
    let home = Home::new(shell);
    // The second goes on until there is a file of this name.
    let (forever, until_told) = match shell.ends_with("fish") {
        true => ("echo go''ing; while true; end", "echo go''ing; while not test -e over; end"),
        false => {
            ("echo go''ing; while :; do :; done", "echo go''ing; while ! [ -e over ]; do :; done")
        }
    };

    let (mut looping, loops) = joined(&home, shell);
    looping.line(forever);
    looping.expect("going");
    let (mut reading, reads) = joined(&home, shell);
    reading.line("echo ask''ing; read answer");
    reading.expect("asking");
    let (mut resting, rests) = joined(&home, shell);
    resting.line("echo res''ting");
    resting.expect("resting");
    let (mut after, ended) = joined(&home, shell);
    after.line("sleep 6; echo do''ne");
    after.expect("done");
    let (mut broken, stopped) = joined(&home, shell);
    // A program, which says itself that it is in front. The shells can miss a Ctrl+C in a loop.
    broken.line("sh -c 'echo go\"\"ing; exec sleep 600'");
    broken.expect("going");
    broken.master.write_all(b"\x03").unwrap();
    broken.expect("PS> ");
    let (mut across, crosses) = joined(&home, shell);
    across.line(forever);
    across.expect("going");
    let (mut over, finishes) = joined(&home, shell);
    over.line(until_told);
    over.expect("going");

    let mut main = replace_main(&home, shell);
    // Ends under the new main process what began under the old one.
    fs::write(home.0.join("over"), "").unwrap();
    over.expect("PS> ");
    std::thread::sleep(Duration::from_secs(2));
    for window in [looping, reading, resting, after, broken, across, over] {
        window.hang_up();
    }
    std::thread::sleep(Duration::from_secs(45));

    let left: BTreeSet<String> = home.sessions().into_iter().collect();
    let gone = [
        ("at the prompt", rests),
        ("after a command", ended),
        ("after Ctrl+C", stopped),
        ("after a loop that the new main process saw end", finishes),
    ];
    for (what, id) in gone {
        assert!(!left.contains(&id), "{shell}: the session stayed, {what}");
    }
    let kept = [("a loop", loops), ("read", reads), ("a loop across a new main process", crosses)];
    for (what, id) in kept {
        assert!(left.contains(&id), "{shell}: the session ended in the middle of {what}");
    }
    let _ = main.kill();
    let _ = main.wait();
}

/// What a shell wrote into this file of its home, which then is gone again.
fn written(home: &Home, name: &str) -> String {
    let file = home.0.join(name);
    let until = Instant::now() + SOON;
    loop {
        let text = fs::read_to_string(&file).unwrap_or_default();
        if text.ends_with('\n') {
            fs::remove_file(&file).unwrap();
            return text.trim().to_owned();
        }
        assert!(Instant::now() < until, "nothing wrote {name}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The processes of the terminal session that this one leads, without the dead ones.
fn session_of(leader: &str) -> Vec<String> {
    let all = fs::read_dir("/proc").unwrap().flatten();
    let numbers = all.filter_map(|entry| entry.file_name().into_string().ok());
    let is_one = |pid: &String| {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let after = stat.rsplit(')').next().unwrap_or_default();
        let fields: Vec<&str> = after.split_whitespace().collect();
        fields.get(3) == Some(&leader) && !["Z", "X"].contains(&fields[0])
    };
    numbers.filter(|name| name.parse::<u32>().is_ok()).filter(is_one).collect()
}

/// Two copies of the shell, as some prompts keep them for what they show: with a program that lives
/// as long as they do, and they end once their shell has gone.
const HELPER: &str = "( (sleep 600 & while kill -0 $$; do sleep 2; done; kill $!) \
                      </dev/null >/dev/null 2>&1 & )\n";
/// A loop of the person's own that looks just like those and doesn't care for the shell. It is in a
/// group of its own, or the system hangs it up with the shell, in any terminal.
const OWN: &str = "[ ! -e own ] || { set -m; ( (sh -c 'echo $PPID' >loop; i=0; \
                   while [ $((i+=1)) -lt 300 ]; do sleep 2; done) </dev/null >/dev/null 2>&1 & ); }\n";
/// It is there as itself before the prompt is.
const SERVES: &str =
    "[ ! -e serve ] || { ( sleep 600 </dev/null >/dev/null 2>&1 & ); sleep 0.5; }\n";

/// A window that goes at a prompt with copies of the shell beside it takes its session along, also
/// if somebody typed before the prompt was there, and under another main process than the one that
/// saw them come. Only the shell is ended there: what belongs to the prompt ends by itself, and a
/// loop of the person's that can't be told from it runs on. Work in the background keeps the
/// session, also as a copy of the shell, and so does a program that the start file began.
fn a_closed_window_ends_a_prompt_with_copies_of(shell: &str) {
    let home = Home::new(shell);
    let start = home.0.join(if shell.ends_with("zsh") { ".zshrc" } else { ".bashrc" });
    let lines = fs::read_to_string(&start).unwrap();
    fs::write(&start, format!("{lines}{HELPER}{OWN}{SERVES}")).unwrap();
    // A session of its own, for a start file that finds this file.
    let with = |name: &str| {
        fs::write(home.0.join(name), "").unwrap();
        let joined = joined(&home, shell);
        fs::remove_file(home.0.join(name)).unwrap();
        joined
    };
    // Typed before the shell reads.
    let ahead = |line: &str, shown: &str| {
        let before = home.sessions();
        let mut window = Window::open(&home, shell);
        window.line(line);
        window.line(&format!("echo {}''{}", &shown[..2], &shown[2..]));
        window.expect(shown);
        let new = home.sessions().into_iter().find(|id| !before.contains(id)).unwrap();
        (window, new)
    };
    // Typed at the prompt, as fast as a person is.
    let then = |line: &str| {
        let (mut window, id) = joined(&home, shell);
        std::thread::sleep(Duration::from_secs(1));
        window.line(line);
        window.line("echo $$ >shell");
        (window, id, written(&home, "shell"))
    };

    let (rests, rested) = joined(&home, shell);
    let (used, ended, leader) = then("true");
    let what = |pid: &String| fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let copies = session_of(&leader).iter().filter(|pid| what(pid) == what(&leader)).count();
    assert!(copies > 1, "{shell}: no copies, so this shows nothing");
    let (early, left) = ahead("true", "before");
    let (owner, owned) = with("own");
    let own = written(&home, "loop");
    let (looping, loops) = ahead("(while :; do sleep 2; done) &", "looping");
    let (job, works, _) = then("sleep 600 &");
    let (hidden, hides, _) = then("( (while :; do sleep 2; done) </dev/null >/dev/null 2>&1 & )");
    let (serving, serves) = with("serve");

    let mut main = replace_main(&home, shell);
    let (later, goes) = joined(&home, shell);
    std::thread::sleep(Duration::from_secs(2));
    // Those that stay first, so that they have had their time when the others are gone.
    for window in [looping, job, hidden, serving] {
        window.hang_up();
    }
    std::thread::sleep(Duration::from_secs(2));
    for window in [rests, used, early, owner, later] {
        window.hang_up();
    }
    let gone = [
        ("where nobody typed", rested),
        ("after a command", ended),
        ("after a line that was typed ahead", left),
        ("with a loop of the start file", owned),
        ("that the new main process saw start", goes),
    ];
    let until = Instant::now() + Duration::from_secs(60);
    for (what, id) in gone {
        while home.sessions().contains(&id) {
            assert!(Instant::now() < until, "{shell}: the session stayed, {what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    while !session_of(&leader).is_empty() {
        assert!(Instant::now() < until, "{shell}: some of it still runs");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(Path::new("/proc").join(&own).exists(), "{shell}: the person's loop was ended");
    assert!(Command::new("kill").arg(&own).status().unwrap().success());
    let left = home.sessions();
    let stay = [
        ("a loop that was typed ahead", loops),
        ("a job", works),
        ("a loop that the shell doesn't know of", hides),
        ("a start file's program", serves),
    ];
    for (what, id) in stay {
        assert!(left.contains(&id), "{shell}: the session ended under {what}");
    }
    let _ = main.kill();
    let _ = main.wait();
}

#[test]
fn a_closed_window_ends_a_prompt_with_copies_of_bash() {
    a_closed_window_ends_a_prompt_with_copies_of("/bin/bash");
}

#[test]
fn a_closed_window_ends_a_prompt_with_copies_of_zsh() {
    if Path::new("/usr/bin/zsh").exists() {
        a_closed_window_ends_a_prompt_with_copies_of("/usr/bin/zsh");
    }
}

/// Where `kr` can't write, as on a disk that has turned read-only, it says so at once instead of
/// waiting for a main process that can't start.
#[test]
fn a_home_that_cannot_be_written_is_said_at_once() {
    // SAFETY: geteuid has no conditions. Root writes anywhere.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let home = Home::new("/bin/bash");
    // A service manager that takes the order and starts nothing that stays, as systemd does.
    script(&home.0.join("stubs/systemctl"), "exit 0");
    let unit = home.0.join(".config/systemd/user/kalareach.service");
    fs::create_dir_all(unit.parent().unwrap()).unwrap();
    fs::write(&unit, "").unwrap();
    // The main process answers a moment before it has written its number.
    let file = home.0.join(".kalareach/run/update.pid");
    let until = Instant::now() + SOON;
    while fs::read_to_string(&file).unwrap_or_default().is_empty() {
        assert!(Instant::now() < until, "no main process");
        std::thread::sleep(Duration::from_millis(50));
    }
    let pid = fs::read_to_string(&file).unwrap();
    assert!(Command::new("kill").arg(&pid).status().unwrap().success());
    let main = home.0.join(".kalareach/run/main");
    let until = Instant::now() + SOON;
    while std::os::unix::net::UnixStream::connect(&main).is_ok() {
        assert!(Instant::now() < until, "the main process stayed");
        std::thread::sleep(Duration::from_millis(50));
    }
    let lock = home.0.join(".kalareach/run/main.lock");
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o400)).unwrap();
    let asked = Instant::now();
    let status =
        home.command(env!("CARGO_BIN_EXE_kr"), "/bin/bash").arg("status").output().unwrap();
    let said = String::from_utf8_lossy(&status.stderr);
    assert!(said.contains("It can't write in "), "{said}");
    assert!(asked.elapsed() < Duration::from_secs(5), "{:?}", asked.elapsed());
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_closed_window_keeps_what_bash_runs_itself() {
    a_closed_window_keeps_what_the_shell_itself_runs("/bin/bash");
}

#[test]
fn a_closed_window_keeps_what_zsh_runs_itself() {
    if Path::new("/usr/bin/zsh").exists() {
        a_closed_window_keeps_what_the_shell_itself_runs("/usr/bin/zsh");
    }
}

#[test]
fn a_closed_window_keeps_what_fish_runs_itself() {
    if Path::new("/usr/bin/fish").exists() {
        a_closed_window_keeps_what_the_shell_itself_runs("/usr/bin/fish");
    }
}

/// How long the lines take the computer to have been up. A machine that runs tests has often
/// only just started, when they wait longer. Returns the lines as they were, and where they are.
fn up_for(home: &Home, shell: &str, seconds: u32) -> (PathBuf, String) {
    let name = Path::new(shell).file_name().unwrap().to_string_lossy().into_owned();
    let lines = home.0.join(".kalareach/shell").join(format!("join.{name}"));
    let was = fs::read_to_string(&lines).unwrap();
    let uptime = home.0.join("uptime");
    fs::write(&uptime, format!("{seconds}.00 1.00\n")).unwrap();
    fs::write(&lines, was.replace("/proc/uptime", uptime.to_str().unwrap())).unwrap();
    (lines, was)
}

const DAYS: u32 = 100_000;

/// `kr` gone, stuck or broken: the window keeps its own shell, also in the folder of a session.
/// `kr`, its lines and its folders are as they were afterwards.
fn without_kr(home: &Home, shell: &str) {
    let (lines, was) = up_for(home, shell, DAYS);
    let folder = home.0.join(".kalareach/run/open/abc234");
    fs::create_dir_all(&folder).unwrap();
    let kr = fs::read_link(home.kr()).unwrap();
    fs::remove_file(home.kr()).unwrap();
    plain(&mut Window::open(home, shell));
    plain(&mut Window::at(home, shell, &["-i"], &folder));

    script(&home.kr(), "exec sleep 30");
    let began = Instant::now();
    let mut window = Window::open(home, shell);
    window.expect(DID_NOT);
    assert!(began.elapsed() < Duration::from_secs(10), "{shell}");
    plain(&mut window);

    // Half an answer is none.
    script(&home.kr(), "printf abc; exec sleep 30");
    let began = Instant::now();
    let mut window = Window::open(home, shell);
    window.expect(DID_NOT);
    assert!(began.elapsed() < Duration::from_secs(10), "{shell}");
    plain(&mut window);

    script(&home.kr(), "kill -9 $$");
    let mut window = Window::open(home, shell);
    window.expect(DID_NOT);
    plain(&mut window);
    let mut window = Window::at(home, shell, &["-i"], &folder);
    window.expect(DID_NOT);
    plain(&mut window);

    script(&home.kr(), "exec sleep 30");
    let began = Instant::now();
    let mut window = Window::at(home, shell, &["-i"], &folder);
    window.expect(DID_NOT);
    assert!(began.elapsed() < Duration::from_secs(10), "{shell}");
    plain(&mut window);

    // A window that is left alone doesn't ask it.
    script(&home.kr(), "touch ~/asked");
    for (name, value) in [
        ("TMUX", "/tmp/tmux-0/default,1,0"),
        ("TERM_PROGRAM", "VSCode"),
        ("TERMINAL_EMULATOR", "JetBrains-JediTerm"),
    ] {
        let mut command = home.command(shell, shell);
        command.env(name, value).arg("-i");
        plain(&mut Window::spawn(command));
        assert!(!home.0.join("asked").exists(), "{shell}: {name}");
    }
    plain(&mut Window::open(home, shell));
    fs::remove_file(home.0.join("asked")).unwrap();

    fs::remove_file(home.kr()).unwrap();
    symlink(kr, home.kr()).unwrap();
    // Fresh, it would still stand for a window that is on its way.
    fs::remove_dir(&folder).unwrap();
    fs::write(lines, was).unwrap();
}

/// Just after the computer has started everything is slow: a `kr` that answers late is waited for,
/// with a word about it. On any other day it isn't, and the session that it still starts ends.
/// `kr` and the lines are as they were afterwards.
fn a_slow_answer(home: &Home, shell: &str) {
    let (lines, was) = up_for(home, shell, 30);
    let (kr, real) = (fs::read_link(home.kr()).unwrap(), fs::canonicalize(home.kr()).unwrap());
    fs::remove_file(home.kr()).unwrap();
    // Nor does a signal end it: by then it may have started the session.
    let wait = "[ \"$1\" = new ] && trap '' TERM && sleep 4";
    let late = format!("{wait}; exec {} \"$@\"", real.display());
    script(&home.kr(), &late);

    // A terminal that can't draw waits for nothing and hears nothing of it.
    for term in ["dumb", ""] {
        let mut command = home.command(shell, shell);
        command.env("TERM", term).arg("-i");
        let mut window = Window::spawn(command);
        window.expect("PS>");
        let said = String::from_utf8_lossy(&window.seen).into_owned();
        assert!(!said.contains("KalaReach"), "{shell} with TERM={term:?}: {said}");
        window.line("exit");
        window.closed();
    }

    let mut window = Window::open(home, shell);
    window.expect("Starting KalaReach ...");
    window.expect("PS>");
    window.line("echo \"in=$KR_SESSION.\"");
    window.expect(&format!("in={}.", home.sessions()[0]));
    window.line("exit");
    window.closed();
    no_session_stays(home, shell);

    fs::write(home.0.join("uptime"), format!("{DAYS}.00 1.00\n")).unwrap();
    let mut window = Window::open(home, shell);
    window.expect(DID_NOT);
    plain(&mut window);
    std::thread::sleep(Duration::from_secs(3));
    no_session_stays(home, shell);

    fs::write(&lines, was).unwrap();
    fs::remove_file(home.kr()).unwrap();
    symlink(kr, home.kr()).unwrap();
}

#[test]
fn a_new_window_joins_or_keeps_its_prompt() {
    for shell in ["/bin/bash", "/usr/bin/zsh"] {
        if Path::new(shell).exists() {
            check(shell);
        }
    }
}

/// fish says only in its arguments that it was given a script, which runs where it was started.
#[test]
fn fish_runs_a_script_in_no_session() {
    let shell = "/usr/bin/fish";
    if !Path::new(shell).exists() {
        return;
    }
    let home = Home::new("fish-script");
    fs::write(home.0.join("job.fish"), "echo \"ran=$KR_SESSION.$argv[1].\"\n").unwrap();
    for options in [&["-i"][..], &["-f", "no-query-term", "-i"]] {
        let args = [options, &["job.fish", "one"]].concat();
        let mut window = Window::with(&home, shell, &args);
        window.expect("ran=.one.");
        assert_eq!(window.closed().code(), Some(0), "{args:?}");
    }
    // What an option takes is no script, and neither is the rest of a path with a space.
    let folder = home.0.join("my tools");
    fs::create_dir(&folder).unwrap();
    std::os::unix::fs::symlink(shell, folder.join("fish")).unwrap();
    let spaced = folder.join("fish");
    for (program, args) in [
        (shell, &["-f", "no-query-term"][..]),
        (shell, &["-l", "-i"]),
        (spaced.to_str().unwrap(), &["-l"]),
    ] {
        let mut window = Window::with(&home, program, args);
        window.line("[ -n \"$KR_SESSION\" ] && echo opt$(math 6 x 7); exit");
        window.expect("opt42");
        assert_eq!(window.closed().code(), Some(0), "{program} {args:?}");
    }
}

#[test]
fn fish_gives_no_pushary_and_keeps_its_prompt_without_kr() {
    let shell = "/usr/bin/fish";
    if !Path::new(shell).exists() {
        return;
    }
    let home = Home::new(shell);
    a_window_for_a_phone(&home, shell);
    let mut window = Window::open(&home, shell);
    window.expect("PS> ");
    window.line("echo in=$KR_SESSION.");
    window.expect(&format!("in={}.", home.sessions()[0]));
    no_pushary_by_path(&home, &mut window, shell);
    window.line("exit");
    window.closed();
    without_kr(&home, shell);
    a_slow_answer(&home, shell);
    some_windows_are_left_alone(&home, shell);
}

/// Files as an NFSv4 drive has them. An exclusive lock goes only on one opened for writing and a
/// shared one only on one opened for reading, and what still runs can't be removed: the system gives
/// it a name that starts with ".nfs". Folders are locked on this computer alone.
const NFS4: &str = r#"
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>
int flock(int file, int how) {
    struct stat what;
    int mode = fcntl(file, F_GETFL) & O_ACCMODE;
    int refused = (how & LOCK_EX) && mode == O_RDONLY || (how & LOCK_SH) && mode == O_WRONLY;
    if (refused && fstat(file, &what) == 0 && S_ISREG(what.st_mode)) {
        errno = EBADF;
        return -1;
    }
    return syscall(SYS_flock, file, how);
}
int unlinkat(int folder, const char *path, int flags) {
    const char *name = strrchr(path, '/');
    if (strncmp(name ? name + 1 : path, ".nfs", 4) == 0) {
        errno = EBUSY;
        return -1;
    }
    return syscall(SYS_unlinkat, folder, path, flags);
}
"#;

#[test]
fn kr_stops_and_goes_on_a_network_drive_too() {
    let home = Home::new("/bin/bash");
    let (source, library) = (home.0.join("nfs4.c"), home.0.join("nfs4.so"));
    fs::write(&source, NFS4).unwrap();
    let mut cc = Command::new("cc");
    cc.args(["-w", "-shared", "-fPIC", "-o"]).arg(&library).arg(&source);
    assert!(cc.status().unwrap().success());
    let kr = |args: &[&str]| {
        let mut kr = home.command(env!("CARGO_BIN_EXE_kr"), "/bin/bash");
        let ran = kr.args(args).env("LD_PRELOAD", &library).output().unwrap();
        let words = String::from_utf8_lossy(&ran.stdout) + String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{args:?}: {words}");
        words.into_owned()
    };
    assert!(kr(&["stop"]).contains("KalaReach is off"));
    assert!(kr(&["start"]).contains("KalaReach is on"));

    // What a terminal that is still open runs.
    let used = home.0.join(".kalareach/versions/before");
    fs::create_dir_all(&used).unwrap();
    fs::write(used.join(".nfs0001"), "").unwrap();
    let words = kr(&["uninstall", "--yes"]);
    assert!(words.contains("Once your terminals are closed, delete"), "{words}");
    let names = |folder: &Path| -> Vec<String> {
        let names = fs::read_dir(folder).unwrap().flatten();
        names.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect()
    };
    assert_eq!(names(&home.0.join(".kalareach")), ["versions"]);
    assert_eq!(names(&home.0.join(".kalareach/versions")), ["before"]);
}

/// Also out of a file that the shell read only at the time of the setup, and with the folders that
/// were made for the lines.
#[test]
fn uninstall_leaves_the_start_files_as_they_were() {
    let home = Home::new("/bin/bash");
    let kr = |args: &[&str]| {
        let ran = home.command(env!("CARGO_BIN_EXE_kr"), "/bin/bash").args(args).output().unwrap();
        assert!(ran.status.success(), "{args:?}: {}", String::from_utf8_lossy(&ran.stdout));
    };
    let read = |name: &str| fs::read_to_string(home.0.join(name)).unwrap_or_default();
    let has = |name: &str| read(name).contains("# >>> KalaReach:");
    assert!(has(".bashrc") && has(".zshrc") && has(".config/fish/conf.d/kalareach.fish"));

    // Not exported, so only zsh can say it.
    fs::write(home.0.join(".zshenv"), "ZDOTDIR=$HOME/zsh\necho hello\n").unwrap();
    fs::create_dir(home.0.join("zsh")).unwrap();
    fs::write(home.0.join("zsh/.zshrc"), "PROMPT='% '\n").unwrap();
    kr(&["setup"]);
    assert!(has("zsh/.zshrc"));
    fs::remove_file(home.0.join(".zshenv")).unwrap();

    kr(&["uninstall", "--yes"]);
    let key = "export PUSHARY_API_KEY=not-a-key\n";
    assert_eq!(read("zsh/.zshrc"), "PROMPT='% '\n");
    assert_eq!(read(".zshrc"), format!("PROMPT='PS> '\n{key}"));
    assert_eq!(read(".bashrc"), format!("PS1='PS> '\n{key}"));
    assert!(home.0.join(".config/fish/config.fish").exists());
    assert!(!home.0.join(".config/fish/conf.d").exists());
}
