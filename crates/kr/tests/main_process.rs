// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr main` with real holders and shells: sessions start and end, survive the main process being
//! killed, leave with their window, and come back after a restart of the computer.

#![cfg(unix)]

mod port;

use kr_hold::{Conn, From, Start};
use kr_wire::TermSize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

const KR: &str = env!("CARGO_BIN_EXE_kr");

/// A `KR_HOME` of its own. Its sessions end with it.
struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Home {
        // With a number, or two tests that chose the same name would share it. Short, because a socket
        // path has about 100 characters at most.
        static HOMES: AtomicU32 = AtomicU32::new(0);
        let number = HOMES.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!("/tmp/krt-{}-{number}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("work")).unwrap();
        Home(std::fs::canonicalize(path).unwrap())
    }

    fn work(&self) -> String {
        self.0.join("work").to_string_lossy().into_owned()
    }

    fn kr(&self, args: &[&str]) -> Command {
        let mut command = Command::new(KR);
        command.args(args).env("KR_HOME", &self.0).env("SHELL", "/bin/sh").env("ENV", "/dev/null");
        // `kr new` leaves a terminal alone that can't draw, as the one of a check that runs over ssh,
        // and one in tmux or an editor.
        command.env("TERM", "xterm").env_remove("TMUX").env_remove("TERM_PROGRAM");
        command.env_remove("KR_SESSION").env_remove("KR_TTY");
        command
    }

    fn socket(&self, session: &str) -> PathBuf {
        self.0.join("run/s").join(session)
    }

    fn holder(&self, session: &str) -> Conn {
        Conn::connect(&self.socket(session), "test", false).unwrap()
    }

    /// What a window at the desk is to the holder, for as long as it is kept.
    fn holder_as_window(&self, session: &str) -> Conn {
        let mut conn = Conn::connect(&self.socket(session), "test", true).unwrap();
        conn.attach(From::Now).unwrap();
        conn
    }

    fn type_into(&self, session: &str, text: &str) {
        self.holder(session).sender().unwrap().input(0, text.as_bytes()).unwrap();
    }

    /// As after a restart of the computer, with the main process gone: so are the holders, and the
    /// list is from another start.
    fn restarts(&self, boot: &str) {
        for socket in std::fs::read_dir(self.0.join("run/s")).unwrap().flatten() {
            // One whose place a window took may be going by itself.
            if let Ok(mut holder) = Conn::connect(&socket.path(), "test", false) {
                let _ = holder.close();
            }
            until("the holder is gone", || !socket.path().exists());
        }
        let mut list = self.list();
        list["boot"] = json!(boot);
        std::fs::write(self.0.join("sessions.json"), list.to_string()).unwrap();
    }

    fn list(&self) -> Value {
        let json = std::fs::read(self.0.join("sessions.json")).unwrap_or_default();
        serde_json::from_slice(&json).unwrap_or(Value::Null)
    }

    /// A holder such as a window at the desk starts, but with no window on it.
    fn window_session(&self, id: &str) {
        let env = vec![("PATH".into(), "/usr/bin:/bin".into())];
        let mut start = Start::new(id, self.socket(id), "/bin/sh".into(), self.work().into(), env);
        start.from_window = true;
        start.size = TermSize { cols: 80, rows: 24 };
        // What `/bin/sh` runs as: on a Mac it is bash.
        start.shells = ["sh", "bash", "dash"].map(String::from).to_vec();
        let mut holder =
            self.kr(&["hold"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        holder.stdin.take().unwrap().write_all(&serde_json::to_vec(&start).unwrap()).unwrap();
        let mut said = String::new();
        holder.stdout.take().unwrap().read_to_string(&mut said).unwrap();
        holder.wait().unwrap();
        assert_eq!(said.trim(), "ok");
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for socket in std::fs::read_dir(self.0.join("run/s")).into_iter().flatten().flatten() {
            if let Ok(mut holder) = Conn::connect(&socket.path(), "test", false) {
                let _ = holder.close();
            }
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A running `kr main`, killed without a word when dropped.
struct Main(Child);

impl Main {
    fn start(home: &Home) -> Main {
        Main::run(home, home.kr(&["main"]))
    }

    fn run(home: &Home, mut command: Command) -> Main {
        let child = command.stdin(Stdio::null()).spawn().unwrap();
        let main = Main(child);
        until("the main process answers", || UnixStream::connect(home.0.join("run/main")).is_ok());
        main
    }
}

impl Main {
    /// Ends it as an update or a log-out does: it is asked, and saves what it knows.
    fn stop(mut self) {
        let asked = Command::new("kill").arg(self.0.id().to_string()).status().unwrap();
        assert!(asked.success());
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for Main {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Socket(UnixStream);

impl Socket {
    fn open(home: &Home) -> Socket {
        let stream = UnixStream::connect(home.0.join("run/main")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut socket = Socket(stream);
        assert_eq!(socket.hear()["from"], "hello");
        socket
    }

    fn hear(&mut self) -> Value {
        let mut len = [0; 4];
        self.0.read_exact(&mut len).unwrap();
        let mut json = vec![0; u32::from_be_bytes(len) as usize];
        self.0.read_exact(&mut json).unwrap();
        serde_json::from_slice(&json).unwrap()
    }

    fn ask(&mut self, to: Value) -> Value {
        self.0.write_all(&kr_wire::frame(&to)).unwrap();
        self.hear()
    }
}

fn status(home: &Home) -> Vec<Value> {
    let answer = Socket::open(home).ask(json!({ "to": "status" }));
    answer["status"]["sessions"].as_array().unwrap().clone()
}

fn call(home: &Home, call: Value, key: Option<&str>) -> Value {
    Socket::open(home).ask(json!({ "to": "call", "call": call, "key": key }))["got"].clone()
}

fn start(home: &Home, key: &str) -> String {
    let start = json!({ "do": "start", "folder": home.work(), "window": false });
    let got = call(home, start, Some(key));
    assert_eq!(got["got"], "started", "{got}");
    got["session"].as_str().unwrap().to_owned()
}

/// Somebody runs a command in it from a phone.
fn use_it(home: &Home, id: &str) {
    let front =
        status(home).iter().find(|one| one["session"]["id"] == id).unwrap()["session"]["front"]
            .clone();
    call(home, json!({ "do": "say", "session": id, "front": front, "text": "true" }), None);
}

/// Every session on the list has been used.
fn all_used(home: &Home, count: usize) -> bool {
    let list = home.list();
    let sessions = list["sessions"].as_array().map_or(&[][..], Vec::as_slice);
    sessions.len() == count && sessions.iter().all(|one| one["untouched"] == false)
}

#[track_caller]
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "waited too long until {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_session_outlives_the_main_process() {
    let home = Home::new("outlive");
    let main = Main::start(&home);
    let id = start(&home, "one");
    assert_eq!(start(&home, "one"), id, "a repeated request gives the same session");
    assert_eq!(status(&home).len(), 1);

    home.type_into(&id, "sleep 4 && echo slept\r");
    until("the command is seen", || status(&home)[0]["session"]["title"] == "sleep");
    let before = status(&home)[0].clone();
    assert_eq!(before["session"]["state"]["is"], "working");
    assert_eq!(before["session"]["folder"], home.work());
    // What it knows is saved with the session in a moment.
    std::thread::sleep(Duration::from_millis(300));

    drop(main);
    let _main = Main::start(&home);
    until("the program is found again", || {
        status(&home).first().is_some_and(|listed| listed["session"]["title"] == "sleep")
    });
    let after = status(&home)[0].clone();
    assert_eq!(after["number"], before["number"]);
    assert_eq!(after["session"]["id"], id);
    assert_eq!(after["session"]["front"], before["session"]["front"], "the same program");
    assert_eq!(after["session"]["state"], before["session"]["state"]);
    until("the command ends", || status(&home)[0]["session"]["state"]["is"] == "idle");

    assert_eq!(call(&home, json!({ "do": "close", "session": id }), None)["got"], "done");
    until("the session is gone", || status(&home).is_empty());
    until("the list says so", || home.list()["sessions"] == json!([]));
    assert_eq!(start(&home, "one"), id, "the same request after the end is the same answer");
    assert!(status(&home).is_empty());
}

#[test]
fn a_stuck_holder_keeps_nothing_else_waiting() {
    let home = Home::new("stuck");
    let main = Main::start(&home);
    let ids = [start(&home, "stuck"), start(&home, "fine")];
    until("both are listed", || home.list()["sessions"].as_array().map_or(0, Vec::len) == 2);
    drop(main);
    let holder = home.holder(&ids[0]).info().unwrap().holder.to_string();
    let signal = |name: &str| {
        assert!(Command::new("kill").args([name, &holder]).status().unwrap().success())
    };
    signal("-STOP");

    let _main = Main::start(&home);
    let began = Instant::now();
    let soon = Duration::from_secs(16);
    while status(&home).iter().all(|listed| listed["session"]["id"] != ids[1]) {
        assert!(began.elapsed() < soon, "the other session didn't come");
        std::thread::sleep(Duration::from_millis(100));
    }
    // The start gives the stuck one its time, and `kr status` doesn't give it that a second time.
    assert!(began.elapsed() < soon, "{:?}", began.elapsed());
    signal("-CONT");
    until("the stuck one is back too", || status(&home).len() == 2);
}

#[test]
fn output_that_the_holder_dropped_is_skipped() {
    let home = Home::new("gap");
    let main = Main::start(&home);
    let id = start(&home, "gap");
    until("it is listed", || home.list()["sessions"].as_array().map_or(0, Vec::len) == 1);
    // Long enough for the session to leave with its holder where it was.
    std::thread::sleep(Duration::from_secs(3));
    drop(main);
    // More than a holder keeps.
    home.type_into(&id, "head -c 6000000 /dev/zero | tr '\\0' x\r");
    let next = || home.holder(&id).info().unwrap().next;
    until("it has printed", || next() > 6_000_000);
    std::thread::sleep(Duration::from_millis(500));

    let _main = Main::start(&home);
    until("the picture is where the output is", || {
        let head = Socket::open(&home).ask(json!({ "to": "snapshot", "session": id }));
        head["offset"].as_u64() == Some(next())
    });
    let older = json!({ "do": "older", "session": id, "before": 1u64 << 62, "limit": 50 });
    let items = call(&home, older, None).to_string();
    assert!(items.contains("Some of what happened while KalaReach restarted"), "{items}");
}

/// A main process that opens windows in a terminal app of our own, which only notes which session
/// it was asked to show. What it gives back waits for that note.
#[cfg(target_os = "linux")]
fn main_with_windows(home: &Home) -> (Main, impl Fn() -> String) {
    use std::os::unix::fs::PermissionsExt;
    let (apps, asked) = (home.0.join("apps"), home.0.join("asked"));
    std::fs::create_dir(&apps).unwrap();
    let app = apps.join("xterm");
    std::fs::write(&app, format!("#!/bin/sh\necho \"$4\" > '{}'\n", asked.display())).unwrap();
    std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(home.0.join("terminal"), "xterm").unwrap();
    let path = format!("{}:{}", apps.display(), std::env::var("PATH").unwrap_or_default());
    let mut main = home.kr(&["main"]);
    main.env("HOME", &home.0).env("DISPLAY", ":99").env("PATH", path).env("OF_MAIN", "1");
    let main = Main::run(home, main);
    let asked = move || {
        let read = || std::fs::read_to_string(&asked).unwrap_or_default();
        until("the terminal app is asked", || read().ends_with('\n'));
        read().trim().to_owned()
    };
    (main, asked)
}

/// What a phone sends to start a session with a window.
#[cfg(target_os = "linux")]
fn start_with_window(home: &Home) -> Value {
    let start = json!({ "do": "start", "folder": home.work(), "window": true });
    call(home, start, Some("window"))
}

/// The window that the main process opens for a phone only shows the session. The main process
/// starts it, so that macOS takes what runs in it for `kr`, and it has what that window's terminal
/// says about itself. Its shell is the account's, which the window's SHELL needn't be. It ends like
/// any session whose window was closed.
#[cfg(target_os = "linux")]
#[test]
fn the_main_process_starts_the_session_of_a_window_that_it_opens() {
    let home = Home::new("opened");
    // Without a start file zsh asks a new person what to put in one.
    std::fs::write(home.0.join(".zshrc"), "").unwrap();
    let shell = kr_hold::user().unwrap().shell;
    let other = if shell.ends_with("sh") { "/bin/bash" } else { "/bin/sh" };
    let (_main, asked) = main_with_windows(&home);
    let (id, mut window) = std::thread::scope(|threads| {
        let started = threads.spawn(|| start_with_window(&home));
        let id = asked();
        let window = Command::new("script")
            .args(["-qfc", &format!("exec '{KR}' window {id}"), "/dev/null"])
            .envs([("KR_HOME", &home.0), ("HOME", &home.0)])
            .envs([("SHELL", other), ("ENV", "/dev/null"), ("OF_WINDOW", "1")])
            .env_remove("KR_SESSION")
            .env_remove("KR_TTY")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let got = started.join().unwrap();
        assert_eq!(got["got"], "started", "{got}");
        assert_eq!(got["session"], id);
        (id, window)
    });

    // Typed in the window: what the shell has, and what its holder got from whoever started it.
    let report = home.0.join("report");
    let typed = window.stdin.as_mut().unwrap();
    // Plain sh that was typed into stays unless it says where its prompt is, which this one does.
    let line = format!(
        "PS1=\"$(printf '\\033]133;A;aid={id}\\007')$ \"; \
         {{ echo \"$0,$SHELL\"; echo \"$OF_WINDOW,$OF_MAIN\"; tr '\\0' '\\n' </proc/$PPID/environ | grep ^OF_; \
         echo end; }} > '{}'\r",
        report.display()
    );
    typed.write_all(line.as_bytes()).unwrap();
    let read = || std::fs::read_to_string(&report).unwrap_or_default();
    until("the shell answers", || read().ends_with("end\n"));
    let (name, shell) = (shell.file_name().unwrap().display(), shell.display());
    assert_eq!(read(), format!("-{name},{shell}\n1,\nOF_MAIN=1\nend\n"));

    // Longer than the holder waits for a window that is on its way: this one is there.
    std::thread::sleep(Duration::from_secs(6));
    let sessions = status(&home);
    assert_eq!(sessions[0]["session"]["id"], id);
    assert_eq!(sessions[0]["session"]["window"], true, "{sessions:?}");

    window.kill().unwrap();
    window.wait().unwrap();
    let closed = Instant::now();
    while !status(&home).is_empty() {
        assert!(closed.elapsed() < Duration::from_secs(60), "the session stayed without a window");
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The session starts at the size that the window says, and only for the window that asks first.
#[cfg(target_os = "linux")]
#[test]
fn a_window_that_asks_gets_its_session_once_and_at_its_size() {
    let home = Home::new("asks");
    let (_main, asked) = main_with_windows(&home);
    std::thread::scope(|threads| {
        let started = threads.spawn(|| start_with_window(&home));
        let id = asked();
        let env = vec![("PATH".into(), "/usr/bin:/bin".into())];
        let mut start =
            Start::new(&id, home.socket(&id), "/bin/sh".into(), home.work().into(), env);
        start.size = TermSize { cols: 93, rows: 21 };
        let window = json!({ "to": "window", "start": start });
        assert_eq!(Socket::open(&home).ask(window.clone())["from"], "done");
        assert_eq!(started.join().unwrap()["got"], "started");
        assert_eq!(home.holder(&id).info().unwrap().size, TermSize { cols: 93, rows: 21 });
        assert_eq!(Socket::open(&home).ask(window)["from"], "nothing");
        assert_eq!(status(&home).len(), 1);
    });
}

/// The phone waits only so long for its answer, so a window that takes longer doesn't hold it up.
/// That window shows the session when it comes, and closing it ends it like any other.
#[cfg(target_os = "linux")]
#[test]
fn a_late_window_holds_nothing_up_and_is_a_window_all_the_same() {
    let home = Home::new("late");
    let (_main, asked) = main_with_windows(&home);
    let before = Instant::now();
    let got = start_with_window(&home);
    assert!(before.elapsed() < Duration::from_secs(12), "{:?}", before.elapsed());
    assert_eq!(got["got"], "started", "{got}");
    let id = asked();
    let mut window = Command::new("script")
        .args(["-qfc", &format!("exec '{KR}' window {id}"), "/dev/null"])
        .envs([("KR_HOME", &home.0), ("HOME", &home.0)])
        .env_remove("KR_SESSION")
        .env_remove("KR_TTY")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    until("the window is seen", || status(&home)[0]["session"]["window"] == true);
    // Past the time after which a window is given up.
    std::thread::sleep(Duration::from_secs(18));
    assert!(!conversation(&home, &id).contains("No window opened"));
    assert_eq!(status(&home).len(), 1);

    window.kill().unwrap();
    window.wait().unwrap();
    let closed = Instant::now();
    while !status(&home).is_empty() {
        assert!(closed.elapsed() < Duration::from_secs(60), "the session stayed without a window");
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_window_that_never_comes_is_said_in_the_conversation() {
    let home = Home::new("never");
    let (_main, _asked) = main_with_windows(&home);
    let got = start_with_window(&home);
    let id = got["session"].as_str().unwrap().to_owned();
    let asked = Instant::now();
    while !conversation(&home, &id).contains("No window opened") {
        assert!(asked.elapsed() < Duration::from_secs(40), "nothing says that no window came");
        std::thread::sleep(Duration::from_millis(500));
    }
    assert_eq!(status(&home).len(), 1);
}

#[cfg(target_os = "linux")]
fn conversation(home: &Home, session: &str) -> String {
    let older = json!({ "do": "older", "session": session, "before": 1u64 << 62, "limit": 50 });
    call(home, older, None).to_string()
}

/// Runs this in a terminal of its own, whose other end the test has.
fn on_a_terminal(mut command: Command) -> (std::fs::File, Child) {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let (mut master, mut slave) = (0, 0);
    let (name, modes, size) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: fills in the two descriptors.
    let opened = unsafe { libc::openpty(&mut master, &mut slave, name, modes, size) };
    assert_eq!(opened, 0);
    // SAFETY: both were just opened, and nothing else owns them.
    let (master, slave) =
        unsafe { (std::fs::File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    command.stdin(slave.try_clone().unwrap()).stdout(slave.try_clone().unwrap()).stderr(slave);
    // SAFETY: both calls are allowed between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        })
    };
    (master, command.spawn().unwrap())
}

/// Asks its terminal for the colour of the ground, and once more after each line.
const ASKS: &str = r#"
import os, termios, tty
line = ""
while line != "end":
    before = termios.tcgetattr(0)
    tty.setraw(0)
    os.write(1, b"\x1b]11;?\x07")
    answer = b""
    while not answer.endswith(b"\x07"):
        answer += os.read(0, 1)
    termios.tcsetattr(0, termios.TCSADRAIN, before)
    with open("heard", "a") as heard:
        heard.write("x")
    line = input()
"#;

/// Terminal on a phone is drawn as the program in front heard that its terminal looks, from us or
/// from a window, or else as the window at the desk is.
#[test]
fn a_session_says_whether_its_terminal_is_dark() {
    let home = Home::new("ground");
    std::fs::write(home.0.join("work/asks.py"), ASKS).unwrap();
    let main = Main::start(&home);
    let id = start(&home, "ground");
    let dark = || status(&home)[0]["session"]["dark"].as_bool();
    let look = |dark: bool| call(&home, json!({ "do": "appearance", "dark": dark }), None);
    let heard = |times: u64| {
        let file = home.0.join("work/heard");
        until("the program has its answer", || {
            std::fs::metadata(&file).is_ok_and(|heard| heard.len() == times)
        });
    };
    look(true);
    assert_eq!(dark(), None, "nobody knows");

    // With no window we answer, by the phone's look. The program keeps to that, whatever the phone
    // looks like later, and so does the next main process.
    home.type_into(&id, "python3 asks.py\r");
    heard(1);
    until("the first program was told", || dark() == Some(true));
    look(false);
    assert_eq!(dark(), Some(true));
    main.stop();
    let _main = Main::start(&home);
    until("it is found again", || status(&home).first().is_some_and(|_| dark() == Some(true)));
    home.type_into(&id, "end\r");
    until("nobody knows again", || dark().is_none());

    // A window says it by its variable, and an answer of its terminal says it better.
    look(false);
    let has_window = || status(&home)[0]["session"]["window"] == true;
    let window = || {
        let mut window = home.kr(&["window", &id]);
        window.env("COLORFGBG", "15;0");
        let (mut terminal, mut window) = on_a_terminal(window);
        let (said, hears) = std::sync::mpsc::channel();
        let mut reads = terminal.try_clone().unwrap();
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(length @ 1..) = reads.read(&mut bytes) {
                let _ = said.send(bytes[..length].to_vec());
            }
        });
        until("the window shows it", has_window);
        let types = move |line: &str, ground: &str| {
            terminal.write_all(line.as_bytes()).unwrap();
            let mut shown = Vec::new();
            until("the terminal is asked", || {
                shown.extend(hears.try_iter().flatten());
                shown.windows(6).any(|part| part == b"\x1b]11;?")
            });
            terminal.write_all(format!("\x1b]11;rgb:{ground}\x07").as_bytes()).unwrap();
        };
        let closes = move || {
            window.kill().unwrap();
            window.wait().unwrap();
        };
        (types, closes)
    };
    let (mut types, mut closes) = window();
    until("the window's variable counts", || dark() == Some(true));
    let front = || status(&home)[0]["session"]["front"].clone();
    let shell = front();
    types("python3 asks.py\r", "ffff/ffff/ffff");
    heard(2);
    until("the program is seen", || front() != shell);
    until("the answer counts", || dark() == Some(false));
    types("\r", "1e1e/1e1e/1e1e");
    heard(3);
    until("the newer answer counts", || dark() == Some(true));

    // The program still believes that when the window is gone, until we tell it something else.
    closes();
    until("the window is gone", || !has_window());
    assert_eq!(dark(), Some(true));
    home.type_into(&id, "\r");
    heard(4);
    until("the program was told", || dark() == Some(false));
    // The next window changes nothing for it before it asks again.
    let (mut types, mut closes) = window();
    assert_eq!(dark(), Some(false));
    types("\r", "1e1e/1e1e/1e1e");
    heard(5);
    until("the second window's answer counts", || dark() == Some(true));
    closes();
    until("the second window is gone", || !has_window());
    assert_eq!(dark(), Some(true));
    home.type_into(&id, "end\r");
    until("nobody knows once more", || dark().is_none());
}

/// A window that finds no main process starts one, with a watcher that starts it again when it dies.
/// The watcher is nobody's child: a window goes on to be a shell when its session can't be shown,
/// and a shell never waits for what it didn't start.
#[cfg(target_os = "linux")]
#[test]
fn a_main_process_that_a_window_starts_is_nobodys_child_and_comes_back() {
    let home = Home::new("adopt");
    let _stopped = Stopped(&home);
    home.window_session("abc234");
    let (terminal, mut window) = on_a_terminal(home.kr(&["window", "abc234"]));
    // What it shows is read, so that it never waits for that.
    std::thread::spawn(move || std::io::copy(&mut &terminal, &mut std::io::sink()));
    until("the main process answers", || UnixStream::connect(home.0.join("run/main")).is_ok());
    let parent = |pid: &str| {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        status.lines().find_map(|line| line.strip_prefix("PPid:")).map(|id| id.trim().to_owned())
    };
    let ours = home.0.to_string_lossy().into_owned();
    let mains = |ends: &[u8]| -> Vec<String> {
        std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|pid| {
                let command = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
                command.ends_with(ends) && String::from_utf8_lossy(&env).contains(&ours)
            })
            .collect()
    };
    let (watchers, watched) = (|| mains(b"\0main\0--watch\0"), || mains(b"\0main\0--watched\0"));
    let (watcher, main) = (watchers(), watched());
    assert_eq!((watcher.len(), main.len()), (1, 1), "{watcher:?} {main:?}");
    let window_is = window.id().to_string();
    assert_ne!(parent(&watcher[0]), Some(window_is));
    window.kill().unwrap();
    window.wait().unwrap();
    // Nobody types anything: the watcher alone brings the next one.
    assert!(Command::new("kill").args(["-9", &main[0]]).status().unwrap().success());
    until("a new main process", || {
        let next = watched();
        next.len() == 1 && next != main && UnixStream::connect(home.0.join("run/main")).is_ok()
    });
    assert_eq!(watchers(), watcher);
    // One that was asked to end stays away, and its watcher goes with it.
    assert!(said(&home, &["stop"]).0);
    until("nothing of it runs", || watchers().is_empty() && watched().is_empty());
}

#[test]
fn a_shell_that_ends_takes_its_session_along() {
    let home = Home::new("ends");
    let _main = Main::start(&home);
    let id = start(&home, "two");
    home.type_into(&id, "exit\r");
    until("the session is gone", || status(&home).is_empty());
    until("the list says so", || home.list()["sessions"] == json!([]));
}

#[test]
fn sessions_come_back_after_a_restart_of_the_computer() {
    let home = Home::new("reboot");
    let main = Main::start(&home);
    let ids = [start(&home, "three"), start(&home, "four")];
    ids.iter().for_each(|id| use_it(&home, id));
    until("both are listed", || all_used(&home, 2));
    drop(main);
    home.restarts("an earlier one");

    let _main = Main::start(&home);
    until("both are back", || status(&home).len() == 2);
    let back = status(&home);
    for (number, listed) in back.iter().enumerate() {
        assert_eq!(listed["number"], number + 1);
        assert_eq!(listed["session"]["folder"], home.work());
        assert!(!ids.contains(&listed["session"]["id"].as_str().unwrap().to_owned()));
        assert_eq!(listed["session"]["window"], false);
    }
    let older = json!({ "do": "older", "session": back[0]["session"]["id"], "before": u64::MAX, "limit": 10 });
    let items = call(&home, older, None);
    let note = items["items"][0]["what"]["text"].as_str().unwrap_or_default();
    assert!(note.starts_with("Started again after"), "{items}");
    until("the list is new", || home.list()["boot"] != "an earlier one");

    // Once per restart.
    drop(_main);
    let second = Main::start(&home);
    until("both are found", || status(&home).len() == 2);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(status(&home).len(), 2);

    // At the next ones, what somebody used comes back, and what nobody did gets two more chances.
    let used = back[0]["session"]["id"].as_str().unwrap();
    call(&home, json!({ "do": "seen", "session": used }), None);
    until("the list notes it", || {
        let list = home.list();
        let entries = list["sessions"].as_array().unwrap();
        entries.iter().filter(|entry| entry["restored"] == true).count() == 1
    });
    let mut main = second;
    for (boot, left) in [("two", 2), ("three", 2), ("four", 1)] {
        drop(main);
        home.restarts(boot);
        main = Main::start(&home);
        until("they are back and written down", || {
            let list = home.list();
            let entries = list["sessions"].as_array().unwrap();
            list["boot"] != boot
                && entries.len() == left
                && entries.iter().all(|one| one["restored"] == true && one["start"] == false)
                && status(&home).len() == left
        });
    }
    assert_eq!(status(&home)[0]["number"], 1, "the one that was used");
    drop(main);
}

/// Where signing out ends the sessions, as on Windows, a new sign-in brings them back as a restart
/// does. What still runs, in another sign-in, goes on: it doesn't start a second time, and its
/// window takes the place of none that comes back. What ended without a new sign-in stays ended,
/// and so does all where nobody knows about sign-ins.
#[test]
fn sessions_come_back_after_a_new_sign_in() {
    let home = Home::new("signin");
    // The sign-ins that last, the one of the main process first.
    let main_in = |sign_ins: &str| {
        let mut main = home.kr(&["main"]);
        main.env("KR_TEST_SIGN_INS", sign_ins);
        Main::run(&home, main)
    };
    let ids = || -> Vec<String> {
        let all = status(&home);
        all.iter().map(|one| one["session"]["id"].as_str().unwrap().to_owned()).collect()
    };
    // Its programs end with the sign-in, and some may run in another one.
    let end = |ended: &[String]| {
        for id in ended {
            home.holder(id).close().unwrap();
            until("the holder is gone", || !home.socket(id).exists());
        }
    };
    let listed_in = |sign_in: &str, count: usize| {
        let list = home.list();
        let there = list["sessions"]
            .as_array()
            .is_some_and(|all| all.len() == count && all.iter().all(|one| one["start"] == false));
        there && list["sign_in"] == sign_in && status(&home).len() == count
    };

    let main = main_in("1");
    let phones = start(&home, "one");
    for (id, there) in [("desk01", 2), ("desk02", 3)] {
        home.window_session(id);
        Socket::open(&home).ask(json!({ "to": "announce", "session": id }));
        until("it is there", || status(&home).len() == there);
    }
    let _window = home.holder_as_window("desk02");
    let first = [phones.as_str(), "desk01", "desk02"].map(String::from);
    first.iter().for_each(|id| use_it(&home, id));
    until("all are listed", || all_used(&home, 3) && listed_in("1", 3));
    let shell = home.holder(&first[2]).info().unwrap().shell;
    drop(main);
    end(&first[..2]);

    let main = main_in("2");
    until("all are there", || listed_in("2", 3));
    std::thread::sleep(Duration::from_secs(1));
    let second = ids();
    for (number, listed) in status(&home).iter().enumerate() {
        assert_eq!(listed["number"], number + 1);
        assert_eq!(listed["session"]["folder"], home.work());
    }
    assert!(second.iter().all(|id| !first[..2].contains(id)), "the two have new ids");
    assert_eq!(second[2], first[2], "the one that runs is the same");
    assert_eq!(home.holder(&second[2]).info().unwrap().shell, shell);
    let older = json!({ "do": "older", "session": second[0], "before": u64::MAX, "limit": 10 });
    let items = call(&home, older, None);
    let note = items["items"][0]["what"]["text"].as_str().unwrap_or_default();
    assert!(note.starts_with("Started again after"), "{items}");
    drop(main);

    // In the same sign-in, in one beside it, and where nobody knows, as over SSH, each time the
    // last one ends while no main process runs.
    let (mut left, mut written) = (second, "2");
    for (sign_ins, now) in [("2", "2"), ("3 2", "3"), ("", "")] {
        assert_eq!(home.list()["sign_in"], written);
        end(&left.split_off(left.len() - 1));
        let main = main_in(sign_ins);
        until("what runs is there", || listed_in(now, left.len()));
        assert_eq!(ids(), left);
        drop(main);
        written = now;
    }
    assert!(left.is_empty());
}

/// A list that an earlier version wrote says nothing about sign-ins.
#[test]
fn a_list_without_a_sign_in_brings_nothing_back() {
    let home = Home::new("nosignin");
    let main = Main::start(&home);
    let id = start(&home, "one");
    use_it(&home, &id);
    until("it is listed", || all_used(&home, 1));
    drop(main);
    let mut list = home.list();
    list.as_object_mut().unwrap().remove("sign_in");
    std::fs::write(home.0.join("sessions.json"), list.to_string()).unwrap();
    home.holder(&id).close().unwrap();
    until("the holder is gone", || !home.socket(&id).exists());

    let mut main = home.kr(&["main"]);
    main.env("KR_TEST_SIGN_INS", "2");
    let _main = Main::run(&home, main);
    until("the list is from this sign-in", || home.list()["sign_in"] == "2");
    assert_eq!(home.list()["sessions"], json!([]));
    assert!(status(&home).is_empty());
}

/// A session comes back after a restart of the computer once somebody has typed into it, at the
/// desk or on a phone, also after more restarts and with a window in its place. One that nobody
/// used is gone, whether a phone looked at it or not. Another main process changes nothing of that.
#[test]
fn what_nobody_ever_used_does_not_come_back_after_a_restart_of_the_computer() {
    let home = Home::new("used");
    let main = Main::start(&home);
    let [_unused, seen, phones] = ["one", "two", "three"].map(|key| start(&home, key));
    for id in ["desk01", "desk02"] {
        home.window_session(id);
        Socket::open(&home).ask(json!({ "to": "announce", "session": id }));
    }
    let window = home.holder_as_window("desk01");
    until("all are there", || status(&home).len() == 5);
    call(&home, json!({ "do": "seen", "session": seen }), None);
    use_it(&home, &phones);
    // The terminal says that it has the focus, and then somebody types.
    home.holder_as_window("desk02").sender().unwrap().input(0, b"\x1b[I").unwrap();
    window.sender().unwrap().input(1, b"true\r").unwrap();
    let untouched = || {
        let list = home.list();
        let sessions = list["sessions"].as_array().unwrap().clone();
        (sessions.len(), sessions.iter().filter(|one| one["untouched"] == true).count())
    };
    until("it is written down who was used", || untouched() == (5, 3));
    let number = |id: &str| {
        let all = status(&home);
        let one = all.iter().find(|one| one["session"]["id"] == id);
        one.map(|one| one["number"].as_u64().unwrap())
    };
    let used = [number(&phones).unwrap(), number("desk01").unwrap()];

    drop(main);
    let main = Main::start(&home);
    until("all are found", || status(&home).len() == 5);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(untouched(), (5, 3));

    drop((main, window));
    home.restarts("two");
    let main = Main::start(&home);
    let back = || {
        let mut numbers: Vec<u64> =
            status(&home).iter().map(|one| one["number"].as_u64().unwrap()).collect();
        numbers.sort_unstable();
        numbers
    };
    until("the used ones are back", || back() == used);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(back(), used);

    // A window that the system opens again stands for the one that had a window, and nobody types
    // in it either.
    home.window_session("again1");
    let window = home.holder_as_window("again1");
    Socket::open(&home).ask(json!({ "to": "announce", "session": "again1" }));
    until("it has its place", || number("again1") == Some(used[1]) && back() == used);
    until("that is written down", || {
        let list = home.list();
        let mut entries = list["sessions"].as_array().unwrap().iter();
        untouched() == (2, 0)
            && entries.any(|one| one["id"] == "again1" && one["number"] == used[1])
    });
    drop((main, window));
    home.restarts("three");
    let _main = Main::start(&home);
    until("both are back once more", || back() == used);
}

/// A holder can be too slow to answer while the main process starts, as on a computer that has run
/// out of memory. The phones don't wait for it, and its session stays in the list, because the
/// computer may restart before it answers. As soon as it does the session is back. One whose holder
/// dies instead goes.
#[test]
fn a_session_that_does_not_answer_at_first_stays_in_the_list() {
    let home = Home::new("silent");
    let main = Main::start(&home);
    let [slow, dead] = ["one", "two"].map(|key| start(&home, key));
    [&slow, &dead].iter().for_each(|id| use_it(&home, id));
    until("both are listed", || all_used(&home, 2));
    drop(main);
    let [to_go_on, to_die] =
        [&slow, &dead].map(|id| home.holder(id).info().unwrap().holder.cast_signed());
    let signal = |holder, signal| {
        // SAFETY: a signal to a process that this test started.
        assert_eq!(unsafe { libc::kill(holder, signal) }, 0);
    };
    [to_go_on, to_die].iter().for_each(|holder| signal(*holder, libc::SIGSTOP));

    let began = Instant::now();
    let _main = Main::start(&home);
    // This is answered once the phones can get in.
    assert_eq!(status(&home).len(), 0);
    assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
    let new = start(&home, "three");
    let listed = || {
        let list = home.list();
        let sessions = list["sessions"].as_array().unwrap();
        let mut ids: Vec<String> =
            sessions.iter().map(|one| one["id"].as_str().unwrap().to_owned()).collect();
        ids.sort_unstable();
        ids
    };
    let sorted = |mut ids: Vec<&String>| {
        ids.sort_unstable();
        ids.into_iter().cloned().collect::<Vec<_>>()
    };
    until("the list is written", || listed().contains(&new));
    assert_eq!(listed(), sorted(vec![&slow, &dead, &new]));
    assert_eq!(status(&home).len(), 1);

    signal(to_go_on, libc::SIGCONT);
    signal(to_die, libc::SIGKILL);
    until("one is back and one is gone", || {
        listed() == sorted(vec![&slow, &new]) && status(&home).len() == 2
    });
}

/// Terminal apps open their windows again after a restart, all at once. Each takes the place of a
/// session that had a window, and none takes one that a phone started without.
#[test]
fn windows_opened_after_a_restart_take_the_places_of_sessions_that_had_one() {
    let announce = |home: &Home, id: &str| {
        Socket::open(home).ask(json!({ "to": "announce", "session": id }));
    };
    // Once with the windows there before the sessions come back, and once after.
    for (name, windows_first) in [("before", true), ("after", false)] {
        let home = Home::new(name);
        let main = Main::start(&home);
        start(&home, name);
        for id in ["desk01", "desk02"] {
            home.window_session(id);
            announce(&home, id);
        }
        until("all are there", || status(&home).len() == 3);
        for one in status(&home) {
            use_it(&home, one["session"]["id"].as_str().unwrap());
        }
        until("all are listed", || all_used(&home, 3));
        let desk: Vec<Value> = status(&home)
            .iter()
            .filter(|listed| listed["session"]["id"].as_str().unwrap().starts_with("desk"))
            .map(|listed| listed["number"].clone())
            .collect();
        drop(main);
        home.restarts("an earlier one");

        let again = ["again1", "again2"];
        let open = |id: &str| {
            home.window_session(id);
            home.holder_as_window(id)
        };
        let mut windows = Vec::new();
        if windows_first {
            windows.extend(again.iter().map(|id| open(id)));
        }
        let _main = Main::start(&home);
        if !windows_first {
            until("all are back", || status(&home).len() == 3);
            windows.extend(again.iter().map(|id| open(id)));
            std::thread::scope(|scope| {
                again.iter().for_each(|id| {
                    scope.spawn(|| announce(&home, id));
                });
            });
        }
        let taken = |listed: &[Value]| {
            let has = |id: &str| {
                listed.iter().any(|one| one["session"]["id"] == id && desk.contains(&one["number"]))
            };
            listed.len() == 3 && again.iter().all(|id| has(id))
        };
        until("the windows have taken their places", || taken(&status(&home)));
        std::thread::sleep(Duration::from_secs(2));
        let now = status(&home);
        assert!(taken(&now), "{now:?}");
        // The one from a phone, which no window stands for, has the number that it had.
        let phones = now.iter().find(|one| !again.iter().any(|id| one["session"]["id"] == *id));
        assert_eq!(phones.unwrap()["number"], 1, "{now:?}");

        // Another window there takes nothing: what is left never had one.
        let _third = open("again3");
        announce(&home, "again3");
        std::thread::sleep(Duration::from_secs(2));
        let now = status(&home);
        assert_eq!(now.len(), 4, "{now:?}");
        let windows = |one: &Value| one["session"]["id"].as_str().unwrap().starts_with("again");
        assert_eq!(now.iter().filter(|one| !windows(one)).count(), 1, "{now:?}");
    }
}

/// The first window that opens after a restart is told which sessions from before still wait for
/// one, but not the one that it takes by itself, and no other window after it. One that is taken
/// by a window that opens at the same time waits no longer.
#[test]
fn the_first_window_after_a_restart_is_told_what_waits() {
    for (name, folder, another) in [("told", "/", false), ("own", "", false), ("two", "/", true)] {
        let home = Home::new(name);
        let folder = if folder.is_empty() { home.work() } else { folder.to_owned() };
        let main = Main::start(&home);
        // One from a phone, which never had a window, and two that did.
        let phones = start(&home, name);
        for id in ["desk01", "desk02"] {
            home.window_session(id);
            Socket::open(&home).ask(json!({ "to": "announce", "session": id }));
        }
        until("all are there", || status(&home).len() == 3);
        for one in status(&home) {
            use_it(&home, one["session"]["id"].as_str().unwrap());
        }
        until("all are listed", || all_used(&home, 3));
        let desk: Vec<u64> = status(&home)
            .iter()
            .filter(|one| one["session"]["id"] != phones.as_str())
            .filter_map(|one| one["number"].as_u64())
            .collect();
        drop(main);
        home.restarts("an earlier one");

        let main = Main::start(&home);
        until("all are back", || status(&home).len() == 3);
        let ask = || {
            Socket::open(&home).ask(json!({ "to": "waiting", "folder": folder }))["numbers"].clone()
        };
        // In the folder of one of them, the window takes that one.
        let mut _window = None;
        let said = std::thread::scope(|scope| {
            let asked = scope.spawn(ask);
            if another {
                std::thread::sleep(Duration::from_millis(500));
                assert_eq!(ask(), json!([]), "{name}: only the first says it");
                home.window_session("desk03");
                Socket::open(&home).ask(json!({ "to": "announce", "session": "desk03" }));
                _window = Some(home.holder_as_window("desk03"));
            }
            asked.join().unwrap()
        });
        if folder == home.work() || another {
            let numbers = said.as_array().unwrap();
            assert_eq!(numbers.len(), 1, "{said}");
            assert!(desk.contains(&numbers[0].as_u64().unwrap()), "{said}");
        } else {
            assert_eq!(said, json!(desk), "{name}");
        }
        assert_eq!(ask(), json!([]), "{name}: once");
        until("that is written down", || home.list()["told"] == true);
        drop(main);
        let _main = Main::start(&home);
        until("they are found again", || status(&home).len() == 3);
        assert_eq!(ask(), json!([]), "{name}: once, also for a new main process");
    }
}

/// Ten terminals that are opened again all at once while the main process isn't up, as after a
/// restart of a slow computer. Five windows open right away, one more that is closed at once, two
/// only seconds later, as with a slow start file, and the lines of two have stopped waiting for
/// their sessions, which no window then opens. KalaReach updates itself before the slow two are
/// there. Each terminal that wasn't closed is still there.
#[test]
fn a_restart_that_reopens_ten_windows_at_once_loses_no_terminal() {
    let home = Home::new("ten");
    let main = Main::start(&home);
    let before: Vec<String> = (0..10).map(|n| format!("desk{n:02}")).collect();
    for id in &before {
        home.window_session(id);
        Socket::open(&home).ask(json!({ "to": "announce", "session": id }));
    }
    until("all are there", || status(&home).len() == 10);
    before.iter().for_each(|id| use_it(&home, id));
    until("all are listed", || all_used(&home, 10));
    let numbers: Vec<Value> = status(&home).iter().map(|one| one["number"].clone()).collect();
    drop(main);
    home.restarts("an earlier one");

    let ids: Vec<String> = (0..10).map(|n| format!("new{n:02}")).collect();
    ids.iter().for_each(|id| home.window_session(id));
    let _at_once: Vec<Conn> = ids[..5].iter().map(|id| home.holder_as_window(id)).collect();
    drop(home.holder_as_window(&ids[5]));
    let main = Main::start(&home);
    std::thread::sleep(Duration::from_secs(2));
    main.stop();
    let _main = Main::start(&home);
    std::thread::sleep(Duration::from_secs(2));
    let _late: Vec<Conn> = ids[6..8].iter().map(|id| home.holder_as_window(id)).collect();

    let listed = |now: &[Value], id: &str| now.iter().any(|one| one["session"]["id"] == id);
    // Nine are left: the one whose window was closed ends some half a minute after that, and the
    // two that no window ever opened after a minute.
    let start = Instant::now();
    loop {
        let now = status(&home);
        if now.len() == 9 && [5, 8, 9].iter().all(|n| !listed(&now, &ids[*n])) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(90), "{now:?}");
        std::thread::sleep(Duration::from_millis(500));
    }
    let now = status(&home);
    assert!([0, 1, 2, 3, 4, 6, 7].iter().all(|n| listed(&now, &ids[*n])), "{now:?}");
    // Under the numbers that they had, each once.
    let mut held: Vec<u64> = now.iter().map(|one| one["number"].as_u64().unwrap()).collect();
    held.sort_unstable();
    held.dedup();
    assert_eq!(held.len(), 9, "{now:?}");
    assert!(held.iter().all(|number| numbers.contains(&json!(number))), "{now:?}");
}

/// Somebody deleted the folder of the installed version, which was to take over. The one that runs
/// goes on, and doesn't start itself again and again.
#[test]
fn a_main_process_goes_on_where_the_installed_version_is_gone() {
    let home = Home::new("gone");
    let kr = home.0.join("versions").join(env!("CARGO_PKG_VERSION")).join("kr");
    std::fs::create_dir_all(kr.parent().unwrap()).unwrap();
    copy_kr(kr.parent().unwrap());
    std::fs::create_dir(home.0.join("bin")).unwrap();
    std::os::unix::fs::symlink("../versions/9.9.9/kr", home.0.join("bin/kr")).unwrap();
    let log = home.0.join("kr.log");
    let mut command = Command::new(&kr);
    command.arg("main").envs([("KR_HOME", &home.0), ("HOME", &home.0)]).env("SHELL", "/bin/sh");
    command.stderr(std::fs::File::create(&log).unwrap());
    let _main = Main::run(&home, command);

    let session = start(&home, "one");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(status(&home)[0]["session"]["id"], session.as_str());
    let said = std::fs::read_to_string(&log).unwrap();
    assert_eq!(said.matches(" runs\n").count(), 1, "{said}");
}

/// By another process, so that none that a test beside this one starts at that moment holds the new
/// file open for writing: a program can't be started then.
fn copy_kr(folder: &Path) {
    assert!(Command::new("cp").arg(KR).arg(folder.join("kr")).status().unwrap().success());
}

fn signal(process: i32, signal: i32) {
    // SAFETY: only for a process that the test started.
    assert_eq!(unsafe { libc::kill(process, signal) }, 0);
}

/// Three used sessions of an installed `kr`. The holder of the first one hangs, so that whatever
/// waits for it takes as long as it may.
struct Three {
    home: Home,
    ids: [String; 3],
    hangs: i32,
    /// The shells of the other two.
    shells: [i32; 2],
}

impl Three {
    fn open(name: &str) -> (Three, Main) {
        let home = Home::new(name);
        let version = home.0.join("versions").join(env!("CARGO_PKG_VERSION"));
        std::fs::create_dir_all(&version).unwrap();
        copy_kr(&version);
        std::fs::create_dir(home.0.join("bin")).unwrap();
        std::os::unix::fs::symlink(version.join("kr"), home.0.join("bin/kr")).unwrap();
        let main = Three::main(&home);
        let ids = ["one", "two", "three"].map(|key| start(&home, key));
        ids.iter().for_each(|id| use_it(&home, id));
        until("all are listed", || all_used(&home, 3));
        let info = |id: &String| home.holder(id).info().unwrap();
        let hangs = info(&ids[0]).holder.cast_signed();
        let shells = [&ids[1], &ids[2]].map(|id| info(id).shell.cast_signed());
        signal(hangs, libc::SIGSTOP);
        // On a busy computer it goes on for a while after the signal.
        until("it hangs", || {
            let state = Command::new("ps").args(["-o", "stat=", "-p", &hangs.to_string()]).output();
            state.unwrap().stdout.starts_with(b"T")
        });
        (Three { home, ids, hangs, shells }, main)
    }

    fn main(home: &Home) -> Main {
        let mut command = Command::new(home.0.join("bin/kr").canonicalize().unwrap());
        command.arg("main").envs([("KR_HOME", &home.0), ("HOME", &home.0)]);
        command.env("SHELL", "/bin/sh").env("ENV", "/dev/null");
        Main::run(home, command)
    }

    /// Installs a version that notes that it runs, and waits until the old one saves its sessions.
    fn update(&self, main: &Main) {
        use std::os::unix::fs::PermissionsExt;
        let new = self.home.0.join("versions/9.9.9/kr");
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        let script = format!("#!/bin/sh\n: > '{}'\nexec '{KR}' \"$@\"\n", self.noted().display());
        std::fs::write(&new, script).unwrap();
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
        let next = self.home.0.join("bin/next");
        std::os::unix::fs::symlink(&new, &next).unwrap();
        std::fs::rename(next, self.home.0.join("bin/kr")).unwrap();
        signal(main.0.id().cast_signed(), libc::SIGHUP);
        std::thread::sleep(Duration::from_secs(1));
        assert!(!self.noted().exists(), "it doesn't wait for the one that hangs");
    }

    /// There once the new version has started.
    fn noted(&self) -> PathBuf {
        self.home.0.join("new")
    }

    /// The computer shuts down: the sessions end, and the main process is asked to. It ends within
    /// this time, and all three are on the list still.
    fn shuts_down(&self, mut main: Main, within: Duration, hangs_no_more: bool) {
        self.shells.iter().for_each(|shell| signal(*shell, libc::SIGKILL));
        std::thread::sleep(Duration::from_millis(300));
        let asked = Instant::now();
        let process = main.0.id().cast_signed();
        if hangs_no_more {
            // It hears of both at once.
            signal(process, libc::SIGSTOP);
            signal(self.hangs, libc::SIGCONT);
            std::thread::sleep(Duration::from_millis(300));
        }
        signal(process, libc::SIGTERM);
        signal(process, libc::SIGCONT);
        let ended = loop {
            if let Some(ended) = main.0.try_wait().unwrap() {
                break ended;
            }
            assert!(asked.elapsed() < within, "it goes on, and has {}", self.home.list());
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(ended.success());
        // One that was started after all would write by now.
        std::thread::sleep(Duration::from_secs(2));
        assert!(!self.noted().exists(), "the new version was started");
        let list = self.home.list();
        let listed = |id: &String| {
            list["sessions"].as_array().unwrap().iter().any(|one| one["id"] == id.as_str())
        };
        assert!(self.ids.iter().all(listed), "{list}");
        assert!(all_used(&self.home, 3), "{list}");
        signal(self.hangs, libc::SIGCONT);
    }
}

/// The word to end comes while the old version saves its sessions for the new one, which takes a
/// while where a holder hangs.
#[test]
fn a_shutdown_in_the_middle_of_an_update_loses_no_session() {
    let (three, main) = Three::open("midway");
    three.update(&main);
    three.shuts_down(main, Duration::from_secs(12), false);
}

/// The word to end comes just before the new version takes over, and the computer is so busy with
/// its shutdown that `update.json` can't be written for some seconds.
#[test]
fn a_shutdown_at_the_end_of_an_update_loses_no_session() {
    let (three, main) = Three::open("handover");
    three.update(&main);
    let busy = std::fs::File::open(three.home.0.join("state.lock")).unwrap();
    busy.lock().unwrap();
    let busy = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        drop(busy);
    });
    three.shuts_down(main, Duration::from_secs(6), true);
    busy.join().unwrap();
}

/// The word to end comes while a main process still looks for its sessions, by a shutdown or by
/// `kr stop`.
#[test]
fn a_shutdown_while_the_main_process_starts_loses_no_session() {
    // Each has a folder of its own, because sessions of the first may still be ending in theirs.
    for (name, off) in [("early", false), ("early-off", true)] {
        let (three, main) = Three::open(name);
        drop(main);
        let main = Three::main(&three.home);
        // The others are found at once, and it waits for the one that hangs.
        std::thread::sleep(Duration::from_secs(1));
        if off {
            std::fs::write(three.home.0.join("off"), "").unwrap();
        }
        three.shuts_down(main, Duration::from_secs(5), false);
    }
}

/// A computer that shuts down ends the sessions before the main process hears of it. That is so too
/// where the list changed just before, as by a window that somebody opened to type the command.
#[test]
fn sessions_that_end_right_after_a_change_stay_on_the_list_for_a_while() {
    let (three, _main) = Three::open("changed");
    // What changed before is on the disk.
    std::thread::sleep(Duration::from_secs(2));
    start(&three.home, "four");
    std::thread::sleep(Duration::from_millis(500));
    let end = Instant::now();
    three.shells.iter().for_each(|shell| signal(*shell, libc::SIGKILL));
    std::thread::sleep(Duration::from_millis(700));
    let list = three.home.list();
    let listed = |id: &String| {
        list["sessions"].as_array().unwrap().iter().any(|one| one["id"] == id.as_str())
    };
    // A busy computer may be slower than that, and then there is nothing to see.
    let late = end.elapsed() > Duration::from_millis(900);
    assert!(late || three.ids.iter().all(listed), "{list}");
    until("those that ended are off the list", || {
        let list = three.home.list();
        let list = list["sessions"].as_array().unwrap().clone();
        list.len() == 2
            && list.iter().all(|one| three.ids[1..].iter().all(|id| one["id"] != id.as_str()))
    });
    signal(three.hangs, libc::SIGCONT);
}

/// Without a shutdown, a session that is closed while the old version saves the others stays closed.
#[test]
fn a_session_closed_in_the_middle_of_an_update_stays_closed() {
    let (three, main) = Three::open("closed");
    three.update(&main);
    let [hangs, closed, stays] = &three.ids;
    let got = call(&three.home, json!({ "do": "close", "session": closed }), None);
    assert_eq!(got["got"], "done");
    until("the new version runs", || three.noted().exists());
    signal(three.hangs, libc::SIGCONT);
    let left = BTreeSet::from([hangs, stays].map(|id| json!(id).to_string()));
    let open = || -> BTreeSet<String> {
        // The new one doesn't answer from its first moment on.
        if UnixStream::connect(three.home.0.join("run/main")).is_err() {
            return BTreeSet::new();
        }
        status(&three.home).iter().map(|one| one["session"]["id"].to_string()).collect()
    };
    until("the other two are open", || open() == left);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(open(), left);
    let list = three.home.list();
    let listed = list["sessions"].as_array().unwrap().iter().map(|one| one["id"].to_string());
    assert_eq!(listed.collect::<BTreeSet<_>>(), left);
}

/// An update ends one main process and starts the next one. A person sees no difference: not the
/// name, the folder, the last command or the place in either list.
#[test]
fn a_new_main_process_changes_nothing_that_a_person_sees() {
    let home = Home::new("same");
    let main = Main::start(&home);
    for id in ["said01", "ran001", "runs01", "bare01"] {
        home.window_session(id);
        Socket::open(&home).ask(json!({ "to": "announce", "session": id }));
    }
    // A folder that the shell says, which is not where its process is, a command that ran, and
    // one that runs. The marks are what a shell with our lines prints around them.
    home.type_into("said01", "printf '\\033]7;file:///usr\\007'\r");
    let mark = |id: &str, what: &str| format!("\\033]133;{what};aid={id}\\007");
    let ran = ["C;cmdline_url=make", "D;0", "A"].map(|what| mark("ran001", what)).concat();
    home.type_into("ran001", &format!("printf '{ran}'\r"));
    let runs = mark("runs01", "C;cmdline_url=watch");
    home.type_into("runs01", &format!("printf '{runs}'; sleep 90\r"));
    // A shell without our lines says nothing of where it is, once it has shown its first prompt.
    std::thread::sleep(Duration::from_secs(2));
    home.type_into("bare01", "cd /usr/share\r");
    let seen = || {
        let listed = status(&home).into_iter().map(|listed| {
            let session = &listed["session"];
            let mut row = vec![listed["number"].clone()];
            let keys = ["id", "title", "app", "folder", "detail", "state", "line", "active"];
            row.extend(keys.iter().map(|key| session[key].clone()));
            row
        });
        listed.collect::<Vec<_>>()
    };
    let settled = || {
        let now = seen();
        let has = |column: usize, value: &str| now.iter().any(|row| row[column] == value);
        has(4, "/usr")
            && has(4, "/usr/share")
            && has(5, "make")
            && has(2, "watch")
            && !has(2, "make")
    };
    until("all have said it", settled);
    std::thread::sleep(Duration::from_secs(2));
    let before = seen();

    main.stop();
    // The list can be behind: what the holder keeps is what the phones saw last.
    let mut list = home.list();
    let entries = list["sessions"].as_array_mut().unwrap();
    entries.iter_mut().for_each(|entry| entry["folder"] = json!("/"));
    std::fs::write(home.0.join("sessions.json"), list.to_string()).unwrap();
    let _main = Main::start(&home);
    until("all are found", || status(&home).len() == 4);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(seen(), before);
}

#[test]
fn an_update_keeps_every_command_of_a_long_conversation() {
    let home = Home::new("long");
    let main = Main::start(&home);
    let id = "long01";
    home.window_session(id);
    Socket::open(&home).ask(json!({ "to": "announce", "session": id }));
    // 500 commands of 28 KB each, which is more than a session keeps. The marks are what a shell
    // with our lines prints around them. A moment between them, so that a slow build reads it all.
    let script = "block=$(for line in $(seq 40); do printf '%0700d\\n' $line; done)
for n in $(seq 500); do
    printf '\\033]133;C;cmdline_url=step%s;aid=long01\\007%s\\n' $n \"$block\"
    printf '\\033]133;D;0;aid=long01\\007\\033]133;A;aid=long01\\007'
    sleep 0.05
done
# The session has no window, and the main process ends one of those once nothing runs in it.
sleep 600
";
    std::fs::write(Path::new(&home.work()).join("long.sh"), script).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    home.type_into(id, "sh ./long.sh\r");

    // Everything that a phone gets when it scrolls to the top.
    let all = || {
        let mut all: Vec<Value> = Vec::new();
        loop {
            let before = all.first().map_or(1 << 62, |item| item["place"].as_u64().unwrap());
            let older = json!({ "do": "older", "session": id, "before": before, "limit": 500 });
            let mut got = call(&home, older, None);
            let Some(items) = got["items"].as_array_mut() else { panic!("no items: {got}") };
            let mut items = std::mem::take(items);
            items.append(&mut all);
            all = items;
            if got["older"] != true {
                return all;
            }
        }
    };
    let ran = |items: &[Value]| {
        let ran = items.iter().filter(|item| item["what"]["is"] == "ran");
        ran.map(|item| item["what"].clone()).collect::<Vec<_>>()
    };
    // Only the newest ones, as reading them all keeps a slow main process from reading on.
    let done = || {
        let newest = json!({ "do": "older", "session": id, "before": 1_u64 << 62, "limit": 1 });
        let got = call(&home, newest, None);
        let Some(items) = got["items"].as_array() else { panic!("no items: {got}") };
        let ran = ran(items);
        ran.last().is_some_and(|ran| ran["title"] == "step500" && ran["state"] == "good")
    };
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(120), "the commands didn't run");
        std::thread::sleep(Duration::from_millis(500));
    }
    let before = ran(&all());
    assert_eq!(before.len(), 500);
    assert!(before[0]["output"].as_str().unwrap().len() > 20_000);

    main.stop();
    let _main = Main::start(&home);
    until("the session is found", || status(&home).len() == 1);
    // What came after the last save is read from the holder once more.
    until("it has read on", done);
    let after = ran(&all());
    let titles = |ran: &[Value]| ran.iter().map(|ran| ran["title"].clone()).collect::<Vec<_>>();
    assert_eq!(titles(&after), titles(&before), "every command, in order");
    assert_eq!(after[499], before[499], "what shows first is whole");
    let output = |ran: &Value| ran["output"].as_str().unwrap().to_owned();
    assert!(output(&after[0]).starts_with('…') && output(&after[0]).ends_with('0'), "cut short");
    assert!(output(&after[0]).len() <= 500);
    // Only as many as needed are cut.
    let whole = after.iter().zip(&before).filter(|(after, before)| after == before).count();
    assert!((300..450).contains(&whole), "{whole} of 500 are whole");
}

#[test]
fn the_list_is_written_once_the_disk_takes_it() {
    let home = Home::new("full");
    // A folder where the new list goes, so that writing it fails as on a full disk.
    std::fs::create_dir(home.0.join("sessions.new")).unwrap();
    let _main = Main::start(&home);
    let id = start(&home, "five");
    until("the write fails", || {
        let log = std::fs::read_to_string(home.0.join("kr.log")).unwrap_or_default();
        log.contains("couldn't write the list of sessions")
    });
    // Long enough for the session to have nothing more to say about itself.
    std::thread::sleep(Duration::from_secs(3));
    std::fs::remove_dir(home.0.join("sessions.new")).unwrap();
    // Nothing else changes, so only trying again gets it there.
    until("the list has the session", || home.list()["sessions"][0]["id"] == id.as_str());
}

#[test]
fn a_session_leaves_with_its_window_when_nothing_runs_in_it() {
    let home = Home::new("leave");
    let _main = Main::start(&home);
    home.window_session("alone1");
    home.window_session("busy01");
    let windows = ["alone1", "busy01"].map(|id| home.holder_as_window(id));
    home.type_into("busy01", "sleep 90 &\r");
    for id in ["alone1", "busy01"] {
        Socket::open(&home).ask(json!({ "to": "announce", "session": id }));
    }
    let shown = || status(&home).iter().all(|one| one["session"]["window"] == true);
    until("the windows are seen", shown);
    assert_eq!(status(&home).len(), 2);
    drop(windows);
    let start = Instant::now();
    while status(&home).len() == 2 {
        assert!(
            start.elapsed() < Duration::from_secs(45),
            "the empty session stayed: {}",
            std::fs::read_to_string(home.0.join("kr.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(start.elapsed() > Duration::from_secs(25), "it left too soon");
    std::thread::sleep(Duration::from_secs(3));
    let left = status(&home);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["session"]["id"], "busy01", "a background job keeps its session");
}

/// A window in which somebody types `kr open` shows another session, which has its own row. The
/// window's own session has none until the other one ends, also not after an update of `kr`, and
/// comes back as it was.
#[test]
fn a_window_that_shows_another_session_is_no_second_one() {
    let home = Home::new("second");
    let mut main = Main::start(&home);
    for id in ["first1", "second"] {
        home.window_session(id);
        Socket::open(&home).ask(json!({ "to": "announce", "session": id }));
    }
    let window = home.holder_as_window("second");
    let row = |id: &str| {
        let row = status(&home).into_iter().find(|one| one["session"]["id"] == id)?;
        let session = &row["session"];
        let keys = ["title", "app", "folder", "window"];
        Some((row["number"].clone(), keys.map(|key| session[key].clone())))
    };
    let only = |id: &str| {
        let rows = status(&home);
        rows.len() == 1 && rows[0]["session"]["id"] == id
    };
    let open = |id: &str| {
        let number = row(id).unwrap().0;
        home.type_into("second", &format!("KR_HOME='{}' '{KR}' open {number}\r", home.0.display()));
        until("one row is left, and it has a window", || {
            only(id) && row(id).is_some_and(|(_, [.., window])| window == true)
        });
    };
    until("both are there", || row("first1").is_some() && row("second").is_some());
    // A shell without our lines is seen to move once its first prompt has been seen.
    std::thread::sleep(Duration::from_secs(2));
    home.type_into("second", "cd /usr/share\r");
    until("it has moved", || {
        row("second").is_some_and(|(_, [_, _, folder, _])| folder == "/usr/share")
    });
    let before = row("second");
    let is_as_before = || {
        let began = Instant::now();
        while row("second") != before {
            let now = row("second");
            assert!(began.elapsed() < Duration::from_secs(10), "{now:?} and not {before:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    open("first1");

    // The other session's folder is not this one's, also where nobody read of it before the main
    // process was killed. Then once more, as an update does it.
    // SAFETY: no pointers, and it is our child.
    unsafe { libc::kill(main.0.id().cast_signed(), libc::SIGSTOP) };
    home.type_into("first1", "printf '\\033]7;file:///usr\\007'\r");
    std::thread::sleep(Duration::from_millis(500));
    for asked in [false, true] {
        if asked {
            main.stop();
        } else {
            drop(main);
        }
        main = Main::start(&home);
        until("the other one has moved", || {
            assert_eq!(row("second"), None, "it came into the list");
            row("first1").is_some_and(|(_, [_, _, folder, _])| folder == "/usr")
        });
        let again = Instant::now();
        while again.elapsed() < Duration::from_secs(4) {
            assert_eq!(row("second"), None, "it came into the list");
            assert!(only("first1"), "the other session isn't there");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // What is typed in the window goes to the session that it shows.
    home.type_into("second", "exit\r");
    until("the window has its own session again", || only("second"));
    is_as_before();

    // The other one ends while no main process is there.
    home.window_session("third1");
    Socket::open(&home).ask(json!({ "to": "announce", "session": "third1" }));
    until("another one is there", || row("third1").is_some());
    open("third1");
    main.stop();
    home.type_into("second", "exit\r");
    until("the other one is gone", || !home.socket("third1").exists());
    let _main = Main::start(&home);
    until("the window has its own session again", || only("second"));
    is_as_before();

    // Its prompt gets a mark, so that it is known to rest there once nothing runs in it.
    home.type_into("second", "PS1=\"$(printf '\\033]133;A;aid=second\\007')$ \"\r");
    std::thread::sleep(Duration::from_secs(1));
    // The window closes, and takes its session along.
    home.window_session("fourth");
    Socket::open(&home).ask(json!({ "to": "announce", "session": "fourth" }));
    until("another one is there", || row("fourth").is_some());
    open("fourth");
    drop(window);
    let closed = Instant::now();
    while home.socket("second").exists() {
        assert!(closed.elapsed() < Duration::from_secs(60), "the session of the window stayed");
        assert_eq!(row("second"), None, "it came back into the list");
        std::thread::sleep(Duration::from_millis(100));
    }
    until("the other one has no window either", || {
        row("fourth").is_some_and(|(_, [.., window])| window == false)
    });
}

/// A session that no window started shows another one, and nobody sees that: `kr open` ends, the
/// other one has no window any more, and the session itself is there again.
#[test]
fn a_kr_open_that_nobody_sees_ends_and_its_session_stays() {
    let home = Home::new("unseen");
    let _main = Main::start(&home);
    let own = start(&home, "own");
    home.window_session("other1");
    Socket::open(&home).ask(json!({ "to": "announce", "session": "other1" }));
    let rows = || {
        let row = |one: &Value| {
            let session = &one["session"];
            (session["id"].as_str().unwrap().to_owned(), session["window"] == true)
        };
        status(&home).iter().map(row).collect::<Vec<_>>()
    };
    until("both are there", || rows().len() == 2);
    home.type_into(&own, &format!("KR_HOME='{}' '{KR}' open 2\r", home.0.display()));
    until("one row is left", || rows() == [("other1".to_owned(), true)]);
    // It ends while `kr open` still runs, and nobody sees that either.
    let marked = "printf '\\033]133;C;aid=other1\\007'; sleep 8; \
                  printf '\\033]133;D;0;aid=other1\\007\\033]133;A;aid=other1\\007'";
    home.type_into("other1", &format!("{marked}\r"));
    let began = Instant::now();
    while rows() != [(own.clone(), false), ("other1".to_owned(), false)] {
        assert!(began.elapsed() < Duration::from_secs(90), "{:?}", rows());
        std::thread::sleep(Duration::from_millis(200));
    }
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(status(&home)[1]["session"]["state"]["is"], "finished", "{:?}", status(&home));
}

/// A command that finished while somebody had the window open is no news when they close it.
#[test]
fn closing_a_window_ends_its_session_after_a_long_command_too() {
    let home = Home::new("seen");
    let _main = Main::start(&home);
    home.window_session("seen01");
    let window = home.holder_as_window("seen01");
    Socket::open(&home).ask(json!({ "to": "announce", "session": "seen01" }));
    until("the window is seen", || status(&home)[0]["session"]["window"] == true);
    // What a shell with our lines prints around a command. The marks name the session they're of.
    let marked = "printf '\\033]133;C;aid=seen01\\007'; sleep 8; \
                  printf '\\033]133;D;0;aid=seen01\\007'\r";
    home.type_into("seen01", marked);
    let finished = || status(&home)[0]["session"]["state"]["is"] == "finished";
    until("the command has finished", finished);
    drop(window);
    until("the window is gone", || status(&home)[0]["session"]["window"] == false);
    assert_eq!(status(&home)[0]["session"]["state"]["is"], "idle");
    let closed = Instant::now();
    while !status(&home).is_empty() {
        assert!(closed.elapsed() < Duration::from_secs(45), "the session stayed");
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(closed.elapsed() > Duration::from_secs(25), "it left too soon");
}

/// Plain sh can't say that a command runs, so one that somebody typed into since its last prompt
/// stays when its window goes: here in a loop of its own, with a mark at its prompt, and after a
/// shell with all marks has run inside it. One that rests at a prompt with the mark goes as any
/// shell does.
#[test]
fn a_shell_that_marks_no_commands_stays_only_while_it_may_run_one() {
    let home = Home::new("plain");
    let _main = Main::start(&home);
    let ids = ["inner1", "loop01", "rest01"];
    for id in ids {
        home.window_session(id);
    }
    let windows = ids.map(|id| home.holder_as_window(id));
    for id in ids {
        Socket::open(&home).ask(json!({ "to": "announce", "session": id }));
    }
    let shown = || {
        let all = status(&home);
        all.len() == 3 && all.iter().all(|one| one["session"]["window"] == true)
    };
    until("the windows are seen", shown);
    // Numbered, as a window numbers what a person types.
    let typed = |window: usize, number: u64, line: &str| {
        windows[window].sender().unwrap().input(number, line.as_bytes()).unwrap();
        std::thread::sleep(Duration::from_secs(1));
    };
    for (window, id) in [(1, "loop01"), (2, "rest01")] {
        let mark = format!("PS1=\"$(printf '\\033]133;A;aid={id}\\007')$ \"\r");
        typed(window, 1, &mark);
    }
    // What a shell inside it prints when its line editor reads.
    typed(0, 1, "printf '\\033]133;B;aid=inner1\\007'\r");
    typed(0, 2, "while :; do :; done\r");
    typed(1, 2, "while :; do :; done\r");
    typed(2, 2, "true\r");
    drop(windows);
    std::thread::sleep(Duration::from_secs(45));
    let left: Vec<_> = status(&home).iter().map(|one| one["session"]["id"].clone()).collect();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(
        left.iter().any(|id| id == "inner1") && left.iter().any(|id| id == "loop01"),
        "{left:?}"
    );
}

/// The main process takes a lock and never gives it back. It notices, writes down what hangs,
/// starts anew where it stands, and the session that ran meanwhile is there again.
// The switch that hangs it is in builds from source only.
#[cfg(debug_assertions)]
#[test]
fn a_main_process_that_hangs_starts_anew() {
    let home = Home::new("hang");
    let _main = Main::start(&home);
    let id = start(&home, "one");
    home.type_into(&id, "sleep 120\r");
    until("it works", || status(&home)[0]["session"]["state"]["is"] == "working");
    let before = status(&home);

    let log = || std::fs::read_to_string(home.0.join("kr.log")).unwrap_or_default();
    let hung = Instant::now();
    std::fs::write(home.0.join("run/hang"), "").unwrap();
    while !log().contains("stopped answering") {
        assert!(hung.elapsed() < Duration::from_secs(120), "nobody noticed: {}", log());
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(hung.elapsed() > Duration::from_secs(30), "it gave up too soon: {}", log());
    assert!(log().contains("the lock over the sessions is held, last taken at"), "{}", log());
    // The old one listens until it is replaced, so the new one says that it runs first.
    until("the next one runs", || log().matches(" runs\n").count() == 2);
    until("the session is there", || status(&home).len() == 1);
    assert_eq!(status(&home)[0]["session"]["id"], before[0]["session"]["id"]);
    assert_eq!(status(&home)[0]["session"]["state"], before[0]["session"]["state"]);
}

/// What a phone means for a program is typed for that program only: when it ends before it has
/// read it, none of it is left for the shell behind it.
#[test]
fn words_for_a_program_that_has_ended_never_reach_the_shell() {
    let home = Home::new("gone");
    let work = home.0.join("work");
    // A stand-in for a coding agent: a shell that goes by the name of one.
    std::os::unix::fs::symlink("/bin/bash", work.join("aider")).unwrap();
    let _main = Main::start(&home);
    let id = start(&home, "one");
    // The number of the program in front, once it is the one that the line starts.
    let run = |line: &str, title: &str| {
        let session = || status(&home)[0]["session"].clone();
        let before = session()["front"].as_u64().unwrap();
        home.type_into(&id, &format!("{line}\r"));
        let mut front = 0;
        until("it is in front", || {
            let now = session();
            front = now["front"].as_u64().unwrap();
            front > before && now["title"] == title
        });
        front
    };
    let keys = |text: &str| text.chars().map(String::from).chain(["enter".into()]).collect();
    let say =
        |front, text: &str| json!({ "do": "say", "session": id, "front": front, "text": text });
    let press = |front, keys: Vec<String>| json!({ "do": "press", "session": id, "front": front, "keys": keys });

    // One ends without having read it: an agent, and a program that only prints.
    let programs = [("./aider -c 'sleep 3; :'", "Aider"), ("sleep 3", "sleep")];
    for (number, (program, title)) in programs.into_iter().enumerate() {
        for by_keys in [false, true] {
            let ran = format!("ran{number}{by_keys}");
            let front = run(program, title);
            let text = format!("touch {ran}");
            let sent = if by_keys { press(front, keys(&text)) } else { say(front, &text) };
            let got = call(&home, sent, None);
            assert_eq!(got["got"], "no", "{program} {by_keys}: {got}");
            // The shell is at its prompt again, and reads whatever is there for it.
            let after = format!("after{number}{by_keys}");
            home.type_into(&id, &format!("touch {after}\r"));
            until("the shell runs again", || work.join(&after).exists());
            assert!(!work.join(&ran).exists(), "the shell ran what was meant for {program}");
        }
    }

    // However quick the shell behind it is, it can't read first: it is held still while words wait.
    #[cfg(target_os = "linux")]
    {
        let stat = format!("/proc/{}/stat", home.holder(&id).info().unwrap().shell);
        let held = || std::fs::read_to_string(&stat).unwrap().contains(") T ");
        let front = run("sleep 3", "sleep");
        std::thread::scope(|scope| {
            let sent = scope.spawn(|| call(&home, say(front, "touch held"), None));
            until("the shell is held still", held);
            assert_eq!(sent.join().unwrap()["got"], "no");
        });
        until("it goes on", || !held());
        home.type_into(&id, "touch after-held\r");
        until("the shell runs again", || work.join("after-held").exists());
        assert!(!work.join("held").exists(), "the shell ran it");
    }

    // An end of input that nobody read would end the shell, and the session with it.
    let front = run("sleep 3", "sleep");
    let got = call(&home, press(front, vec!["ctrl+d".into()]), None);
    assert_eq!(got["got"], "no", "{got}");
    home.type_into(&id, "touch still-here\r");
    until("the shell is still there", || work.join("still-here").exists());

    // One whose file may not be asked for, as `ping`'s on Linux, is a program like any other:
    // neither words that it never reads nor words that arrive once it has ended reach the shell.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let closed = work.join("closed/sleep");
        std::fs::create_dir(work.join("closed")).unwrap();
        std::fs::copy("/bin/sleep", &closed).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o111)).unwrap();
        let front = run("./closed/sleep 3", "sleep");
        let got = call(&home, say(front, "touch unread"), None);
        assert_eq!(got["got"], "no", "{got}");
        let front = run("./closed/sleep 1", "sleep");
        until("it has ended", || status(&home)[0]["session"]["title"] != "sleep");
        let got = call(&home, say(front, "touch late"), None);
        assert_eq!(got["got"], "no", "{got}");
        home.type_into(&id, "touch after-closed\r");
        until("the shell runs again", || work.join("after-closed").exists());
        assert!(!work.join("unread").exists() && !work.join("late").exists(), "the shell ran it");
    }

    // Stop gets through also when a line that was typed at the desk waits to be read.
    let front = run("sleep 60", "sleep");
    home.type_into(&id, "true\r");
    let got = call(&home, press(front, vec!["ctrl+c".into()]), None);
    assert_eq!(got["got"], "done", "{got}");
    until("it is stopped", || status(&home)[0]["session"]["title"] != "sleep");

    // At the desk too, while a message from the phone waits to be read.
    let front = run("sleep 60", "sleep");
    std::thread::scope(|scope| {
        let sent = scope.spawn(|| call(&home, say(front, "unread"), None));
        std::thread::sleep(Duration::from_millis(500));
        let pressed = Instant::now();
        home.type_into(&id, "\x03");
        until("it is stopped", || status(&home)[0]["session"]["title"] != "sleep");
        assert!(pressed.elapsed() < Duration::from_secs(3), "{:?}", pressed.elapsed());
        assert_eq!(sent.join().unwrap()["got"], "no");
    });

    // A key that the program reads and then ends on was not lost.
    let front = run("./aider -c 'read -rsn1 key; :'", "Aider");
    let got = call(&home, press(front, vec!["q".into()]), None);
    assert_eq!(got["got"], "done", "{got}");
}

/// Words that a phone sent for the prompt are not for a program that somebody at the desk started
/// a moment before they came. A program that the phone's own words started takes the next ones.
#[test]
fn words_for_the_prompt_never_reach_what_the_desk_has_just_started() {
    let home = Home::new("desks");
    let work = home.0.join("work");
    let main = Main::start(&home);
    let id = start(&home, "one");
    let desk = home.holder_as_window(&id);
    let front = || status(&home)[0]["session"]["front"].as_u64().unwrap();
    let say =
        |front, text: &str| json!({ "do": "say", "session": id, "front": front, "text": text });
    let signal = |signal: &str| {
        let main = main.0.id().to_string();
        assert!(Command::new("kill").args([signal, &main]).status().unwrap().success());
    };

    for round in 0..6 {
        let at_prompt = front();
        let given = work.join(format!("given{round}"));
        // The main process hears of both at once.
        signal("-STOP");
        let typed = format!("cat > given{round}\r");
        desk.sender().unwrap().input(2 * round + 1, typed.as_bytes()).unwrap();
        until("it is in front", || given.exists());
        let got = std::thread::scope(|scope| {
            let sent = scope.spawn(|| call(&home, say(at_prompt, "touch stray"), None));
            std::thread::sleep(Duration::from_millis(200));
            signal("-CONT");
            sent.join().unwrap()
        });
        assert_eq!(got["got"], "no", "{got}");
        desk.sender().unwrap().input(2 * round + 2, b"\x04").unwrap();
        until("the prompt is back", || status(&home)[0]["session"]["app"] == "shell");
        assert_eq!(std::fs::read_to_string(&given).unwrap(), "");
        assert!(!work.join("stray").exists());
    }

    let at_prompt = front();
    assert_eq!(call(&home, say(at_prompt, "cat > mine"), None)["got"], "done");
    // At once: the prompt's number is still good until the main process looks.
    let mine = work.join("mine");
    let began = Instant::now();
    while !mine.exists() {
        assert!(began.elapsed() < Duration::from_secs(20), "it didn't start");
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut got = call(&home, say(at_prompt, "for it"), None);
    if got["got"] == "no" {
        got = call(&home, say(front(), "for it"), None);
    }
    assert_eq!(got["got"], "done", "{got}");
    until("it has them", || std::fs::read_to_string(work.join("mine")).unwrap() == "for it\n");
}

/// A program that ends while no main process runs takes its number with it: what a phone sends to
/// it afterwards must not reach the shell behind it.
#[test]
fn words_for_a_program_that_left_while_the_main_process_was_away_reach_nothing() {
    let home = Home::new("left");
    let main = Main::start(&home);
    let id = start(&home, "one");
    home.type_into(&id, "cat > given\r");
    until("it is in front", || status(&home)[0]["session"]["title"] == "cat");
    let front = status(&home)[0]["session"]["front"].clone();
    // What it knows is saved with the session in a moment.
    std::thread::sleep(Duration::from_millis(300));
    main.stop();
    home.type_into(&id, "\u{4}");
    std::thread::sleep(Duration::from_millis(300));

    let _main = Main::start(&home);
    until("the session is back", || !status(&home).is_empty());
    let say = json!({ "do": "say", "session": id, "front": front, "text": "touch stray" });
    assert_eq!(call(&home, say, None)["got"], "no");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!Path::new(&home.work()).join("stray").exists());
}

/// A stand-in for Claude Code in a session of its own, a shell that goes by its name, whose
/// conversation a hook has named.
struct StandIn {
    home: Home,
    id: String,
    /// Its process, which each of its hooks names.
    pid: u32,
    transcript: PathBuf,
}

impl StandIn {
    /// `records`: what the conversation holds when the hook names it.
    fn start(name: &str, records: &[Value]) -> (StandIn, Main) {
        StandIn::run(name, "read -r line; :", records)
    }

    /// `script`: what it does in the terminal, in bash.
    fn run(name: &str, script: &str, records: &[Value]) -> (StandIn, Main) {
        let home = Home::new(name);
        let main = Main::start(&home);
        let id = start(&home, "one");
        std::os::unix::fs::symlink("/bin/bash", Path::new(&home.work()).join("claude")).unwrap();
        // Started once more for the list of its commands, it does nothing.
        let script = format!("[ $# = 0 ] || exit 0\necho $$ > pid\n{script}");
        std::fs::write(Path::new(&home.work()).join("script"), script).unwrap();
        home.type_into(&id, "./claude script\r");
        until("it is in front", || status(&home)[0]["session"]["app"] == "claude");
        let pid = || std::fs::read_to_string(Path::new(&home.work()).join("pid"));
        until("it has begun", || pid().is_ok_and(|pid| pid.ends_with('\n')));
        let pid = pid().unwrap().trim().parse().unwrap();
        // Where Claude Code keeps them, in the folder that its hooks name.
        let transcript = home.0.join("projects/work/conversation.jsonl");
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let claude = StandIn { home, id, pid, transcript };
        claude.write(records);
        claude.hook(json!({ "hook_event_name": "SessionStart", "source": "startup" }));
        (claude, main)
    }

    fn write(&self, records: &[Value]) {
        let mut file =
            std::fs::OpenOptions::new().create(true).append(true).open(&self.transcript).unwrap();
        for record in records {
            let mut record = record.clone();
            if record["timestamp"].is_null() {
                record["timestamp"] = stamp().into();
            }
            writeln!(file, "{record}").unwrap();
        }
    }

    fn hook(&self, mut event: Value) {
        event["session_id"] = "s".into();
        event["transcript_path"] = json!(self.transcript);
        let mut hook = self.home.kr(&["hook", "claude"]);
        hook.env("KR_SESSION", &self.id);
        hook.env("CLAUDE_PID", self.pid.to_string()).env_remove("CLAUDE_CODE_ENTRYPOINT");
        hook.env("CLAUDE_CONFIG_DIR", &self.home.0);
        let mut hook = hook.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        hook.stdin.take().unwrap().write_all(event.to_string().as_bytes()).unwrap();
        assert!(hook.wait().unwrap().success());
    }

    /// The conversation as a phone gets it.
    fn shown(&self) -> Vec<Value> {
        let older = json!({ "do": "older", "session": self.id, "before": 1u64 << 62, "limit": 50 });
        call(&self.home, older, None)["items"].as_array().cloned().unwrap_or_default()
    }

    /// What Claude Code writes down about itself.
    fn says_it_is(&self, status: &str) {
        let folder = self.home.0.join("sessions");
        std::fs::create_dir_all(&folder).unwrap();
        let process = json!({ "status": status, "sessionId": "conversation" });
        std::fs::write(folder.join(format!("{}.json", self.pid)), process.to_string()).unwrap();
    }

    /// Whether the phones see that it works, and whether they have a Stop.
    fn works(&self) -> (bool, bool) {
        let session = &status(&self.home)[0]["session"];
        let commands = session["commands"].as_array().unwrap();
        let stop = commands.iter().any(|command| command["id"] == "claude/stop");
        (session["state"]["is"] == "working", stop)
    }

    fn until_shown(&self, what: &str, text: &str) {
        until(what, || self.shown().iter().any(|item| item["what"]["text"] == text));
    }
}

/// Waits until these are the texts of the conversation.
fn until_shown(texts: &dyn Fn() -> Vec<String>, wanted: &[&str]) {
    let began = Instant::now();
    while texts() != wanted {
        assert!(began.elapsed() < Duration::from_secs(20), "{:?}, not {wanted:?}", texts());
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// This moment, as Claude Code writes it.
fn stamp() -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap();
    let (days, rest) = (now.as_secs() / 86400, now.as_secs() % 86400);
    // The years of the calendar begin in March here, so that the odd day is their last.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let march = (5 * day + 2) / 153;
    let day = day - (153 * march + 2) / 5 + 1;
    let month = if march < 10 { march + 3 } else { march - 9 };
    let year = year + era * 400 + u64::from(month < 3);
    let (hours, minutes, seconds) = (rest / 3600, rest / 60 % 60, rest % 60);
    let ms = now.subsec_millis();
    format!("{year}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{ms:03}Z")
}

fn wrote(uuid: &str, text: &str) -> Value {
    json!({ "type": "assistant", "uuid": uuid, "message": { "content":
        [{ "type": "text", "text": text }] } })
}

fn asked(uuid: &str, text: &str) -> Value {
    json!({ "type": "user", "uuid": uuid, "message": { "content": text } })
}

/// A restart of the computer ends Claude Code. Its session comes back as a shell that says so and
/// opens the conversation again at a tap, or a window that opens in its place does.
#[test]
fn a_conversation_goes_on_after_a_restart_of_the_computer() {
    for windowed in [false, true] {
        let name = if windowed { "goes-on-window" } else { "goes-on" };
        let (claude, main) = StandIn::start(name, &[asked("u1", "Make a file")]);
        let home = &claude.home;
        let window = windowed.then(|| home.holder_as_window(&claude.id));
        until("it is written down", || {
            let entry = home.list()["sessions"][0].clone();
            entry["agent"]["opens"] == "--resume conversation" && entry["had_window"] == windowed
        });
        claude.write(&[asked("u2", "\n  Now another\nin the same folder")]);
        until("its last message is too", || {
            home.list()["sessions"][0]["agent"]["said"] == "Now another"
        });
        drop(main);
        drop(window);
        home.holder(&claude.id).close().unwrap();
        until("the holder is gone", || !home.socket(&claude.id).exists());
        let mut list = home.list();
        list["boot"] = json!("an earlier one");
        std::fs::write(home.0.join("sessions.json"), list.to_string()).unwrap();

        let main = Main::start(home);
        let _window = windowed.then(|| {
            home.window_session("window");
            let window = home.holder_as_window("window");
            Socket::open(home).ask(json!({ "to": "announce", "session": "window" }));
            window
        });
        let session = || status(home).first().map(|one| one["session"].clone()).unwrap_or_default();
        let offered = || {
            let session = session();
            let first = session["commands"][0].clone();
            (!windowed || session["id"] == "window")
                && session["detail"] == "Claude Code stopped: Now another"
                && first["name"] == "Continue in Claude Code"
        };
        until("it is back", || session()["id"].is_string());
        // The restored one is on the list too for a moment, before the window's takes its place.
        let id = if windowed {
            "window".to_owned()
        } else {
            session()["id"].as_str().unwrap().to_owned()
        };
        let printed = || {
            let mut socket = Socket::open(home);
            let head = socket.ask(json!({ "to": "snapshot", "session": id }));
            let mut screen = vec![0; head["len"].as_u64().unwrap() as usize];
            socket.0.read_exact(&mut screen).unwrap();
            String::from_utf8_lossy(&screen).into_owned()
        };
        // As a shell with our lines does. It can take seconds to start on a busy computer, and one
        // that marks nothing shows its screen in the end.
        home.type_into(&id, &format!("printf '\\033]133;A;aid={id}\\007mar''ked'\r"));
        until("its mark", || printed().contains("marked"));
        until("it is offered", || offered() && status(home).len() == 1);
        assert_eq!(session()["line"], session()["detail"]);
        // Nobody has used it, and an update comes.
        std::thread::sleep(Duration::from_secs(4));
        assert!(offered(), "{}", session());
        main.stop();
        let _main = Main::start(home);
        until("it is offered still", offered);

        let session = session();
        let items = || {
            let older = json!({ "do": "older", "session": session["id"], "before": 1u64 << 62,
                                "limit": 50 });
            call(home, older, None).to_string()
        };
        let said = "The computer restarted or you signed out while Claude Code was running here.";
        assert!(items().contains(said), "{}", items());
        let run = json!({ "do": "run", "session": session["id"], "front": session["front"],
                          "command": "shell/continue" });
        assert_eq!(call(home, run, Some("continue"))["got"], "done");
        until("it is typed", || printed().contains("claude --resume conversation"));
    }
}

/// Claude Code writes a message down a moment after it has taken it, and a short answer of a fast
/// model can be there sooner.
#[test]
fn an_answer_stands_below_its_message_however_quick_it_is() {
    let (claude, _main) = StandIn::start("quick-answer", &[]);
    let texts = || {
        let texts = claude.shown().into_iter().filter_map(|item| {
            Some(item["what"]["text"].as_str().filter(|text| text.len() < 3)?.to_owned())
        });
        texts.collect::<Vec<_>>()
    };
    let answers = |id: &str, text: &str| {
        claude.hook(json!({ "hook_event_name": "UserPromptSubmit", "prompt": "Hi" }));
        claude.hook(json!({ "hook_event_name": "MessageDisplay", "message_id": id, "index": 0,
                            "delta": text, "final": true }));
        claude.hook(json!({ "hook_event_name": "Stop", "last_assistant_message": text }));
    };
    answers("m1", "A1");
    claude.write(&[asked("u1", "Q1"), wrote("a1", "A1")]);
    until_shown(&texts, &["Q1", "A1"]);
    // One that is never written down doesn't keep the answer back.
    answers("m2", "A2");
    until_shown(&texts, &["Q1", "A1", "A2"]);
    answers("m3", "A3");
    claude.write(&[asked("u3", "Q3")]);
    until_shown(&texts, &["Q1", "A1", "A2", "Q3", "A3"]);
    // The person interrupts a reply with the next message, and the transcript has more of it than
    // the hooks have told.
    let piece = |index: u64, text: &str| {
        claude.hook(json!({ "hook_event_name": "MessageDisplay", "message_id": "m4",
                            "index": index, "delta": text, "final": false }));
    };
    piece(0, "A");
    until_shown(&texts, &["Q1", "A1", "A2", "Q3", "A3", "A"]);
    claude.hook(json!({ "hook_event_name": "UserPromptSubmit", "prompt": "Hi" }));
    piece(1, "");
    // This hook doesn't wait until kr has it, and it has to be there before the reply is whole.
    std::thread::sleep(Duration::from_millis(300));
    claude.write(&[wrote("a4", "A4"), asked("u5", "Q5")]);
    let all = ["Q1", "A1", "A2", "Q3", "A3", "A4", "Q5"];
    until_shown(&texts, &all);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(texts(), all);
}

/// A server that Claude Code started can go on without it. Its card says what is so on the port.
#[test]
fn the_card_of_a_web_app_stays_open_for_as_long_as_something_listens() {
    let port = port::free();
    let server = "import os, signal, socket, sys\nsignal.alarm(90)\n\
        listener = socket.create_server(('127.0.0.1', int(sys.argv[1])))\n\
        open('server', 'w').write(str(os.getpid()))\n\
        while True:\n    \
            listener.accept()[0].close()\n    \
            open('connections', 'a').write('.')\n";
    let script = format!("read -r line\npython3 web.py {port} &\nread -r line\n:");
    let (claude, main) = StandIn::run("web-app", &script, &[]);
    let (home, work) = (&claude.home, PathBuf::from(claude.home.work()));
    std::fs::write(work.join("web.py"), server).unwrap();
    let says = |up: bool| {
        let ours = |item: &Value| item["what"]["port"] == port && item["what"]["up"] == up;
        claude.shown().iter().filter(|item| item["what"]["port"] == port).count() == 1
            && claude.shown().iter().any(ours)
    };
    let command = |name: &str| {
        claude.hook(json!({ "hook_event_name": name, "tool_name": "Bash", "tool_use_id": "t1",
                            "tool_input": { "command": "python3 web.py &" } }));
    };
    command("PreToolUse");
    // The ports before the command are looked up.
    std::thread::sleep(Duration::from_secs(3));
    home.type_into(&claude.id, "start\r");
    until("it listens", || work.join("server").exists());
    command("PostToolUse");
    until("its card is open", || says(true));

    home.type_into(&claude.id, "leave\r");
    until("Claude Code is gone", || status(home)[0]["session"]["app"] == "shell");
    std::thread::sleep(Duration::from_secs(2));
    assert!(says(true), "{:?}", claude.shown());
    // From here on it is looked at without a connection, which a server may write down.
    let connections = || std::fs::read_to_string(work.join("connections")).unwrap();
    let before = connections();
    main.stop();
    let main = Main::start(home);
    until("the session is back", || !status(home).is_empty());
    std::thread::sleep(Duration::from_secs(2));
    assert!(says(true), "{:?}", claude.shown());
    assert_eq!(connections(), before);

    main.stop();
    let pid = std::fs::read_to_string(work.join("server")).unwrap();
    assert!(Command::new("kill").arg(pid).status().unwrap().success());
    let _main = Main::start(home);
    until("its card says that it stopped", || says(false));
}

/// The transcript can have a short reply before its hook has told of it. The next one with the same
/// words is another.
#[test]
fn a_reply_with_the_words_of_the_one_before_shows_once() {
    let (claude, _main) = StandIn::start("same-words", &[]);
    let texts = || {
        let texts = claude.shown().into_iter().filter_map(|item| {
            Some(item["what"]["text"].as_str().filter(|text| text.len() < 3)?.to_owned())
        });
        texts.collect::<Vec<_>>()
    };
    let told = |id: &str| {
        claude.hook(json!({ "hook_event_name": "MessageDisplay", "message_id": id, "index": 0,
                            "delta": "OK", "final": true }));
        // This hook doesn't wait until kr has it.
        std::thread::sleep(Duration::from_millis(300));
    };
    let ends = || {
        claude.hook(json!({ "hook_event_name": "Stop", "last_assistant_message": "OK" }));
    };
    claude.hook(json!({ "hook_event_name": "UserPromptSubmit", "prompt": "Q1" }));
    claude.write(&[asked("u1", "Q1"), wrote("a1", "OK")]);
    until_shown(&texts, &["Q1", "OK"]);
    told("m1");
    ends();
    claude.hook(json!({ "hook_event_name": "UserPromptSubmit", "prompt": "Q2" }));
    told("m2");
    claude.write(&[asked("u2", "Q2"), wrote("a2", "OK")]);
    ends();
    until("the second is there", || texts().len() > 3);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(texts(), ["Q1", "OK", "Q2", "OK"]);
}

/// Where Claude Code was started and by which words can both differ from what the shell says.
#[test]
fn what_opens_a_conversation_again_is_noted_as_it_was_started() {
    let (claude, main) = StandIn::start("goes-on-where", &[]);
    let home = &claude.home;
    home.type_into(&claude.id, "\r");
    until("it has left", || status(home)[0]["session"]["app"] == "shell");
    let line = "mkdir sub; (cd sub && LONG=more-than-the-list-shows-of-a-line-on-a-phone ../claude ../script)";
    // As a shell with our lines does.
    let url = line.replace(' ', "%20").replace(';', "%3B");
    let mark = format!("printf '\\033]133;C;cmdline_url=%s;aid=%s\\007' \"{url}\" {}; ", claude.id);
    home.type_into(&claude.id, &format!("{mark}{line}\r"));
    until("it is in front again", || status(home)[0]["session"]["app"] == "claude");
    let sub = format!("{}/sub", home.work());
    claude.hook(json!({ "hook_event_name": "SessionStart", "source": "startup", "cwd": sub }));
    claude.write(&[asked("u1", "Make a file")]);
    let noted = |home: &Home| {
        let agent = home.list()["sessions"][0]["agent"].clone();
        (agent["typed"].clone(), agent["folder"].clone())
    };
    let right = (json!("mkdir cd ../claude"), json!(sub));
    until("both are noted", || noted(home) == right);
    // It says more to the next main process, which has them from the one before.
    main.stop();
    let _main = Main::start(home);
    claude.write(&[asked("u2", "And another")]);
    claude.until_shown("it goes on", "And another");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(noted(home), right);
}

/// The longest that Codex keeps of what a command has printed, on a terminal.
fn long_output(number: u64) -> Value {
    let output = (0..5000).map(|line| format!("{line:06}\r\n")).collect::<String>();
    json!({ "turnId": "turn", "item": { "type": "commandExecution", "id": format!("c{number}"),
            "status": "completed", "exitCode": 0, "command": "seq 5000", "commandActions": [],
            "aggregatedOutput": output } })
}

/// A stand-in for `kr codex`: a program in front that goes by Codex's name, and its socket, on
/// which this answers. Codex keeps a conversation once something was said in it.
#[test]
fn a_codex_conversation_goes_on_once_it_has_a_message() {
    let home = Home::new("codex-goes-on");
    let _main = Main::start(&home);
    let id = start(&home, "one");
    let work = PathBuf::from(home.work());
    std::os::unix::fs::symlink("/bin/bash", work.join("codex")).unwrap();
    // Codex is looked for by its socket when it comes in front, so the socket is there first.
    let script = "echo $$ > new; mv new group; until [ -e go ]; do sleep 0.1; done
                  exec ./codex -c 'read -r line; :'";
    std::fs::write(work.join("script"), script).unwrap();
    home.type_into(&id, "/bin/sh script\r");
    until("it runs", || work.join("group").exists());
    let group = std::fs::read_to_string(work.join("group")).unwrap();
    let sockets = home.0.join("run/codex");
    std::fs::create_dir_all(&sockets).unwrap();
    let socket = UnixListener::bind(sockets.join(group.trim())).unwrap();
    std::fs::write(work.join("go"), "").unwrap();

    socket.set_nonblocking(true).unwrap();
    let mut came = None;
    until("kr comes to it", || {
        came = socket.accept().ok();
        came.is_some()
    });
    let mut codex = came.unwrap().0;
    codex.set_nonblocking(false).unwrap();
    let read = codex.try_clone().unwrap();
    let (heard, quit) = std::sync::mpsc::channel();
    let mut answers = codex.try_clone().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufRead::lines(std::io::BufReader::new(read)).map_while(Result::ok) {
            let down: Value = serde_json::from_str(&line).unwrap();
            if down["kind"] == "quit" {
                let _ = heard.send(());
            }
            let call = &down["message"];
            let said = json!({ "turnId": "turn", "item": { "type": "userMessage", "id": "said",
                               "content": [{ "type": "text", "text": "Make a file" }] } });
            let result = match call["method"].as_str() {
                Some("thread/items/list") if call["params"]["threadId"] == "old-1" => {
                    json!({ "data": [said] })
                }
                Some("thread/items/list") if call["params"]["threadId"] == "long" => {
                    let from = call["params"]["cursor"].as_u64().unwrap_or(0);
                    let next = (from < 600).then_some(from + 100);
                    let items = (from..from + 100).map(long_output);
                    json!({ "data": items.collect::<Vec<_>>(), "nextCursor": next })
                }
                Some("thread/read") => json!({ "thread": { "historyMode": "paginated" } }),
                _ => json!({ "data": [] }),
            };
            let reply = json!({ "id": call["id"], "result": result });
            let _ = writeln!(answers, "{}", json!({ "kind": "reply", "message": reply }));
        }
    });
    let mut says = |what: Value| writeln!(codex, "{what}").unwrap();
    let opens = || home.list()["sessions"][0]["agent"]["opens"].clone();
    let front = || status(&home)[0]["session"].clone();

    says(json!({ "kind": "hello", "instance": "a", "quits": true }));
    says(json!({ "kind": "thread", "thread": { "id": "new-1" } }));
    until("it is followed", || front()["commands"].to_string().contains("codex/quit"));
    // The list is written a second after a change.
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(opens(), Value::Null, "nothing was said in it");
    let said = json!({ "method": "item/completed", "params": { "threadId": "new-1",
        "turnId": "turn", "item": { "type": "userMessage", "id": "first",
        "content": [{ "type": "text", "text": "Make a file" }] } } });
    says(json!({ "kind": "server", "message": said }));
    until("it can be opened again", || opens() == "resume new-1");

    says(json!({ "kind": "thread", "thread": { "id": "new-2" } }));
    until("the next one can't", || opens().is_null());
    says(json!({ "kind": "thread", "thread": { "id": "old-1" } }));
    until("one with a history can", || opens() == "resume old-1");
    // `/quit` at the desk leaves the conversation first.
    says(json!({ "kind": "thread", "thread": null }));
    until("it was left", || opens().is_null());

    says(json!({ "kind": "thread", "thread": { "id": "old-1" } }));
    until("it is there again", || opens() == "resume old-1");

    // One with hundreds of long outputs, and a question right behind it: reading and drawing them
    // may not take so much work that the question comes late or never.
    says(json!({ "kind": "thread", "thread": { "id": "long" } }));
    says(json!({ "kind": "server", "message": { "id": 7, "params": { "threadId": "long",
        "turnId": "turn", "itemId": "now", "command": "touch a", "cwd": home.work() },
        "method": "item/commandExecution/requestApproval" } }));
    let status = || Socket::open(&home).ask(json!({ "to": "status" }))["status"].clone();
    until("the question is on the phones", || status()["asks"][0].is_object());
    says(json!({ "kind": "answered", "id": 7, "here": true, "result": { "decision": "accept" } }));

    let run = json!({ "do": "run", "session": id, "front": front()["front"],
                      "command": "codex/quit" });
    assert_eq!(call(&home, run, Some("quit"))["got"], "done");
    quit.recv_timeout(Duration::from_secs(5)).expect("Codex is told to quit");
    until("the phone has quit it", || opens().is_null());
}

/// Claude Code goes on while the main process is away for an update: a sentence, then a task is
/// ticked. The task's line was shown before, and the sentence must not get lost behind that.
#[test]
fn what_claude_code_wrote_while_the_main_process_was_away_is_shown() {
    let tool = |id: &str, name: &str, input: Value| {
        json!({ "type": "assistant", "uuid": format!("a{id}"), "message": { "content":
            [{ "type": "tool_use", "id": id, "name": name, "input": input }] } })
    };
    let result = |id: &str, result: Value| {
        json!({ "type": "user", "uuid": format!("r{id}"), "toolUseResult": result, "message":
            { "content": [{ "type": "tool_result", "tool_use_id": id, "content": "done" }] } })
    };
    let (claude, main) = StandIn::start(
        "away",
        &[
            asked("u1", "Do both"),
            tool("t1", "TaskCreate", json!({ "subject": "The tests" })),
            result("t1", json!({ "task": { "id": "1" } })),
        ],
    );
    let shows = |words: &str| Value::Array(claude.shown()).to_string().contains(words);
    until("the list of tasks is shown", || shows("The tests"));

    main.stop();
    claude.write(&[
        wrote("a2", "Tests pass, now the docs"),
        tool("t2", "TaskUpdate", json!({ "taskId": "1", "status": "completed" })),
        result("t2", json!({ "success": true })),
    ]);
    let _main = Main::start(&claude.home);
    until("what was written meanwhile is shown", || shows("Tests pass, now the docs"));
}

/// A message waits and is taken, both while the main process is away: it stands where it was
/// taken, behind what was written while it waited.
#[test]
fn a_message_that_waited_while_the_main_process_was_away_stands_where_it_was_taken() {
    let (claude, main) = StandIn::start("waited", &[asked("u1", "Do both")]);
    claude.until_shown("the first message is shown", "Do both");

    main.stop();
    claude.write(&[
        queue("enqueue", json!("and the docs")),
        wrote("a1", "Tests pass"),
        queue("dequeue", Value::Null),
        asked("u2", "and the docs"),
        wrote("a2", "Docs done"),
    ]);
    let _main = Main::start(&claude.home);
    claude.until_shown("what was written meanwhile is shown", "Docs done");
    let texts: Vec<Value> =
        claude.shown().iter().map(|item| item["what"]["text"].clone()).collect();
    assert_eq!(texts, ["Do both", "Tests pass", "and the docs", "Docs done"]);
}

fn queue(operation: &str, text: Value) -> Value {
    json!({ "type": "queue-operation", "operation": operation, "content": text,
            "timestamp": "2030-01-01T10:00:00.000Z" })
}

/// Two agents in one folder are told apart by what each was asked last, for as long as neither
/// works.
#[test]
fn an_agent_at_rest_says_what_it_was_asked_last() {
    let (claude, main) = StandIn::start("at-rest", &[asked("u1", "Make a file")]);
    let session = || status(&claude.home)[0]["session"].clone();
    let is = |state: &str, detail: &str| {
        let session = session();
        session["state"]["is"] == state && session["detail"] == detail
    };
    until("the message is named", || is("idle", "Make a file"));
    // Where the iPhone's list looks.
    assert_eq!(session()["line"], "Make a file");
    claude.write(&[asked("u2", "\n  Now another\nin the same folder")]);
    claude.hook(json!({ "hook_event_name": "UserPromptSubmit", "prompt": "Now another" }));
    until("it works", || is("working", ""));
    claude.write(&[wrote("a2", "Both are there")]);
    claude.hook(json!({ "hook_event_name": "Stop", "last_assistant_message": "Both are there" }));
    until("it has finished", || is("finished", "Now another"));
    main.stop();
    let _main = Main::start(&claude.home);
    until("the next one says the same", || is("finished", "Now another"));
}

/// An agent that ends its turn on a question in plain words waits for the person, and the list says
/// what it asks until they have looked or answered. The report of a helper begins a turn by itself.
#[test]
fn an_agent_at_rest_says_what_it_asks() {
    let (claude, main) = StandIn::start("asks", &[asked("u1", "Prepare the beta")]);
    let is = |state: &str, detail: &str| {
        let session = status(&claude.home)[0]["session"].clone();
        session["state"]["is"] == state && session["detail"] == detail
    };
    let turn = |id: &str, says: &str, writes: &str| {
        claude.write(&[asked(&format!("u{id}"), says)]);
        claude.hook(json!({ "hook_event_name": "UserPromptSubmit", "prompt": says }));
        until("it works", || is("working", ""));
        claude.write(&[wrote(&format!("a{id}"), writes)]);
        claude.hook(json!({ "hook_event_name": "Stop", "last_assistant_message": writes }));
    };
    let question = "May the beta start at noon?";
    turn("2", "Upload it", &format!("It is uploaded.\n\n{question}"));
    until("it asks", || is("finished", question));
    claude.home.holder_as_window(&claude.id).sender().unwrap().input(1, b"Yes").unwrap();
    until("somebody has typed at the desk", || is("idle", "Upload it"));
    turn("3", "Yes, at noon", "It starts at noon.");
    until("it has its answer", || is("finished", "Yes, at noon"));

    let question = "Shall I publish it?";
    turn("4", "Look it over", &format!("All is well.\n\n{question}"));
    until("it asks again", || is("finished", question));
    let report = "<task-notification>\n<summary>It has ended</summary>\n</task-notification>";
    turn("5", report, "The helper has ended.");
    claude.until_shown("it has said so", "The helper has ended.");
    until("its question still waits", || is("finished", question));
    main.stop();
    let main = Main::start(&claude.home);
    until("the next one says so too", || is("finished", question));
    call(&claude.home, json!({ "do": "seen", "session": claude.id }), None);
    until("somebody has looked", || is("idle", "Look it over"));
    main.stop();
    let _main = Main::start(&claude.home);
    until("the next one knows that", || is("idle", "Look it over"));
}

/// A question is open and a message waits behind it. Claude Code would run the message after the
/// Esc of Stop, and puts it back into its box once it is stopped again.
#[test]
fn a_message_that_waits_behind_a_question_does_not_run_after_stop() {
    let script = r#"
        stty raw -echo
        rule=$(printf '─%.0s' {1..40})
        box() {
            printf '\e[H\e[2JStopped\r\n%s\r\n❯ %s\r\n%s\r\n  manual mode on\r\n' "$rule" "$1" "$rule"
        }
        printf '\e[H\e[2J Do you want to proceed?\r\n 1. Yes\r\n 2. No\r\n'
        while key=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' ') && [ -n "$key" ]; do
            printf '%s ' "$key" >> keys
            case $key$ran in
                1b) ran=1; cat after-esc >> ../projects/work/conversation.jsonl; box "" ;;
                1b1) box "and the docs" ;;
                15*) box "" ;;
            esac
        done
    "#;
    let (claude, main) = StandIn::run("behind", script, &[asked("u1", "Do both")]);
    let interrupted = asked("u2", "[Request interrupted by user for tool use]");
    let after = [queue("dequeue", Value::Null), interrupted, asked("u3", "and the docs")];
    let after: Vec<String> = after.iter().map(|record| format!("{record}\n")).collect();
    let work = PathBuf::from(claude.home.work());
    std::fs::write(work.join("after-esc"), after.concat()).unwrap();
    claude.write(&[queue("enqueue", json!("and the docs"))]);
    claude.until_shown("it waits", "and the docs");

    let front = status(&claude.home)[0]["session"]["front"].clone();
    let stop = json!({ "do": "run", "session": claude.id, "front": front,
                       "command": "claude/stop" });
    assert_eq!(call(&claude.home, stop, Some("stop"))["got"], "done");
    let held = || {
        let shown = claude.shown();
        let mut rows = shown.iter().filter(|item| item["what"]["text"] == "and the docs");
        rows.next().is_some_and(|row| row["what"]["held"] == true) && rows.next().is_none()
    };
    until("it is held", held);
    // Esc twice, and on the words in the box Ctrl+U for each line they may have, and Ctrl+K. Not Ctrl+C, which
    // stops the agents in the background too.
    let keys = format!("1b 1b {}0b", "15 ".repeat(39));
    until("the box is emptied once", || {
        std::fs::read_to_string(work.join("keys")).unwrap().trim() == keys
    });
    main.stop();
    let _main = Main::start(&claude.home);
    until("it is held after a restart too", held);
}

/// Claude Code asks whether it may do something. Words typed then would answer that, so what a
/// phone queues waits with a row of its own, and comes once there is an answer: in its order, and
/// only once, also when Claude Code took it unseen. Stop holds it.
#[test]
fn what_is_queued_while_claude_code_asks_comes_after_the_answer() {
    // "y" at the desk closes the question. Then each line that is sent goes into the conversation.
    let script = r#"
        stty raw -echo
        rule=$(printf '─%.0s' {1..40})
        box() {
            printf '\e[H\e[2J%s\r\n❯ %s\r\n%s\r\n  manual mode on\r\n' "$rule" "$1" "$rule"
        }
        printf '\e[H\e[2J Do you want to proceed?\r\n 1. Yes\r\n 2. No\r\n'
        while key=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' ') && [ -n "$key" ]; do
            if [ -z "$answered" ]; then
                printf '%s ' "$key" >> keys
                [ "$key" != 79 ] || answered=1
            elif [ "$key" = 0d ]; then
                echo "$line" >> sent
                printf '{"type":"user","uuid":"%s","timestamp":"%s","message":{"content":"%s"}}\n' \
                    "sent$RANDOM" "$(date -u +%Y-%m-%dT%H:%M:%S.999Z)" "$line" >> ../projects/work/conversation.jsonl
                line=
            else
                line=$line$(printf "\\x$key")
            fi
            [ -z "$answered" ] || box "$line"
        done
    "#;
    for how in ["answered", "taken", "stopped"] {
        let (claude, main) =
            StandIn::run(&format!("later-{how}"), script, &[asked("u1", "Do both")]);
        claude.hook(json!({ "hook_event_name": "UserPromptSubmit", "prompt": "Do both" }));
        until("it works", || claude.works().0);
        let event = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash",
                            "tool_input": { "command": "make" }, "tool_use_id": "t1" });
        let file = |name: &str| {
            let path = Path::new(&claude.home.work()).join(name);
            std::fs::read_to_string(path).unwrap_or_default()
        };
        let ask = || {
            let answer = Socket::open(&claude.home).ask(json!({ "to": "status" }));
            answer["status"]["asks"][0].clone()
        };
        // Whether each waits, and whether it is held.
        let rows = || {
            let shown = claude.shown();
            let of = |text: &str| {
                let rows =
                    shown.iter().map(|item| &item["what"]).filter(|what| what["text"] == text);
                let is = |what: &Value, name: &str| what[name].as_bool().unwrap_or_default();
                rows.map(|what| (is(what, "queued"), is(what, "held"))).collect::<Vec<_>>()
            };
            [of("and the docs"), of("and the site")].concat()
        };
        std::thread::scope(|scope| {
            let asks = scope.spawn(|| claude.hook(event));
            until("it asks", || ask()["id"].is_string());
            let front = status(&claude.home)[0]["session"]["front"].clone();
            for text in ["and the docs", "and the site"] {
                let say = json!({ "do": "say", "session": claude.id, "front": front,
                                  "text": text, "when": "queue" });
                assert_eq!(call(&claude.home, say, Some(text))["got"], "done");
            }
            assert_eq!(rows(), [(true, false); 2]);
            // What a phone was told is done outlives a crash too.
            match how {
                "answered" => drop(main),
                _ => main.stop(),
            }
            if how == "taken" {
                let time = Command::new("date").args(["-u", "+%Y-%m-%dT%H:%M:%S.999Z"]).output();
                let mut taken = asked("u2", "and the docs");
                taken["timestamp"] = String::from_utf8(time.unwrap().stdout).unwrap().trim().into();
                claude.write(&[taken]);
            }
            let _main = Main::start(&claude.home);
            until("it asks again", || ask()["id"].is_string());
            assert_eq!(rows(), [(how != "taken", false), (true, false)]);

            if how == "stopped" {
                let stop = json!({ "do": "run", "session": claude.id, "front": front,
                                   "command": "claude/stop" });
                call(&claude.home, stop, Some("stop"));
                assert_eq!(rows(), [(true, true); 2]);
            }
            let id = ask()["id"].clone();
            let answer = json!({ "do": "answer", "ask": id, "answer": { "is": "allow" } });
            call(&claude.home, answer, Some("answer"));
            asks.join().unwrap();
            // The question is still on the screen.
            std::thread::sleep(Duration::from_secs(2));
            let escapes = if how == "stopped" { file("keys") } else { String::new() };
            assert_eq!(file("keys"), escapes.replace(|key| !"1b ".contains(key), ""));
            claude.home.type_into(&claude.id, "y");
            let sent = match how {
                "answered" => "and the docs\nand the site\n",
                "taken" => "and the site\n",
                _ => "",
            };
            until("what waited is sent", || file("sent") == sent);
            let waits = how == "stopped";
            until("the rows say so", || rows() == [(waits, waits); 2]);
        });
        let sent = file("sent");
        let _main = Main::start(&claude.home);
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(file("sent"), sent, "nothing is sent again");
    }
}

/// Claude Code ends while no main process is there, and another one starts. The first may have read
/// by then what waited in it, so the person has to look before that is sent again.
#[test]
fn what_waited_for_a_claude_code_that_has_ended_may_have_arrived() {
    let (claude, main) = StandIn::start("later-ended", &[asked("u1", "Do both")]);
    claude.write(&[queue("enqueue", json!("and the docs"))]);
    claude.until_shown("it waits", "and the docs");
    main.stop();
    claude.home.type_into(&claude.id, "\r");
    std::thread::sleep(Duration::from_secs(1));
    claude.home.type_into(&claude.id, "./claude script\r");
    std::thread::sleep(Duration::from_secs(1));
    let _main = Main::start(&claude.home);
    let note = "This message may not have arrived. Look before you send it again.";
    claude.until_shown("a note", note);
    std::thread::sleep(Duration::from_secs(1));
    let shown = claude.shown();
    let says = |text: &str| -> Vec<_> {
        shown.iter().map(|item| &item["what"]).filter(|what| what["text"] == text).collect()
    };
    assert_eq!(says(note).len(), 1, "{shown:?}");
    let rows = says("and the docs");
    assert_eq!(rows.len(), 1, "{shown:?}");
    assert_eq!((&rows[0]["queued"], &rows[0]["held"]), (&json!(false), &json!(false)));
}

/// It is only suspended meanwhile. What it took is still in it, so nobody is asked to send that
/// again.
#[test]
fn what_waits_in_a_claude_code_that_is_suspended_is_not_held() {
    let (claude, main) = StandIn::start("later-suspended", &[asked("u1", "Do both")]);
    claude.write(&[queue("enqueue", json!("and the docs"))]);
    claude.until_shown("it waits", "and the docs");
    main.stop();
    claude.home.type_into(&claude.id, "\x1a");
    std::thread::sleep(Duration::from_secs(1));
    let _main = Main::start(&claude.home);
    let kind = || status(&claude.home)[0]["session"]["kind"].clone();
    until("the shell is in front", || kind() == "shell");
    std::thread::sleep(Duration::from_secs(1));
    let shown = claude.shown();
    let row = shown.iter().find(|item| item["what"]["text"] == "and the docs").unwrap();
    assert_eq!((&row["what"]["queued"], &row["what"]["held"]), (&json!(true), &json!(false)));
}

/// Somebody kills the session's holder, and Claude Code with it. The list still says what the
/// conversation was about, for the row that offers to continue it.
#[test]
fn the_last_message_stays_in_the_list_when_the_holder_is_killed() {
    let (claude, _main) = StandIn::start("killed", &[asked("u1", "Make a file")]);
    let agent = || claude.home.list()["sessions"][0]["agent"].clone();
    until("it is written down", || agent()["said"] == "Make a file");
    let holder = claude.home.holder(&claude.id).info().unwrap().holder.to_string();
    assert!(Command::new("kill").args(["-9", &holder]).status().unwrap().success());
    let looks = Instant::now();
    while looks.elapsed() < Duration::from_secs(5) {
        let agent = agent();
        assert!(agent.is_null() || agent["said"] == "Make a file", "{agent}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(agent()["said"], "Make a file");
}

/// A command in the background has ended while Claude Code worked. The Esc of Stop makes it begin a
/// turn for that, which Stop ends too. At rest no Esc follows: two open a list there, in which the
/// next key can take back what Claude Code has done.
#[test]
fn stop_ends_the_turn_for_a_background_command_and_presses_nothing_at_rest() {
    let script = r#"
        stty raw -echo
        rule=$(printf '─%.0s' {1..40})
        prompt() { printf '\e[H\e[2J%s\r\n❯\r\n%s\r\n  manual mode on%s\r\n' "$rule" "$rule" "$1"; }
        prompt ' · esc to interrupt'
        while key=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' ') && [ -n "$key" ]; do
            printf '%s ' "$key" >> keys
            case $key$ran in
                1b) ran=1; cat news >> ../projects/work/conversation.jsonl ;;
                1b1) ran=2; cat stopped >> ../projects/work/conversation.jsonl; prompt '' ;;
            esac
        done
    "#;
    let (claude, _main) = StandIn::run("news", script, &[asked("u1", "Build it")]);
    let prompted = |text: &str| {
        let event = json!({ "hook_event_name": "UserPromptSubmit", "prompt": text });
        claude.hook(event);
    };
    let work = PathBuf::from(claude.home.work());
    let news = "<task-notification>\n<summary>It has ended</summary>\n</task-notification>";
    let stopped = |uuid: &str| asked(uuid, "[Request interrupted by user]");
    let after = format!("{}\n{}\n", stopped("u2"), asked("u3", news));
    std::fs::write(work.join("news"), after).unwrap();
    std::fs::write(work.join("stopped"), format!("{}\n", stopped("u4"))).unwrap();
    // A subagent keeps it busy, also at rest.
    claude.says_it_is("busy");
    prompted("Build it");
    until("it works", || claude.works() == (true, true));

    let keys = || std::fs::read_to_string(work.join("keys")).unwrap_or_default();
    let front = status(&claude.home)[0]["session"]["front"].clone();
    let stop = json!({ "do": "run", "session": claude.id, "front": front,
                       "command": "claude/stop" });
    std::thread::scope(|scope| {
        let tapped = scope.spawn(|| call(&claude.home, stop, Some("stop")));
        until("Stop has begun", || keys().starts_with("1b"));
        (0..3).for_each(|_| prompted(news));
        assert_eq!(tapped.join().unwrap()["got"], "done");
    });
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(keys().trim(), "1b 1b");
}

/// A long reply has no hooks before its end, so only what Claude Code says below its prompt tells
/// that it works. What it writes down about itself is busy too while only a subagent works.
#[test]
fn a_new_main_process_knows_whether_claude_code_works() {
    let script = r#"
        rule=$(printf '\342\224\200%.0s' $(seq 40))
        prompt() {
            printf '\033[2J\033[H%s\r\n\342\235\257 %s\r\n%s\r\n' "$rule" "$2" "$rule"
            printf '  \342\217\270 manual mode on%b\r\n' "$1"
        }
        prompt ' \302\267 esc to interrupt'; read -r line
        prompt '' 'and then'; read -r line
        prompt ' \302\267 ? for shortcuts'; read -r line
    "#;
    let (claude, main) = StandIn::run("works", script, &[asked("u1", "Write a long text")]);
    let hook = |name: &str| {
        claude.hook(json!({ "hook_event_name": name }));
    };
    claude.says_it_is("busy");
    hook("UserPromptSubmit");
    until("it works", || claude.works() == (true, true));

    main.stop();
    let main = Main::start(&claude.home);
    until("it still works", || claude.works() == (true, true));

    // With a half line of the desk's in its prompt, it doesn't say there that it works.
    claude.home.type_into(&claude.id, "\r");
    main.stop();
    let main = Main::start(&claude.home);
    until("it works behind a half line", || claude.works() == (true, true));
    let looks = Instant::now();
    while looks.elapsed() < Duration::from_secs(4) {
        assert_eq!(claude.works(), (true, true), "a half line stands in the prompt");
        std::thread::sleep(Duration::from_millis(100));
    }

    // It has answered, and somebody's own hook takes its time.
    let mut answer = wrote("a1", "That was it");
    answer["message"]["stop_reason"] = "end_turn".into();
    claude.write(&[answer]);
    claude.until_shown("the answer is there", "That was it");
    hook("Stop");
    claude.write(&[json!({ "type": "system", "subtype": "stop_hook_summary" })]);
    let rests = |claude: &StandIn, why: &str| {
        until("it has finished", || claude.works() == (false, false));
        let looks = Instant::now();
        while looks.elapsed() < Duration::from_secs(3) {
            assert_eq!(claude.works(), (false, false), "{why}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    rests(&claude, "only a hook runs");

    // The next turn ends while the main process is away, and its subagent goes on.
    claude.write(&[asked("u2", "And another")]);
    hook("UserPromptSubmit");
    until("it works again", || claude.works() == (true, true));
    claude.home.type_into(&claude.id, "\r");
    main.stop();
    let _main = Main::start(&claude.home);
    claude.until_shown("the conversation is there", "And another");
    rests(&claude, "only a subagent works");
}

/// `/goal` and other Stop hooks of the person's own send Claude on. The phones hear that it has
/// finished once, when it has: each "finished" rings them.
#[test]
fn claude_code_has_not_finished_while_a_stop_hook_sends_it_on() {
    // Its prompt, and below it that it works.
    let script = r#"
        rule=$(printf '\342\224\200%.0s' $(seq 40))
        printf '\033[2J\033[H%s\r\n\342\235\257\r\n%s\r\n  esc to interrupt\r\n' "$rule" "$rule"
        read -r line
    "#;
    let (claude, main) = StandIn::run("goal", script, &[asked("u1", "Do it all")]);
    let hook = |name: &str| {
        claude.hook(json!({ "hook_event_name": name }));
    };
    let state = || status(&claude.home)[0]["session"]["state"]["is"].clone();
    let holds = |why: &str| {
        let looks = Instant::now();
        while looks.elapsed() < Duration::from_secs(2) {
            assert_eq!(state(), "working", "{why}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    claude.says_it_is("busy");
    hook("UserPromptSubmit");
    until("it works", || state() == "working");

    hook("Stop");
    holds("its hooks run");
    let feedback = json!({ "type": "user", "isMeta": true, "uuid": "u2", "message":
        { "content": "Stop hook feedback:\nnot yet" } });
    let summary = json!({ "type": "system", "subtype": "stop_hook_summary" });
    claude.write(&[feedback.clone(), summary.clone()]);
    holds("a hook has sent it on");

    let mut answer = wrote("a2", "All done");
    answer["message"]["stop_reason"] = "end_turn".into();
    claude.write(&[answer]);
    hook("Stop");
    holds("its hooks run again");
    claude.write(std::slice::from_ref(&summary));
    until("it has finished", || state() == "finished");

    // A later round can end in an error of the service, which is for `StopFailure` to say.
    claude.write(&[asked("u3", "Once more")]);
    hook("UserPromptSubmit");
    until("it works again", || state() == "working");
    hook("Stop");
    claude.write(&[feedback, summary.clone()]);
    holds("sent on");
    let mut broke = wrote("a3", "Overloaded");
    broke["isApiErrorMessage"] = true.into();
    claude.write(&[broke]);
    holds("StopFailure has not said it yet");
    hook("StopFailure");
    let failed = || status(&claude.home)[0]["session"]["state"]["failed"] == true;
    until("it has failed", failed);

    // A kr that starts anew while the hooks run still knows what it waits for.
    claude.write(&[asked("u4", "And again")]);
    hook("UserPromptSubmit");
    until("it works once more", || state() == "working");
    hook("Stop");
    // Until it is saved.
    std::thread::sleep(Duration::from_secs(5));
    main.stop();
    claude.write(&[summary]);
    let _main = Main::start(&claude.home);
    until("it has finished after the restart", || state() == "finished");
}

/// The reply may name no file: the script that made it does. What another program puts into the
/// folder meanwhile stays off the phone, also when Claude looks at it.
#[test]
fn what_a_script_of_claudes_made_is_shown_and_nothing_of_others() {
    let (claude, main) = StandIn::start("made", &[asked("u1", "Draw me a chart")]);
    let folder = claude.home.0.join("project");
    std::fs::create_dir(&folder).unwrap();
    let write = |name: &str| std::fs::write(folder.join(name), "x").unwrap();
    let hook = |name: &str, tool: &str, input: Value| {
        claude.hook(json!({ "hook_event_name": name, "tool_name": tool, "tool_input": input,
                            "tool_use_id": "t", "cwd": folder }));
    };
    hook("UserPromptSubmit", "", Value::Null);
    let script = json!({ "file_path": folder.join("plot.py"),
                         "content": "plt.savefig('chart.png')\nrows.to_csv('data.csv')\n" });
    hook("PreToolUse", "Write", script.clone());
    std::fs::write(folder.join("plot.py"), script["content"].as_str().unwrap()).unwrap();
    hook("PostToolUse", "Write", script);
    for name in ["chart.png", "data.csv", "holiday.7z", "photos.zip"] {
        write(name);
    }
    // No agent is quicker to name what it has just seen.
    std::thread::sleep(Duration::from_millis(300));
    let look = json!({ "command": "python3 plot.py; ls -la; unzip -l photos.zip" });
    hook("PreToolUse", "Bash", look.clone());
    hook("PostToolUse", "Bash", look);
    claude.write(&[wrote("a1", "The chart is ready.")]);
    claude.until_shown("the reply is shown", "The chart is ready.");
    hook("Stop", "", Value::Null);

    let files = || -> Vec<Value> {
        let shown = claude.shown();
        let files = shown.iter().filter(|item| item["what"]["is"] == "file");
        files.map(|item| item["what"]["file"]["name"].clone()).collect()
    };
    until("both files are shown", || files().len() >= 2);
    assert_eq!(files(), ["chart.png", "data.csv"]);

    // The edit doesn't say chart.png, and only that is made anew.
    claude.write(&[asked("u2", "Make the bars blue")]);
    hook("UserPromptSubmit", "", Value::Null);
    let edit = json!({ "file_path": folder.join("plot.py"), "old_string": "red",
                       "new_string": "blue" });
    hook("PreToolUse", "Edit", edit.clone());
    hook("PostToolUse", "Edit", edit);
    let run = json!({ "command": "python3 plot.py" });
    hook("PreToolUse", "Bash", run.clone());
    for name in ["chart.png", "holiday.7z", "photos.zip"] {
        write(name);
    }
    hook("PostToolUse", "Bash", run);
    claude.write(&[wrote("a2", "They are blue now.")]);
    claude.until_shown("the second reply is shown", "They are blue now.");
    hook("Stop", "", Value::Null);
    until("the new chart is shown", || files().len() >= 3);
    assert_eq!(files(), ["chart.png", "data.csv", "chart.png"]);

    // An update comes while a command runs.
    let now = Command::new("date").args(["-u", "+%Y-%m-%dT%H:%M:%SZ"]).output().unwrap().stdout;
    let mut third = asked("u3", "Make it a report");
    third["timestamp"] = json!(String::from_utf8(now).unwrap().trim());
    claude.write(&[third]);
    hook("UserPromptSubmit", "", Value::Null);
    let make = json!({ "command": "pandoc notes.txt -o report.pdf" });
    hook("PreToolUse", "Bash", make.clone());
    main.stop();
    let _main = Main::start(&claude.home);
    until("it is followed again", || status(&claude.home)[0]["session"]["app"] == "claude");
    write("report.pdf");
    write("holiday.7z");
    hook("PostToolUse", "Bash", make);
    claude.write(&[wrote("a3", "Done.")]);
    claude.until_shown("the third reply is shown", "Done.");
    hook("Stop", "", Value::Null);
    until("the report is shown", || files().len() >= 4);
    assert_eq!(files()[3], "report.pdf");
}

/// A message that waited goes in as soon as the turn is over. What that turn made still stands above
/// it.
#[test]
fn the_cards_of_a_turn_stand_above_the_message_that_waited() {
    let (claude, _main) = StandIn::start("waited", &[]);
    let folder = claude.home.0.join("project");
    std::fs::create_dir(&folder).unwrap();
    let hook = |name: &str, tool: &str, input: Value| {
        claude.hook(json!({ "hook_event_name": name, "tool_name": tool, "tool_input": input,
                            "tool_use_id": "t", "cwd": folder }));
    };
    claude.write(&[asked("u0", "Draw chart 0")]);
    hook("UserPromptSubmit", "", Value::Null);
    let rounds = 6;
    for n in 0..rounds {
        // Long enough that a look at all that it names takes its time.
        let names: Vec<_> = (0..4000).map(|other| format!("none-{n}-{other}.png")).collect();
        let command = format!("python3 plot.py chart-{n}.png {}", names.join(" "));
        let run = json!({ "command": command });
        hook("PreToolUse", "Bash", run.clone());
        std::fs::write(folder.join(format!("chart-{n}.png")), "x").unwrap();
        hook("PostToolUse", "Bash", run);
        let ready = format!("Chart {n} is ready.");
        claude.write(&[wrote(&format!("a{n}"), &ready)]);
        claude.until_shown("the reply is shown", &ready);
        hook("Stop", "", Value::Null);
        claude.write(&[asked(&format!("u{}", n + 1), &format!("Draw chart {}", n + 1))]);
        hook("UserPromptSubmit", "", Value::Null);
    }
    claude.until_shown("the last message is shown", &format!("Draw chart {rounds}"));
    let text = |item: &Value| {
        let what = &item["what"];
        what["text"].as_str().or(what["file"]["name"].as_str()).map(str::to_owned)
    };
    let shown = || claude.shown().iter().filter_map(text).collect::<Vec<_>>();
    until("all cards are there", || {
        shown().iter().filter(|text| text.ends_with(".png")).count() == rounds
    });
    let shown = shown();
    let place = |text: String| shown.iter().position(|shown| *shown == text);
    let is_late =
        |n: &usize| place(format!("chart-{n}.png")) > place(format!("Draw chart {}", n + 1));
    // On a very busy computer the plugin can still be at an earlier hook, and reads the message there.
    assert!((0..rounds).filter(is_late).count() <= 1, "{shown:?}");
}

/// A busy computer can hold up the main process for a second, and an update puts another one in its
/// place. What Claude Code asks just then still comes to the phones.
#[test]
fn a_question_waits_for_a_main_process_that_is_slow_or_away() {
    let (claude, main) = StandIn::start("slow", &[asked("u1", "Make two files")]);
    claude.until_shown("the message is shown", "Make two files");
    let ask = |command: &str| {
        let event = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash",
                            "tool_input": { "command": command }, "cwd": claude.home.work(),
                            "session_id": "s", "transcript_path": claude.transcript });
        let mut hook = claude.home.kr(&["hook", "claude"]);
        hook.env("KR_SESSION", &claude.id).env("CLAUDE_PID", claude.pid.to_string());
        hook.env_remove("CLAUDE_CODE_ENTRYPOINT").env("CLAUDE_CONFIG_DIR", &claude.home.0);
        let mut hook = hook.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        hook.stdin.take().unwrap().write_all(event.to_string().as_bytes()).unwrap();
        hook
    };
    let is_asked = |command: &str| {
        let status = Socket::open(&claude.home).ask(json!({ "to": "status" }))["status"].take();
        // Why it is asked may stand below the command.
        let is =
            |ask: &Value| ask["what"]["detail"].as_str().unwrap_or_default().starts_with(command);
        status["asks"].as_array().unwrap().iter().any(is)
    };
    let signal = |signal: &str| {
        let sent = Command::new("kill").args([signal, &main.0.id().to_string()]).status();
        assert!(sent.unwrap().success());
    };
    signal("-STOP");
    let mut first = ask("touch one");
    std::thread::sleep(Duration::from_secs(1));
    signal("-CONT");
    until("the first question is on the phones", || is_asked("touch one"));
    first.kill().unwrap();
    first.wait().unwrap();

    main.stop();
    let mut second = ask("touch two");
    std::thread::sleep(Duration::from_secs(1));
    let _main = Main::start(&claude.home);
    until("the second question is on the phones", || is_asked("touch two"));
    second.kill().unwrap();
    second.wait().unwrap();
}

/// A conversation of weeks that is opened again has so many items that the plugin asks for more at
/// once than for anything else.
#[test]
fn a_long_conversation_comes_in_one_go() {
    let said = |number| {
        [
            asked(&format!("u{number}"), &format!("Question {number}")),
            wrote(&format!("a{number}"), &format!("Answer {number}")),
        ]
    };
    let records: Vec<Value> = (0..1500).flat_map(said).collect();
    let (claude, _main) = StandIn::start("weeks", &records);
    claude.until_shown("its end is shown", "Answer 1499");
    let log = std::fs::read_to_string(claude.home.0.join("kr.log")).unwrap();
    assert!(!log.contains("the plugin claude ended"), "{log}");
}

/// A reply with the same words as one that was shown while it was written is another reply.
#[test]
fn the_same_words_again_after_a_restart_are_another_reply() {
    let (claude, main) = StandIn::start("again", &[asked("u1", "Say it twice")]);
    claude.until_shown("the first message is shown", "Say it twice");
    claude.hook(json!({ "hook_event_name": "MessageDisplay", "message_id": "m1",
                        "index": 0, "delta": "Done.", "final": true }));
    claude.until_shown("the reply is shown as it is written", "Done.");
    claude.write(&[wrote("a1", "Done."), wrote("a2", "Once more")]);
    claude.until_shown("the transcript is read", "Once more");

    main.stop();
    claude.write(&[wrote("a3", "Done."), wrote("a4", "That was twice")]);
    let _main = Main::start(&claude.home);
    claude.until_shown("what was written meanwhile is shown", "That was twice");
    let texts: Vec<Value> =
        claude.shown().iter().map(|item| item["what"]["text"].clone()).collect();
    assert_eq!(texts, ["Say it twice", "Done.", "Once more", "Done.", "That was twice"]);
}

/// Of a very long conversation that is opened again, a phone gets the last thousand rows, and reads
/// where the ones before them are.
#[test]
fn the_start_of_a_long_conversation_is_said_to_be_in_the_terminal() {
    let rows: Vec<Value> =
        (0..1010).map(|n| wrote(&format!("a{n}"), &format!("Row {n}"))).collect();
    let (claude, _main) = StandIn::start("reopened", &rows);
    claude.until_shown("the end is shown", "Row 1009");
    let mut all: Vec<Value> = Vec::new();
    let mut before = 1u64 << 62;
    loop {
        let older = json!({ "do": "older", "session": claude.id, "before": before, "limit": 500 });
        let got = call(&claude.home, older, None);
        all.splice(0..0, got["items"].as_array().unwrap().iter().cloned());
        if got["older"] != true {
            break;
        }
        before = all[0]["place"].as_u64().unwrap();
    }
    let texts: Vec<&str> = all.iter().filter_map(|item| item["what"]["text"].as_str()).collect();
    assert_eq!(texts[..2], ["Older messages are only in Terminal.", "Row 10"]);
    assert_eq!(texts.len(), 1001);
}

/// A hook of the person's own may rewrite a command before Claude Code asks about it. The question
/// is about that call all the same, and leaves the phone once the call runs.
#[test]
fn a_question_about_a_rewritten_command_is_over_once_it_runs() {
    let (claude, _main) = StandIn::start("rewritten", &[asked("u1", "Make a file")]);
    let call = |name: &str, command: &str| {
        json!({ "hook_event_name": name, "tool_name": "Bash", "tool_use_id": "t1",
                "tool_input": { "command": command }, "session_id": "s",
                "transcript_path": claude.transcript })
    };
    claude.hook(call("PreToolUse", "touch one"));
    let mut hook = claude.home.kr(&["hook", "claude"]);
    hook.env("KR_SESSION", &claude.id);
    hook.env_remove("CLAUDE_PID").env_remove("CLAUDE_CODE_ENTRYPOINT");
    let mut hook = hook.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let request = call("PermissionRequest", "touch two").to_string();
    hook.stdin.take().unwrap().write_all(request.as_bytes()).unwrap();
    let waits = || status(&claude.home)[0]["session"]["state"]["is"] == "needs_you";
    until("the phone is asked", waits);

    claude.write(&[json!({ "type": "call-started", "toolUseId": "t1" })]);
    until("the question is over", || !waits());
    assert!(hook.wait().unwrap().success());
}

/// A hook of the person's own may allow a command, which then runs at once. While the desk's dialog
/// is looked for, which never comes, the command may even end.
#[test]
fn a_command_that_runs_already_is_not_asked_about() {
    let (claude, _main) = StandIn::start("allowed", &[asked("u1", "Make a file")]);
    for (id, ends) in [("t1", true), ("t2", false)] {
        let call = |name: &str| {
            json!({ "hook_event_name": name, "tool_name": "Bash", "tool_use_id": id,
                    "tool_input": { "command": "touch one" }, "session_id": "s",
                    "transcript_path": claude.transcript })
        };
        claude.hook(call("PreToolUse"));
        let mut hook = claude.home.kr(&["hook", "claude"]);
        hook.env("KR_SESSION", &claude.id);
        hook.env_remove("CLAUDE_PID").env_remove("CLAUDE_CODE_ENTRYPOINT");
        let mut hook = hook.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        let request = call("PermissionRequest").to_string();
        hook.stdin.take().unwrap().write_all(request.as_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        match ends {
            true => claude.hook(call("PostToolUse")),
            false => claude.write(&[json!({ "type": "call-started", "toolUseId": id })]),
        }
        let looks = Instant::now();
        while looks.elapsed() < Duration::from_secs(2) {
            let state = status(&claude.home)[0]["session"]["state"]["is"].clone();
            assert_ne!(state, "needs_you", "{id}");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(hook.wait().unwrap().success());
    }
}

/// Claude Code ends a hook that has waited as long as it may, and leaves its dialog open. That
/// is no answer from anybody.
#[test]
fn a_question_that_waited_a_day_was_not_denied() {
    let (claude, _main) = StandIn::start("day", &[asked("u1", "Make a file")]);
    let request = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash",
        "tool_input": { "command": "touch one" }, "session_id": "s",
        "transcript_path": claude.transcript });
    // What `kr hook` says, but it has waited since 1970.
    let about = json!({ "id": "day", "name": "PermissionRequest", "pid": claude.pid, "since": 0,
                        "waits": true });
    let mut hook = Socket::open(&claude.home);
    let hello = json!({ "to": "hook", "agent": "claude", "session": claude.id, "id": "day",
                        "event": request, "about": about });
    hook.0.write_all(&kr_wire::frame(&hello)).unwrap();
    until("the phone is asked", || {
        status(&claude.home)[0]["session"]["state"]["is"] == "needs_you"
    });

    drop(hook);
    let reply = || {
        let asked = claude.shown().into_iter().find(|item| item["what"]["is"] == "asked");
        asked.and_then(|item| item["what"]["reply"].as_str().map(str::to_owned))
    };
    until("the question is over", || reply().is_some());
    assert_eq!(reply().unwrap(), "Not answered");
}

/// A `kr hook` that waits while a version from before plugins is updated goes on running, and asks
/// the new main process as it always did: with its process and the folder in the event.
#[test]
fn a_hook_from_before_plugins_still_gets_its_answer() {
    let (claude, main) = StandIn::start("before", &[asked("u1", "Make a file")]);
    main.stop();
    let _main = Main::start(&claude.home);
    let event = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash",
        "tool_input": { "command": "touch one" }, "tool_use_id": "t1", "session_id": "s",
        "transcript_path": claude.transcript, "kr_pid": claude.pid.to_string(),
        "kr_config": claude.home.0 });
    let mut hook = Socket::open(&claude.home);
    let hello = json!({ "to": "hook", "agent": "claude", "session": claude.id, "id": "old",
                        "event": event });
    hook.0.write_all(&kr_wire::frame(&hello)).unwrap();
    let ask = || {
        let answer = Socket::open(&claude.home).ask(json!({ "to": "status" }));
        answer["status"]["asks"][0]["id"].clone()
    };
    until("the phone is asked", || ask().is_string());
    let answer = json!({ "do": "answer", "ask": ask(), "answer": { "is": "allow" } });
    call(&claude.home, answer, Some("answer"));
    let printed = hook.hear();
    assert_eq!(printed["from"], "print");
    assert_eq!(printed["value"]["hookSpecificOutput"]["decision"]["behavior"], "allow");
}

/// In a pane of tmux, Claude Code isn't what the session's terminal shows, and there may be two of
/// them. What they ask reaches the phone all the same, and their hooks take its answers.
#[test]
fn what_claude_code_asks_from_a_pane_is_answered_on_a_phone() {
    let home = Home::new("panes");
    let _main = Main::start(&home);
    let id = start(&home, "one");
    let mut other = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let hook = |pid: u32, folder: &str, mut event: Value| {
        event["cwd"] = folder.into();
        let mut hook = home
            .kr(&["hook", "claude"])
            .env("KR_SESSION", &id)
            .env("CLAUDE_PID", pid.to_string())
            .env("CLAUDE_CONFIG_DIR", home.0.join(".claude"))
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        hook.stdin.take().unwrap().write_all(event.to_string().as_bytes()).unwrap();
        hook
    };
    let printed = |hook: std::process::Child| {
        String::from_utf8(hook.wait_with_output().unwrap().stdout).unwrap()
    };
    let asks = || {
        let answer = Socket::open(&home).ask(json!({ "to": "status" }));
        answer["status"]["asks"].as_array().unwrap().clone()
    };
    let answer = |name: &str, answer: Value| {
        let asks = asks();
        let ask = asks.iter().find(|ask| ask["app_name"] == name).unwrap();
        call(&home, json!({ "do": "answer", "ask": ask["id"], "answer": answer }), None)
    };
    let transcript = PathBuf::from(home.work()).join("pane.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let run = |name: &str, command: &str| {
        json!({ "hook_event_name": name, "tool_name": "Bash", "tool_use_id": command,
                "tool_input": { "command": command }, "permission_suggestions": [{}],
                "transcript_path": transcript })
    };
    let me = std::process::id();

    let start = json!({ "hook_event_name": "SessionStart", "source": "startup" });
    assert!(printed(hook(me, "/w/shop", start)).contains("both places"));
    let first = hook(me, "/w/shop", run("PermissionRequest", "make"));
    let options = json!([{ "label": "Tea" }, { "label": "Coffee" }]);
    let questions = json!([{ "question": "Tea or coffee?", "options": options }]);
    let second = json!({ "hook_event_name": "PermissionRequest", "tool_name": "AskUserQuestion",
                         "tool_input": { "questions": questions } });
    let second = hook(other.id(), "/w/blog", second);
    until("both ask", || asks().len() == 2);

    let replies = json!([{ "question": "0", "choices": ["Coffee"] }]);
    let coffee = json!({ "is": "replies", "replies": replies });
    assert_eq!(answer("Claude Code in blog", coffee)["got"], "done");
    assert!(printed(second).contains(r#""Tea or coffee?":"Coffee""#));
    assert_eq!(answer("Claude Code in shop", json!({ "is": "allow" }))["got"], "done");
    assert!(printed(first).contains(r#""behavior":"allow""#));

    // Somebody says yes at the computer, and the command runs.
    let mut third = hook(me, "/w/shop", run("PermissionRequest", "make install"));
    until("it asks", || asks().len() == 1);
    printed(hook(me, "/w/shop", run("PostToolUse", "make install")));
    until("nothing is asked any more", || asks().is_empty());
    third.kill().unwrap();
    third.wait().unwrap();

    // The same for one that takes long: only the transcript says that it has begun.
    printed(hook(me, "/w/shop", run("PreToolUse", "make all")));
    let mut long = hook(me, "/w/shop", run("PermissionRequest", "make all"));
    until("it asks", || asks().len() == 1);
    let began = json!({ "type": "call-started", "toolUseId": "make all" });
    std::fs::write(&transcript, format!("{began}\n")).unwrap();
    until("the question is over", || asks().is_empty());
    assert!(long.wait().unwrap().success());

    // And one that a hook of the person's own allows never comes to a phone.
    printed(hook(me, "/w/shop", run("PreToolUse", "make test")));
    let mut allowed = hook(me, "/w/shop", run("PermissionRequest", "make test"));
    let began = json!({ "type": "call-started", "toolUseId": "make test" });
    let mut file = std::fs::OpenOptions::new().append(true).open(&transcript).unwrap();
    writeln!(file, "{began}").unwrap();
    let looks = Instant::now();
    while looks.elapsed() < Duration::from_secs(1) {
        assert!(asks().is_empty());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(allowed.wait().unwrap().success());

    // It is killed while it waits.
    let mut fourth = hook(other.id(), "/w/blog", run("PermissionRequest", "make clean"));
    until("it asks", || asks().len() == 1);
    other.kill().unwrap();
    other.wait().unwrap();
    until("its question is gone with it", || asks().is_empty());
    fourth.kill().unwrap();
    fourth.wait().unwrap();
}

/// One left arrow moves a conversation into Claude Code's background service. What it asks there
/// reaches a phone while a Claude Code shows it, when that is closed, and when another one opens it.
#[test]
fn what_the_background_asks_is_answered_on_a_phone_whoever_shows_it() {
    let shows = "printf '\\e[H\\e[2J──── Tests ─'; read -r line; :";
    let (claude, _main) = StandIn::run("background", shows, &[asked("u1", "Make a file")]);
    let home = &claude.home;
    let mut behind = std::process::Command::new("sleep").arg("120").spawn().unwrap();
    let writes_down = |pid: u32, about: Value| {
        std::fs::create_dir_all(home.0.join("sessions")).unwrap();
        std::fs::write(home.0.join(format!("sessions/{pid}.json")), about.to_string()).unwrap();
    };
    writes_down(claude.pid, json!({ "name": "Tests", "parkedJobId": "job" }));
    writes_down(behind.id(), json!({ "name": "Tests", "jobId": "job", "cwd": "/w/shop" }));
    let asks_for = |command: &str| {
        let mut hook = home.kr(&["hook", "claude"]);
        hook.env("KR_SESSION", &claude.id).env("CLAUDE_PID", behind.id().to_string());
        hook.env("CLAUDE_CONFIG_DIR", &home.0).env_remove("CLAUDE_CODE_ENTRYPOINT");
        let mut hook = hook.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let event = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash",
            "tool_input": { "command": command }, "session_id": "s", "cwd": "/w/shop",
            "transcript_path": claude.transcript });
        hook.stdin.take().unwrap().write_all(event.to_string().as_bytes()).unwrap();
        hook
    };
    let is_by_itself = |ask: &Value| ask["app_name"] == "Claude Code in shop";
    // Whose question the phone has, once it has the only one.
    let asked = |by_itself: Option<bool>| {
        let mut found = Value::Null;
        until("one question", || {
            let answer = Socket::open(home).ask(json!({ "to": "status" }));
            let asks = answer["status"]["asks"].as_array().unwrap().clone();
            found = asks.first().cloned().unwrap_or_default();
            asks.len() == 1 && by_itself.is_none_or(|wanted| is_by_itself(&found) == wanted)
        });
        found
    };
    let allow = |ask: Value, hook: std::process::Child| {
        let answer = json!({ "do": "answer", "ask": ask["id"], "answer": { "is": "allow" } });
        assert_eq!(call(home, answer, None)["got"], "done");
        let printed = String::from_utf8(hook.wait_with_output().unwrap().stdout).unwrap();
        assert!(printed.contains(r#""behavior":"allow""#), "{printed}");
    };

    // The Claude Code that shows it is closed while the question is open.
    let hook = asks_for("make");
    asked(Some(false));
    home.type_into(&claude.id, "\r");
    until("the shell is back", || status(home)[0]["session"]["app"] != "claude");
    allow(asked(Some(true)), hook);
    // Nobody shows it.
    let hook = asks_for("make docs");
    allow(asked(Some(true)), hook);
    // Another one opens it, and writes nothing down about that: only the name on its screen tells.
    home.type_into(&claude.id, "./claude script\r");
    until("it is in front", || status(home)[0]["session"]["app"] == "claude");
    let shown = (0..4).any(|_| {
        let hook = asks_for("make install");
        let ask = asked(None);
        let by_itself = is_by_itself(&ask);
        allow(ask, hook);
        // This one came before that name was seen. The process counts as a stranger for two seconds.
        if by_itself {
            std::thread::sleep(Duration::from_millis(2500));
        }
        !by_itself
    });
    assert!(shown, "nobody shows it");
    behind.kill().unwrap();
    behind.wait().unwrap();
}

/// What Claude Code asks before its first hook waits under one id: under a new one after a
/// restart, every phone would ring for it a second time.
#[test]
fn what_claude_code_asks_at_its_start_keeps_its_id_over_a_restart() {
    let trust = "Trust this folder?\\r\\n\\r\\n /tmp/x\\r\\n\\r\\n Yes, I trust this folder\\r\\n \
                 enter to confirm";
    let style = "Choose the text style\\r\\n 1. Dark\\r\\n enter to continue";
    for (name, dialog) in [("trust", trust), ("style", style)] {
        let home = Home::new(name);
        let main = Main::start(&home);
        let id = start(&home, "one");
        std::os::unix::fs::symlink("/bin/bash", Path::new(&home.work()).join("claude")).unwrap();
        let script = format!("printf '\\e[H\\e[2J {dialog}\\r\\n'; read -r line");
        std::fs::write(Path::new(&home.work()).join("script"), script).unwrap();
        home.type_into(&id, "./claude script\r");
        let asked = |home: &Home| {
            let answer = Socket::open(home).ask(json!({ "to": "status" }));
            answer["status"]["asks"][0]["id"].as_str().map(str::to_owned)
        };
        until("it is asked", || asked(&home).is_some());
        let first = asked(&home);
        // Until it is saved: a second after the last change, and no sooner than three after the
        // save before.
        std::thread::sleep(Duration::from_secs(5));
        main.stop();
        let _main = Main::start(&home);
        until("it is asked again", || asked(&home).is_some());
        assert_eq!(asked(&home), first, "{name}");
    }
}

#[test]
fn a_hook_never_holds_up_its_agent() {
    let home = Home::new("hook");
    let hook = |session: &str, event: &str| {
        let start = Instant::now();
        let mut hook = home
            .kr(&["hook", "claude"])
            .env("KR_SESSION", session)
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        hook.stdin.take().unwrap().write_all(event.as_bytes()).unwrap();
        let out = hook.wait_with_output().unwrap();
        assert!(out.status.success());
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        String::from_utf8(out.stdout).unwrap()
    };
    let (stop, begins) = (r#"{"hook_event_name":"Stop"}"#, r#"{"hook_event_name":"SessionStart"}"#);
    let asks = r#"{"hook_event_name":"PreToolUse","tool_name":"mcp__pushary__ask_user"}"#;
    // With no main process, and it doesn't start one.
    assert_eq!(hook("nobody", stop), "");
    assert_eq!(hook("nobody", begins), "");
    assert!(!home.0.join("run/main").exists());
    let _main = Main::start(&home);
    // In a session that is over, no question reaches a phone. So the agent isn't told that they
    // do, and may ask in another way.
    for event in [stop, begins, asks] {
        assert_eq!(hook("nobody", event), "");
    }
    let id = start(&home, "five");
    assert_eq!(hook(&id, stop), "");
    assert!(hook(&id, begins).contains("AskUserQuestion"));
    assert!(hook(&id, asks).contains("deny"));
}

/// What `kr` said, and whether it succeeded.
fn said(home: &Home, args: &[&str]) -> (bool, String) {
    let run = home.kr(args).stdin(Stdio::null()).output().unwrap();
    let words = String::from_utf8_lossy(&run.stdout) + String::from_utf8_lossy(&run.stderr);
    (run.status.success(), words.into_owned())
}

/// `kr start` and a window leave a main process of its own behind, also when a test fails.
struct Stopped<'a>(&'a Home);

impl Drop for Stopped<'_> {
    fn drop(&mut self) {
        let _ = self.0.kr(&["stop"]).output();
    }
}

#[test]
fn kr_stop_keeps_it_off_until_kr_start() {
    const OFF: &str = "KalaReach is off. Turn it on with kr start.";
    let home = Home::new("off");
    let mut main = Main::start(&home);
    let id = start(&home, "one");

    let (stopped, words) = said(&home, &["stop"]);
    assert!(stopped && words.starts_with(OFF), "{words}");
    until("the main process is gone", || main.0.try_wait().unwrap().is_some());
    assert!(home.holder(&id).info().is_ok(), "the session goes on");
    // Whoever starts it, the login or an update, finds it off.
    assert!(home.kr(&["main"]).status().unwrap().success());
    let (_, words) = said(&home, &["status"]);
    assert!(words.starts_with(OFF) && words.contains("One session keeps running"), "{words}");
    let (started, words) = said(&home, &["new", "--shell", "/bin/sh"]);
    assert!(!started && words.trim() == OFF, "{words}");
    assert!(said(&home, &["help"]).1.starts_with(OFF));
    assert!(said(&home, &["stop"]).1.contains("off already"));

    let _stopped = Stopped(&home);
    let (started, words) = said(&home, &["start"]);
    assert!(started && words.trim() == "KalaReach is on.", "{words}");
    assert_eq!(status(&home)[0]["session"]["id"], id);
    assert!(said(&home, &["start"]).1.contains("on already"));
}

/// It doesn't look for updates itself. But an installed copy with the same folder asks whatever runs to
/// look as soon as newer plugins came.
#[test]
fn a_main_process_from_a_build_folder_goes_on_when_it_is_asked_to_look() {
    let home = Home::new("asked");
    let mut main = Main::start(&home);
    let number = main.0.id().to_string();
    until("others know its number", || {
        std::fs::read_to_string(home.0.join("run/update.pid")).is_ok_and(|said| said == number)
    });
    signal(main.0.id().cast_signed(), libc::SIGHUP);
    std::thread::sleep(Duration::from_millis(500));
    assert!(main.0.try_wait().unwrap().is_none(), "it ended");
    assert!(status(&home).is_empty());
}

/// While KalaReach is off nothing notes who types. So a session that was open then comes back after
/// a restart of the computer, whether anybody had used it before or not.
#[test]
fn a_session_used_while_it_is_off_comes_back_after_a_restart_of_the_computer() {
    let home = Home::new("off-used");
    let _main = Main::start(&home);
    let id = start(&home, "one");
    until("it is listed as unused", || home.list()["sessions"][0]["untouched"] == true);
    assert!(said(&home, &["stop"]).0);
    home.type_into(&id, "true\r");
    home.restarts("two");

    let _stopped = Stopped(&home);
    assert!(said(&home, &["start"]).0);
    until("it is back", || status(&home).len() == 1);
    assert_eq!(status(&home)[0]["session"]["folder"], home.work());
}

/// Kills a holder without a word, and waits until its lock is free.
fn kill_holder(home: &Home, session: &str, holder: u32) {
    // SAFETY: a plain system call, with the number of a process that the test started.
    assert_eq!(unsafe { libc::kill(holder as i32, libc::SIGKILL) }, 0);
    let lock = std::fs::File::options().write(true).open(home.0.join("run/held").join(session));
    let lock = lock.unwrap();
    until("its lock is free", || lock.try_lock().is_ok());
}

#[test]
fn one_home_on_two_computers_loses_no_session() {
    let home = Home::new("shared");
    for id in ["far", "dead"] {
        home.window_session(id);
    }
    // A drive shares files and locks between computers, and no sockets: a session on another one
    // is a socket here that refuses, with a holder that lives.
    let far = home.holder("far").info().unwrap().holder;
    drop(UnixListener::bind(home.0.join("refuses")).unwrap());
    // At once, as a holder without its socket ends its session.
    std::fs::rename(home.0.join("refuses"), home.socket("far")).unwrap();
    // One left by a holder that made no lock yet.
    drop(UnixListener::bind(home.socket("old")).unwrap());
    let dead = home.holder("dead").info().unwrap().holder;
    kill_holder(&home, "dead", dead);

    let look = || {
        let main = Main::start(&home);
        until("what is dead is gone", || {
            !home.socket("dead").exists() && !home.socket("old").exists()
        });
        main.stop();
    };
    look();
    assert!(home.socket("far").exists());
    kill_holder(&home, "far", far);
    let _main = Main::start(&home);
    until("nothing is left of it", || {
        ["run/s", "run/held"]
            .iter()
            .all(|folder| std::fs::read_dir(home.0.join(folder)).unwrap().next().is_none())
    });
}

#[test]
fn a_main_process_on_another_computer_is_named_and_left_alone() {
    let home = Home::new("other");
    Main::start(&home).stop();
    let mut stranger = Command::new("sleep").arg("60").spawn().unwrap();
    // What the main process on the other computer has on the drive that both share.
    let held = [
        ("main.lock", "another-start\nlogin1\n".to_owned()),
        ("update.pid", stranger.id().to_string()),
    ]
    .map(|(name, text)| {
        let path = home.0.join("run").join(name);
        std::fs::write(&path, text).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.lock().unwrap();
        file
    });
    for command in ["status", "stop"] {
        let start = Instant::now();
        let (done, words) = said(&home, &[command]);
        assert!(!done && words.contains("KalaReach runs on login1"), "{words}");
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    }
    assert!(!home.0.join("off").exists());

    // One from before has written no name. Its number is some other program's here all the same.
    std::fs::write(home.0.join("run/main.lock"), "").unwrap();
    let mut stop = home.kr(&["stop"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    until("it is asked to stop", || home.0.join("off").exists());
    std::thread::sleep(Duration::from_secs(1));
    assert!(stranger.try_wait().unwrap().is_none());
    drop(held);
    assert!(stop.wait().unwrap().success());
    stranger.kill().unwrap();
    stranger.wait().unwrap();
}
