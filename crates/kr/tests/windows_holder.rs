// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A real `kr hold` on Windows: the pseudoconsole, the pipe and the shell in it.

#![cfg(windows)]

use kr_hold::proto::{Msg, Reads, Request};
use kr_hold::windows::{console, spawn};
use kr_hold::{Conn, Ended, From, If, Info, Program, Sender, Start, started};
use kr_wire::TermSize;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(20);

struct Session {
    home: PathBuf,
    socket: PathBuf,
}

impl Session {
    fn new() -> Session {
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let home = std::env::temp_dir().join(format!("kr-hold-{}-{number}", std::process::id()));
        let socket = home.join("run").join("s").join("test");
        std::fs::create_dir_all(&home).unwrap();
        Session { home, socket }
    }

    /// Starts its holder as `kr` does, and says what the holder said.
    fn start(&self) -> String {
        self.start_as(|_| {})
    }

    fn start_as(&self, change: impl FnOnce(&mut Start)) -> String {
        let mut env: Vec<_> = std::env::vars_os().collect();
        // A `kr` that is run in the session looks for its holder here.
        env.push(("KR_HOME".into(), self.home.clone().into()));
        let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        let mut start = Start::new("test", self.socket.clone(), cmd, self.home.clone(), env);
        start.size = TermSize { cols: 80, rows: 25 };
        change(&mut start);
        let (record_out, mut record_in) = std::io::pipe().unwrap();
        let (answer_out, answer_in) = std::io::pipe().unwrap();
        let stdio =
            spawn::Stdio { input: Some(&record_out), output: Some(&answer_in), errors: None };
        let kr = PathBuf::from(env!("CARGO_BIN_EXE_kr"));
        let env: Vec<_> = std::env::vars_os().collect();
        let none = spawn::Console::None;
        spawn::detached(&kr, &["hold".as_ref()], &env, &self.home, stdio, none).unwrap();
        drop((record_out, answer_in));
        record_in.write_all(&serde_json::to_vec(&start).unwrap()).unwrap();
        drop(record_in);
        let mut line = String::new();
        BufReader::new(answer_out).read_line(&mut line).unwrap();
        line.trim_end().to_owned()
    }

    fn info(&self) -> Info {
        Conn::connect(&self.socket, "look", false).unwrap().info().unwrap()
    }

    /// Asks until the answer is as wanted.
    fn wait_for(&self, what: &str, wanted: impl Fn(&Info) -> bool) -> Info {
        let start = Instant::now();
        loop {
            let info = self.info();
            if wanted(&info) {
                return info;
            }
            assert!(start.elapsed() < SOON, "never {what}: {info:?}");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(mut conn) = Conn::connect(&self.socket, "end", false) {
            let _ = conn.close();
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// A screen that is attached.
struct Screen {
    sender: Sender,
    number: u64,
    messages: mpsc::Receiver<Msg>,
    /// Everything that came out.
    output: Vec<u8>,
    size: Option<TermSize>,
}

impl Screen {
    fn attach(session: &Session, id: &str) -> Screen {
        let mut conn = Conn::connect(&session.socket, id, true).unwrap();
        let sender = conn.sender().unwrap();
        conn.attach(From::Start).unwrap();
        let (tell, messages) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(Some(msg)) = conn.receive() {
                if tell.send(msg).is_err() {
                    break;
                }
            }
        });
        Screen { sender, number: 0, messages, output: Vec::new(), size: None }
    }

    fn type_in(&mut self, text: &str) {
        self.number += 1;
        self.sender.input(self.number, text.as_bytes()).unwrap();
    }

    /// The next message, taken into account.
    fn next(&mut self) -> Option<Ended> {
        match self.messages.recv_timeout(SOON).unwrap_or_else(|_| {
            panic!("nothing came after {:?}", String::from_utf8_lossy(&self.output))
        }) {
            Msg::Output { bytes, .. } => self.output.extend(bytes),
            Msg::Size(size) => self.size = Some(size),
            Msg::Ended(ended) => return Some(ended),
            _ => {}
        }
        None
    }

    /// The text without escape sequences and spaces, because the pseudoconsole writes runs of
    /// spaces as cursor moves.
    fn text(&self) -> String {
        let mut text = String::new();
        let mut chars = std::str::from_utf8(&self.output).unwrap_or_default().chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\x1b' => match chars.next() {
                    Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                    // Ended by a BEL or by `ESC \`, as the marks in cmd's prompt are.
                    Some(']') => {
                        while let Some(c) = chars.next() {
                            if c == '\x07' || (c == '\x1b' && chars.next() == Some('\\')) {
                                break;
                            }
                        }
                    }
                    _ => {}
                },
                ' ' | '\r' | '\n' => {}
                c => text.push(c),
            }
        }
        text
    }

    fn until(&mut self, wanted: &str) {
        while !self.text().contains(wanted) {
            assert!(self.next().is_none(), "ended before {wanted:?}: {}", self.text());
        }
    }

    fn until_ended(&mut self) -> Ended {
        loop {
            if let Some(ended) = self.next() {
                return ended;
            }
        }
    }
}

#[test]
fn a_session_runs_answers_and_ends() {
    let session = Session::new();
    assert_eq!(session.start(), "ok");
    assert!(session.socket.exists());
    let mut screen = Screen::attach(&session, "one");
    screen.type_in("set /a 1234*1000+5\r");
    screen.until("1234005");
    // kr knows that this console is a session, so no second one is made in it.
    let kr = env!("CARGO_BIN_EXE_kr");
    screen.type_in(&format!("\"{kr}\" new --inside && set /a 77*1000+1\r"));
    screen.until("77001");

    let info = session.wait_for("alone", |info| info.alone);
    assert_eq!(info.front, info.shell);

    screen.type_in("ping -n 100 127.0.0.1\r");
    let busy = session.wait_for("ping in front", |info| info.front != info.shell);
    assert!(!busy.alone);
    screen.type_in("\x03");
    session.wait_for("Ctrl-C ending ping", |info| info.front == info.shell && info.alone);

    // Another screen sees what happened before it came.
    Screen::attach(&session, "two").until("1234005");

    // The terminal takes a screen's size with what is typed there.
    screen.sender.fits(TermSize { cols: 100, rows: 30 }, (0, 0)).unwrap();
    screen.type_in("mode con\r");
    screen.until("Columns:100");
    assert_eq!(screen.size, Some(TermSize { cols: 100, rows: 30 }));

    assert_eq!(session.start(), "there");

    screen.type_in("exit 3\r");
    assert_eq!(screen.until_ended().exit, Some(3));
    let start = Instant::now();
    while session.socket.exists() {
        assert!(start.elapsed() < SOON, "the holder didn't leave");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn closing_ends_what_runs_in_it() {
    let session = Session::new();
    assert_eq!(session.start(), "ok");
    let mut screen = Screen::attach(&session, "one");
    screen.type_in("start /b ping -n 100 127.0.0.1 >nul\r");
    let ping = session.wait_for("ping running", |info| info.front != info.shell).front;
    assert!(console::processes().contains_key(&ping));
    let shell = session.info().shell;

    Conn::connect(&session.socket, "close", false).unwrap().close().unwrap();
    screen.until_ended();
    let start = Instant::now();
    loop {
        let all = console::processes();
        if !all.contains_key(&ping) && !all.contains_key(&shell) {
            break;
        }
        assert!(start.elapsed() < SOON, "still running after close");
        thread::sleep(Duration::from_millis(50));
    }
}

/// After `kr uninstall` nobody finds a session any more. What runs there would go on unseen.
#[test]
fn a_session_that_nobody_can_reach_ends_with_its_last_window() {
    let session = Session::new();
    assert_eq!(session.start(), "ok");
    let mut window = Conn::connect(&session.socket, "one", true).unwrap();
    window.attach(From::Start).unwrap();
    Screen::attach(&session, "two").type_in("ping -n 100 127.0.0.1\r");
    let info = session.wait_for("ping running", |info| info.front != info.shell);
    std::fs::remove_file(&session.socket).unwrap();
    thread::sleep(Duration::from_secs(1));
    let runs = || [info.shell, info.front].iter().any(|id| console::processes().contains_key(id));
    assert!(runs(), "ended while its window was open");
    drop(window);
    let start = Instant::now();
    while runs() {
        assert!(start.elapsed() < SOON, "still running without a window");
        thread::sleep(Duration::from_millis(50));
    }
}

/// What is typed for one program is read by that program or by nobody.
#[test]
fn what_a_program_leaves_unread_never_reaches_the_shell() {
    let session = Session::new();
    assert_eq!(session.start(), "ok");
    let mut screen = Screen::attach(&session, "one");
    // Longer than the holder waits for a program to read.
    let longer = Duration::from_secs(10);
    let mut main = Conn::connect_within(&session.socket, "main", false, longer).unwrap();
    let front = |what: &str| session.wait_for(what, |info| info.front != info.shell).front;
    let back = |what: &str| session.wait_for(what, |info| info.front == info.shell && info.alone);

    // A program that reads lines gets all of it.
    screen.type_in("findstr word\r");
    main.type_to(front("findstr in front"), b"a word for it\r").unwrap();
    // It says what it found at its end, at the latest.
    screen.type_in("\x1a\r");
    back("findstr at its end");
    screen.type_in("set /a 30*1000+3\r");
    screen.until("30003");
    // Once as it was typed, and once from findstr.
    assert_eq!(screen.text().matches("awordforit").count(), 2, "{}", screen.text());

    // One that reads single keys leaves the release of the last one behind, which is nothing.
    screen.type_in(
        "powershell -NoProfile -Command \"'re'+'ady'; $k=''; \
         1..3|%{$k+=[Console]::ReadKey($true).KeyChar}; 'g'+'ot '+$k; Start-Sleep 2\"\r",
    );
    screen.until("ready");
    main.type_to(front("powershell in front"), b"abc").unwrap();
    screen.until("gotabc");
    back("powershell at its end");

    // A program that ends without reading: the shell behind it gets none of it.
    screen.type_in("ping -n 3 127.0.0.1 >nul\r");
    let mut typed = |program: u32, bytes: &[u8]| {
        let request = Request { op: "type".into(), program: Some(program), ..Request::default() };
        let reply = main.ask(request, bytes).unwrap().0;
        (reply.error, reply.read)
    };
    // It may have read them before it ended: nobody can say here.
    let gone = Some("gone".to_owned());
    assert_eq!(typed(front("ping in front"), b"echo LEA^KED\r"), (gone.clone(), None));
    back("ping at its end");
    // A sum, because the line that is typed shows before anything ran.
    screen.type_in("set /a 40*1000+7\r");
    screen.until("40007");
    // Not even the start of the line: what a program reads is shown.
    assert!(!screen.text().contains("LEA"), "{}", screen.text());

    // One that runs behind another still runs, but it isn't the one that reads.
    screen.type_in("start /b ping -n 100 127.0.0.1 >nul\r");
    let behind = session.wait_for("ping behind", |info| info.front != info.shell).front;
    screen.type_in("findstr word\r");
    session.wait_for("findstr before it", |info| ![info.shell, behind].contains(&info.front));
    // Nothing went in, and that is said.
    assert_eq!(typed(behind, b"a word astray\r"), (gone, Some(0)));
    screen.type_in("\x1a\r");
    screen.type_in("set /a 50*1000+9\r");
    screen.until("50009");
    assert!(!screen.text().contains("astray"), "{}", screen.text());
}

/// What says when it may be typed is typed only then.
#[test]
fn what_asks_for_something_is_typed_only_while_that_holds() {
    let session = Session::new();
    assert_eq!(session.start(), "ok");
    let mut screen = Screen::attach(&session, "one");
    let longer = Duration::from_secs(10);
    let mut main = Conn::connect_within(&session.socket, "main", false, longer).unwrap();
    let mut typed_if = |only_if: &If, bytes: &[u8]| {
        let reply = main.type_if(only_if, bytes).unwrap();
        (reply.error.unwrap_or_default(), reply.failed.unwrap_or_default(), reply.read)
    };
    let refused = |failed: &str| ("refused".to_owned(), failed.to_owned(), None);
    let done = (String::new(), String::new(), None);

    screen.type_in("findstr word\r");
    let pid = session.wait_for("findstr in front", |info| info.front != info.shell).front;
    let program = Some(Program { pid, started: started(pid).unwrap() });
    thread::sleep(Duration::from_millis(500));
    let info = session.info();
    let (printed, keys, stops) = (Some(info.next), Some(info.desk.keys), Some(info.desk.stops));
    assert_eq!((keys, stops), (Some(1), Some(0)));
    let all = If { program, printed, keys, stops, reads: None };
    let later = started(pid).map(|started| Program { pid, started: started + 1 });
    let shell = started(info.shell).map(|started| Program { pid: info.shell, started });
    for (only_if, failed) in [
        (If { program: later, ..all.clone() }, "program"),
        (If { program: shell, ..all.clone() }, "program"),
        (If { printed: Some(info.next - 1), ..all.clone() }, "printed"),
        (If { keys: Some(0), ..all.clone() }, "keys"),
        (If { stops: Some(1), ..all.clone() }, "stops"),
        (If { reads: Some(Reads::Lines), ..all.clone() }, "reads"),
        (If { keys: Some(0), ..If::default() }, "keys"),
    ] {
        assert_eq!(typed_if(&only_if, b"a word astray\r"), refused(failed), "{only_if:?}");
    }
    assert_eq!(typed_if(&all, b"a word for it\r"), done);
    // For whatever reads.
    assert_eq!(typed_if(&If { keys, ..If::default() }, b"\x1a\r"), done);
    session.wait_for("findstr at its end", |info| info.front == info.shell && info.alone);
    let all = If { printed: None, ..all };
    assert_eq!(typed_if(&all, b"echo ASTR^AY\r"), refused("program"));

    // What reads nothing of it, however long it is and whatever letters it has: all of that may be
    // typed again.
    screen.type_in("ping -n 100 127.0.0.1 >nul\r");
    let pid = session.wait_for("ping in front", |info| info.front != info.shell).front;
    let program = Some(Program { pid, started: started(pid).unwrap() });
    let only_if = If { program, ..If::default() };
    let part = |failed: &str, read| ("part".to_owned(), failed.to_owned(), read);
    let long = format!("echo ASTR^AY{} \u{e4}\u{17e}\u{4e16}\u{1f600}\r", " and more".repeat(20));
    assert_eq!(typed_if(&only_if, long.as_bytes()), part("late", Some(0)));

    // And where somebody stops it.
    let socket = session.socket.clone();
    let stop = thread::spawn(move || {
        thread::sleep(Duration::from_secs(1));
        Conn::connect(&socket, "stop", false).unwrap().stop().unwrap();
    });
    assert_eq!(typed_if(&only_if, b"echo ASTR^AY\r"), part("stops", Some(0)));
    stop.join().unwrap();
    screen.type_in("\x03");
    session.wait_for("Ctrl-C ending ping", |info| info.front == info.shell);

    // One key read, and then no more: that may not be typed again.
    let reads = "[Console]::ReadKey($true).KeyChar; Start-Sleep 60";
    screen.type_in(&format!("powershell -NoProfile -Command \"'re'+'ady'; {reads}\"\r"));
    screen.until("ready");
    let pid = session.wait_for("PowerShell in front", |info| info.front != info.shell).front;
    let program = Some(Program { pid, started: started(pid).unwrap() });
    let only_if = If { program, ..If::default() };
    assert_eq!(typed_if(&only_if, b"echo ASTR^AY\r"), part("late", None));
    screen.type_in("\x03");
    session.wait_for("Ctrl-C ending PowerShell", |info| info.front == info.shell);
    screen.type_in("set /a 40*1000+7\r");
    screen.until("40007");
    let text = screen.text();
    assert_eq!(text.matches("awordforit").count(), 2, "{text}");
    assert!(!text.contains("astray") && !text.contains("ASTR"), "{text}");
}

/// The shell gets the words that the record has for it, and its title says the name from there.
#[test]
fn a_shell_starts_as_its_record_says() {
    let session = Session::new();
    let said = session.start_as(|start| {
        start.args = ["/k", "set /a 7*1000+7"].map(Into::into).to_vec();
        start.title = Some("My shell".into());
    });
    assert_eq!(said, "ok");
    let mut screen = Screen::attach(&session, "one");
    screen.until("7007");
    screen.type_in("ping -n 2 127.0.0.1 >nul\r");
    session.wait_for("ping in front", |info| info.front != info.shell);
    session.wait_for("ping at its end", |info| info.front == info.shell && info.alone);
    screen.type_in("set /a 40*1000+7\r");
    screen.until("40007");
    let printed = String::from_utf8_lossy(&screen.output).to_lowercase();
    assert!(!printed.contains("cmd.exe\u{7}"), "{printed}");
}

/// A Ctrl-C at the desk doesn't wait until a program has read what a phone typed for it.
#[test]
fn a_ctrl_c_at_the_desk_does_not_wait_for_a_busy_program() {
    let session = Session::new();
    assert_eq!(session.start(), "ok");
    let mut screen = Screen::attach(&session, "one");
    let longer = Duration::from_secs(10);
    let mut main = Conn::connect_within(&session.socket, "main", false, longer).unwrap();
    // It reads nothing, for much longer than the holder stays with such a program.
    screen.type_in("ping -n 100 127.0.0.1 >nul\r");
    let ping = session.wait_for("ping in front", |info| info.front != info.shell).front;
    let words = thread::spawn(move || main.type_to(ping, b"echo LEA^KED\r"));
    // Until the words are in the console and the holder waits for them to be read.
    thread::sleep(Duration::from_secs(1));
    let pressed = Instant::now();
    screen.type_in("\x03");
    session.wait_for("Ctrl-C ending ping", |info| info.front == info.shell);
    let took = pressed.elapsed();
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert_eq!(words.join().unwrap().unwrap_err().to_string(), "gone");
    screen.type_in("set /a 40*1000+7\r");
    screen.until("40007");
    assert!(!screen.text().contains("LEA"), "{}", screen.text());
}
