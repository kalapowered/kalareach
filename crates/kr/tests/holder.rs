// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Real holders with real shells: what a session promises, however its windows and phones behave.

#![cfg(unix)]

use kr_hold::proto::{If, Msg, Program, Reads, Request};
use kr_hold::{Conn, From, Sender, Start, started};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const KR: &str = env!("CARGO_BIN_EXE_kr");
const SOON: Duration = Duration::from_secs(20);

/// A session with `/bin/sh` in a folder of its own, closed when dropped.
struct Session {
    folder: PathBuf,
    socket: PathBuf,
    record: Vec<u8>,
}

impl Session {
    fn start(name: &str) -> Session {
        Session::start_as(name, |_| {})
    }

    fn start_as(name: &str, change: impl FnOnce(&mut Start)) -> Session {
        Session::held_by(KR, name, change)
    }

    fn held_by(kr: &str, name: &str, change: impl FnOnce(&mut Start)) -> Session {
        // Short, because a socket's path has about 100 characters at most.
        let folder = PathBuf::from(format!("/tmp/krh-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        // A copy, so that the test can replace it under the holder's feet.
        std::fs::copy(kr, folder.join("kr")).unwrap();
        // Two private folders deep, as `run/s` is.
        let socket = folder.join("run/s").join(name);
        let env = [("PATH", "/usr/bin:/bin"), ("PS1", "$ "), ("ENV", "/dev/null")]
            .map(|(name, value)| (name.into(), value.into()))
            .to_vec();
        let mut start = Start::new(name, socket.clone(), "/bin/sh".into(), folder.clone(), env);
        start.login = false;
        // On macOS `sh` puts `bash` in its place.
        start.shells = ["sh", "bash", "dash", "zsh"].map(String::from).to_vec();
        change(&mut start);
        let session = Session { folder, socket, record: serde_json::to_vec(&start).unwrap() };
        assert_eq!(session.hold(), "ok");
        session
    }

    /// Runs `kr hold` with the session's record and returns what it says.
    fn hold(&self) -> String {
        let mut command = Command::new(self.folder.join("kr"));
        command.arg("hold").stdin(Stdio::piped()).stdout(Stdio::piped());
        // Another test that starts a process just now holds the copy open for a moment.
        let mut holder = loop {
            match command.spawn() {
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                holder => break holder.unwrap(),
            }
        };
        holder.stdin.take().unwrap().write_all(&self.record).unwrap();
        let mut said = String::new();
        holder.stdout.take().unwrap().read_to_string(&mut said).unwrap();
        holder.wait().unwrap();
        said.trim().to_owned()
    }

    fn attach(&self, client: &str) -> Screen {
        self.attach_as(client, false)
    }

    fn attach_as(&self, client: &str, window: bool) -> Screen {
        let mut conn = Conn::connect(&self.socket, client, window).unwrap();
        let sender = conn.sender().unwrap();
        let attached = conn.attach(From::Start).unwrap();
        Screen { conn, sender, seen: Vec::new(), next: attached.first, typed: 0, gaps: 0 }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(mut holder) = Conn::connect(&self.socket, "test", false) {
            let _ = holder.close();
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Somebody who is attached.
struct Screen {
    conn: Conn,
    sender: Sender,
    seen: Vec<u8>,
    /// Where the next output has to start, when none may be missing.
    next: u64,
    /// How far the holder says its input got.
    typed: u64,
    /// Times that the holder said that some output was gone.
    gaps: u32,
}

impl Screen {
    fn type_in(&mut self, number: u64, text: &str) {
        self.sender.input(number, text.as_bytes()).unwrap();
    }

    /// The next message, with the output collected in `seen`.
    fn hear(&mut self) -> Msg {
        let msg = loop {
            if let Some(msg) = self.conn.buffered().unwrap() {
                break msg;
            }
            // A holder that says nothing fails the test instead of hanging it.
            let mut ready = libc::pollfd { fd: self.conn.fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: a pointer to one of them.
            let got = unsafe { libc::poll(&mut ready, 1, SOON.as_millis() as i32) };
            let seen = String::from_utf8_lossy(&self.seen);
            assert!(got > 0, "the holder says nothing after {seen:?}");
            assert!(self.conn.fill().unwrap(), "the holder went away");
        };
        match &msg {
            Msg::Output { offset, bytes } => {
                assert_eq!(*offset, self.next, "output is missing");
                self.next += bytes.len() as u64;
                self.seen.extend_from_slice(bytes);
            }
            Msg::Typed(number) => self.typed = *number,
            Msg::Gap(first) => (self.next, self.gaps) = (*first, self.gaps + 1),
            _ => {}
        }
        msg
    }

    fn until(&mut self, text: &str) -> String {
        let began = Instant::now();
        loop {
            let seen = String::from_utf8_lossy(&self.seen);
            if seen.contains(text) {
                return seen.into_owned();
            }
            assert!(began.elapsed() < SOON, "no {text:?} in {seen:?}");
            self.hear();
        }
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < SOON, "still waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process is there.
    let there = unsafe { libc::kill(pid, 0) } == 0;
    // A zombie is over.
    let state = Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output();
    there && state.is_ok_and(|ps| !ps.stdout.trim_ascii_start().starts_with(b"Z"))
}

/// The number after `name=` in what a shell printed.
fn number(text: &str, name: &str) -> i32 {
    let at = text.rfind(&format!("{name}=")).unwrap() + name.len() + 1;
    let digits: String = text[at..].chars().take_while(char::is_ascii_digit).collect();
    digits.parse().unwrap()
}

#[test]
fn output_is_all_there_after_the_window_went_and_the_program_was_replaced() {
    let session = Session::start("outlives");
    let mut first = session.attach("first");
    // One line: the echo of a second one could land in the middle of what the loop prints. And the
    // first one starts below the echo of this one.
    let job = "echo; i=0; while [ $i -lt 400 ]; do echo line$i.; i=$((i+1)); sleep 0.005; done";
    first.type_in(1, &format!("{job}; echo all''done\n"));
    first.until("line20.");
    drop(first);
    // Two updates while the job runs.
    for _ in 0..2 {
        let new = session.folder.join("kr.new");
        std::fs::copy(KR, &new).unwrap();
        std::fs::rename(&new, session.folder.join("kr")).unwrap();
    }
    // Starting it again is the same session.
    assert_eq!(session.hold(), "there");

    let mut second = session.attach("second");
    let seen = second.until("alldone");
    assert_eq!(second.gaps, 0);
    let lines: Vec<&str> = seen.lines().filter(|line| line.starts_with("line")).collect();
    let all: Vec<String> = (0..400).map(|i| format!("line{i}.")).collect();
    assert_eq!(lines, all);
}

#[test]
fn a_shell_names_its_folder_as_it_was_asked_for() {
    // A folder behind a link, as /tmp is on a Mac.
    let session = Session::start_as("link", |start| {
        std::os::unix::fs::symlink(&start.folder, start.folder.join("link")).unwrap();
        start.folder.push("link");
    });
    let mut desk = session.attach("desk");
    desk.type_in(1, "echo in=$PWD.\n");
    desk.until(&format!("in={}.", session.folder.join("link").display()));
}

#[test]
fn what_a_removed_phone_typed_and_nothing_has_read_is_dropped() {
    let session = Session::start("removed");
    let mut desk = session.attach_as("desk", true);
    // Nothing reads for a moment, and then one line.
    let job = "stty -icanon -echo; echo re''ady; sleep 2; sed -n '/q/{p;q;}' >line";
    desk.type_in(
        1,
        &format!("{job}; tr -cd p <line | wc -c; tr -cd z <line | wc -c; echo do''ne\n"),
    );
    desk.until("ready");
    let mut phone = session.attach("phone/screen");
    phone.type_in(1, &"p".repeat(200_000));
    // An answer on the same connection comes after the input was taken in.
    phone.conn.info().unwrap();
    Conn::connect(&session.socket, "test", false).unwrap().forget("phone").unwrap();
    // What still comes from it is not typed either.
    phone.type_in(2, "zzzz");
    phone.conn.info().unwrap();
    desk.type_in(2, "q\n");
    let seen = desk.until("done\r\n");
    let counts: Vec<usize> = seen.lines().filter_map(|line| line.trim().parse().ok()).collect();
    let [typed, later] = counts[..] else { panic!("no two counts in {seen:?}") };
    // The terminal is emptied, so at most the piece that was on its way is left.
    assert!(typed <= 512, "{typed} of the removed phone's bytes were typed");
    assert_eq!(later, 0, "it typed after it was removed");
}

#[test]
fn what_the_desk_typed_ahead_is_kept_when_a_phone_is_removed() {
    // Key by key, and a line at a time, where a half typed line doesn't count as unread.
    for (name, mode) in [("ahead", "-icanon -echo"), ("half", "-echo")] {
        desk_keeps(name, mode);
    }
}

fn desk_keeps(name: &str, mode: &str) {
    let session = Session::start(name);
    let mut desk = session.attach_as("desk", true);
    let job = format!("stty {mode}; echo re''ady; sleep 2; sed -n '/q/{{p;q;}}'; echo do''ne");
    desk.type_in(1, &format!("{job}\n"));
    desk.until("ready");
    // Nothing reads yet, and both type.
    desk.type_in(2, "from-the-desk ");
    desk.conn.info().unwrap();
    let mut phone = session.attach("phone/screen");
    phone.type_in(1, "from-the-phone ");
    phone.conn.info().unwrap();
    Conn::connect(&session.socket, "test", false).unwrap().forget("phone").unwrap();
    desk.type_in(3, "q\n");
    let seen = desk.until("done\r\n");
    assert!(seen.contains("from-the-desk "), "{seen:?}");
}

/// The program that this line brings in front of the shell.
fn in_front(desk: &mut Screen, main: &mut Conn, line: &str) -> u32 {
    let shell = main.info().unwrap().shell;
    desk.type_in(1, line);
    let mut front = shell;
    until("the program", || {
        front = main.info().unwrap().front;
        front != shell && front != 0
    });
    front
}

#[test]
fn words_for_a_program_do_not_become_the_rest_of_a_half_typed_line() {
    let session = Session::start("half-line");
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let cat = in_front(&mut desk, &mut main, "cat >got; echo do''ne\n");
    main.type_to(cat, b"first\r").unwrap();
    desk.type_in(2, "mine ");
    desk.until("mine ");
    main.type_to(cat, b"theirs\r").unwrap_err();
    // An Enter is for what stands there.
    main.type_to(cat, b"\r").unwrap();
    main.type_to(cat, b"last\r").unwrap();
    desk.type_in(3, "\x04");
    desk.until("done\r\n");
    let got = std::fs::read_to_string(session.folder.join("got")).unwrap();
    assert_eq!(got, "first\nmine \nlast\n");
}

#[test]
fn a_program_that_is_slow_to_take_single_keys_gets_all_that_was_for_it() {
    let session = Session::start("slow-keys");
    let script = "echo re''ady\nsleep 1\nstty -icanon -echo\ndd bs=1 count=6 2>/dev/null >got\n\
                  stty icanon echo\necho do''ne\n";
    std::fs::write(session.folder.join("keys"), script).unwrap();
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let program = in_front(&mut desk, &mut main, "sh ./keys\n");
    desk.until("ready");
    main.type_to(program, b"i").unwrap();
    main.type_to(program, b"words").unwrap();
    desk.until("done\r\n");
    assert_eq!(std::fs::read_to_string(session.folder.join("got")).unwrap(), "iwords");
}

#[test]
fn what_was_for_one_program_is_no_start_for_the_words_of_the_next() {
    let session = Session::start("half-next");
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let sleep = in_front(&mut desk, &mut main, "sleep 1; cat >got; echo do''ne\n");
    main.type_to(sleep, b"left ").unwrap();
    let info = main.info().unwrap();
    let mut cat = 0;
    until("the next program", || {
        cat = main.info().unwrap().front;
        ![0, sleep, info.shell].contains(&cat)
    });
    main.type_to(cat, b"theirs\r").unwrap_err();
    main.type_to(cat, b"\r").unwrap();
    desk.type_in(2, "\x04");
    desk.until("done\r\n");
    assert_eq!(std::fs::read_to_string(session.folder.join("got")).unwrap(), "left \n");
}

#[test]
fn a_password_is_only_what_the_phone_typed() {
    for name in ["half-secret", "own-half-secret"] {
        let session = Session::start(name);
        let script = "echo re''ady\nwhile [ ! -e go ]; do sleep 0.1; done\nstty -echo\nread x\n\
                      stty echo\necho got-$x.\n";
        std::fs::write(session.folder.join("secret"), script).unwrap();
        let mut desk = session.attach_as("desk", true);
        let mut main = Conn::connect(&session.socket, "test", false).unwrap();
        let program = in_front(&mut desk, &mut main, "sh ./secret\n");
        desk.until("ready");
        match name {
            "half-secret" => desk.type_in(2, "half"),
            _ => main.type_to(program, b"half").unwrap(),
        }
        desk.until("half");
        std::fs::write(session.folder.join("go"), "").unwrap();
        // Only while the terminal doesn't show what is typed, so not before it is asked for.
        until("the question", || main.type_unshown(program, b"pw\r").is_ok());
        desk.until("got-pw.");
    }
}

#[test]
fn a_program_that_reads_one_line_is_not_left_with_two() {
    let session = Session::start("one-line");
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let within = Duration::from_secs(1);
    // Between two of its questions it does something else until it is told to go on.
    let script = "echo re''ady\nread x\necho got-$x.\nwhile [ ! -e go ]; do sleep 0.1; done\n\
                  stty -echo\necho as''ks\nread y\nread z\nstty echo\necho got-$y-$z.\n";
    std::fs::write(session.folder.join("reads"), script).unwrap();
    let program = in_front(&mut desk, &mut main, "sh ./reads\n");
    desk.until("ready");
    let why = main.type_within(program, b"one\rtwo\r", within, false).unwrap_err();
    assert_eq!(why.to_string(), "part");
    desk.until("got-one.");
    // This waits behind what was typed at the desk, and by then a secret is asked for.
    desk.type_in(2, "old\n");
    // The terminal's echo. Until then the other one could be faster.
    desk.until("old");
    let go = session.folder.join("go");
    let goes = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        std::fs::write(go, "").unwrap();
    });
    main.type_within(program, b"three\r", within, false).unwrap_err();
    goes.join().unwrap();
    desk.until("asks");
    desk.type_in(3, "pw\n");
    desk.until("got-old-pw.");
}

#[test]
fn a_paste_is_not_cut_where_its_reader_pauses() {
    let session = Session::start("paste");
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let script = "stty raw -echo\necho as''ks\ndd bs=1 count=10 of=one\nsleep 1\n\
                  dd bs=1 count=11 of=rest\nstty sane\necho do''ne\n";
    std::fs::write(session.folder.join("pastes"), script).unwrap();
    let program = in_front(&mut desk, &mut main, "sh ./pastes\n");
    desk.until("asks");
    let paste = b"\x1b[200~one\rtwo\r\x1b[201~\r";
    // Not for a line that waits for whole lines to be read, as it isn't at a shell's prompt.
    let within = Duration::from_millis(300);
    main.type_within(program, b"no\r", within, true).unwrap_err();
    main.type_within(program, paste, Duration::from_millis(300), false).unwrap();
    desk.until("done");
    assert_eq!(std::fs::read(session.folder.join("rest")).unwrap(), &paste[10..]);
}

#[test]
fn what_no_program_reads_now_is_taken_back() {
    let session = Session::start("within");
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let within = Duration::from_millis(300);
    let script = "sleep 2\necho re''ady\ncat >got\necho ne''xt\nstty -icanon -echo\n\
                  dd bs=1 count=1 of=one\nsleep 1\ndd bs=1 count=7 of=rest\nstty sane\n\
                  echo do''ne\n";
    std::fs::write(session.folder.join("reads"), script).unwrap();
    let program = in_front(&mut desk, &mut main, "sh ./reads\n");
    let asked = Instant::now();
    main.type_within(program, b"echo early\r", within, false).unwrap_err();
    assert!(asked.elapsed() < Duration::from_millis(1500), "{:?}", asked.elapsed());
    desk.until("ready");
    main.type_within(program, b"now\r", within, false).unwrap();
    desk.type_in(2, "\x04");
    desk.until("next");
    // It reads the first byte at once and the others later, which is no reason to take them back.
    std::thread::sleep(Duration::from_millis(300));
    main.type_within(program, b"12345678", within, false).unwrap();
    desk.until("done");
    let read = |file: &str| std::fs::read_to_string(session.folder.join(file)).unwrap();
    assert_eq!(
        (read("got"), read("one"), read("rest")),
        ("now\n".into(), "1".into(), "2345678".into())
    );
}

#[test]
fn a_question_after_a_stop_gets_its_answer_although_half_a_line_stood_there() {
    let session = Session::start("half-stop");
    let asks = "trap 'read x; echo got-$x; exit' INT\necho re''ady\nwhile :; do sleep 0.1; done\n";
    std::fs::write(session.folder.join("asks"), asks).unwrap();
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let program = in_front(&mut desk, &mut main, "sh ./asks\n");
    desk.until("ready");
    desk.type_in(2, "half");
    desk.until("half");
    desk.type_in(3, "\x03");
    desk.until("^C");
    main.type_to(program, b"yes\r").unwrap();
    desk.until("got-yes");
}

/// What a `type_if` came to: "done", or its `error` and `failed`.
fn typed_if(main: &mut Conn, only_if: &If, bytes: &[u8]) -> String {
    let reply = main.type_if(only_if, bytes).unwrap();
    let words = [reply.error, reply.failed].into_iter().flatten().collect::<Vec<_>>();
    if words.is_empty() { "done".to_owned() } else { words.join(" ") }
}

#[test]
fn what_asks_for_something_is_typed_only_while_that_holds() {
    let session = Session::start("only-if");
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let pid = in_front(&mut desk, &mut main, "cat >got; echo do''ne\n");
    let program = Some(Program { pid, started: started(pid).unwrap() });
    std::thread::sleep(Duration::from_millis(200));
    let info = main.info().unwrap();
    let (printed, keys, stops) = (Some(info.next), Some(info.desk.keys), Some(info.desk.stops));
    assert_eq!((keys, stops), (Some(1), Some(0)));
    let all = If { program, printed, keys, stops, reads: Some(Reads::Lines) };
    let later = started(pid).map(|started| Program { pid, started: started + 1 });
    let shell = started(info.shell).map(|started| Program { pid: info.shell, started });
    for (only_if, failed) in [
        (If { program: later, ..all.clone() }, "program"),
        (If { program: shell, ..all.clone() }, "program"),
        (If { printed: Some(info.next - 1), ..all.clone() }, "printed"),
        (If { keys: Some(0), ..all.clone() }, "keys"),
        (If { stops: Some(1), ..all.clone() }, "stops"),
        (If { reads: Some(Reads::Keys), ..all.clone() }, "reads"),
        (If { reads: Some(Reads::Unshown), ..all.clone() }, "reads"),
        // Whoever reads: each alone.
        (If { printed: Some(info.next - 1), ..If::default() }, "printed"),
        (If { keys: Some(0), ..If::default() }, "keys"),
        (If { stops: Some(1), ..If::default() }, "stops"),
        (If { reads: Some(Reads::Keys), ..If::default() }, "reads"),
    ] {
        let said = typed_if(&mut main, &only_if, b"never\r");
        assert_eq!(said, format!("refused {failed}"), "{only_if:?}");
    }
    assert_eq!(typed_if(&mut main, &all, b"one\r"), "done");
    // Its echo counts as printed.
    desk.until("one\r\n");
    assert_eq!(typed_if(&mut main, &all, b"never\r"), "refused printed");
    // A phone's Terminal counts like the desk, and the replies of a terminal don't.
    session.attach("phone/1").type_in(1, "theirs\n");
    desk.until("theirs\r\n");
    desk.sender.input(0, b"\n").unwrap();
    desk.until("theirs\r\n\r\n");
    let all = If { printed: None, ..all };
    assert_eq!(typed_if(&mut main, &all, b"never\r"), "refused keys");
    let all = If { keys: Some(2), ..all };
    until("what came before it", || typed_if(&mut main, &all, b"two\r") == "done");
    // Half a line of somebody's keeps its end.
    desk.type_in(2, "half ");
    desk.until("half ");
    let all = If { keys: None, ..all };
    assert_eq!(typed_if(&mut main, &all, b"never\r"), "refused half");
    desk.type_in(3, "\n\x04");
    desk.until("done\r\n");
    let got = std::fs::read_to_string(session.folder.join("got")).unwrap();
    assert_eq!(got, "one\ntheirs\n\ntwo\nhalf \n");
    // It has ended.
    assert_eq!(typed_if(&mut main, &all, b"echo ne''ver\r"), "refused program");
    // Ctrl-C is counted before the terminal has it, whoever types it.
    desk.sender.input(0, b"\x03").unwrap();
    until("the stop", || main.info().unwrap().desk.stops == 1);
}

#[test]
fn what_is_cut_short_says_how_much_was_read() {
    let session = Session::start("cut-short");
    let script = "stty raw -echo\necho as''ks\ndd bs=1 count=700 2>/dev/null >keys\necho ne''xt\n\
                  while [ ! -e go ]; do sleep 0.1; done\ndd bs=1 count=1 2>/dev/null >key\n\
                  stty sane\necho do''ne\n";
    std::fs::write(session.folder.join("takes"), script).unwrap();
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let pid = in_front(&mut desk, &mut main, "sh ./takes\n");
    desk.until("asks");
    let program = Some(Program { pid, started: started(pid).unwrap() });
    let keys = Some(main.info().unwrap().desk.keys);
    // Somebody presses Ctrl-C while the program doesn't read the rest.
    let typed = std::thread::spawn(move || {
        main.type_if(&If { program, keys, ..If::default() }, &[b'x'; 1500]).unwrap()
    });
    desk.until("next");
    std::thread::sleep(Duration::from_millis(100));
    desk.sender.input(0, b"\x03").unwrap();
    let reply = typed.join().unwrap();
    let said = (reply.error.as_deref(), reply.failed.as_deref(), reply.read);
    assert_eq!(said, (Some("part"), Some("stops"), Some(700)));
    std::fs::write(session.folder.join("go"), "").unwrap();
    desk.until("done\r\n");
    let read = |name| std::fs::read(session.folder.join(name)).unwrap();
    assert_eq!(read("keys"), [b'x'; 700]);
    // Nothing of the rest is left before the key itself.
    assert_eq!(read("key"), b"\x03");
}

#[test]
fn a_stop_without_a_key_takes_back_what_waits() {
    let session = Session::start("stop");
    let script = "stty -echo\nsleep 3\nstty raw\necho as''ks\ndd bs=1 count=1 2>/dev/null >got\n\
                  stty sane\necho do''ne\n";
    std::fs::write(session.folder.join("late"), script).unwrap();
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let pid = in_front(&mut desk, &mut main, "sh ./late\n");
    let program = Some(Program { pid, started: started(pid).unwrap() });
    let stops = main.info().unwrap().desk.stops;
    // The first is in the terminal and not read, the others wait behind it.
    let only_if = If { program, ..If::default() };
    let older = |op: &str| Request { op: op.into(), program: Some(pid), ..Request::default() };
    let waiting = [
        (Request::type_if(&only_if), "no\r", "part stops"),
        (Request::type_if(&only_if), "no\r", "refused stops"),
        (Request::type_if(&If::default()), "no\r", "refused stops"),
        // Without a line's end they would count as read once they are written.
        (older("type"), "n", "gone"),
        (older("type_unshown"), "n", "gone"),
    ];
    let waiting = waiting.map(|(request, bytes, said)| {
        let mut conn = Conn::connect(&session.socket, "test", false).unwrap();
        let asked = std::thread::spawn(move || conn.ask(request, bytes.as_bytes()).unwrap().0);
        std::thread::sleep(Duration::from_millis(100));
        (asked, said)
    });
    let asked = Instant::now();
    main.stop().unwrap();
    for (reply, said) in waiting {
        let reply = reply.join().unwrap();
        let words = [reply.error, reply.failed].into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(words.join(" "), said);
    }
    assert!(asked.elapsed() < Duration::from_millis(500), "{:?}", asked.elapsed());
    assert_eq!(main.info().unwrap().desk.stops, stops + 1);
    let keys = If { program, reads: Some(Reads::Keys), ..If::default() };
    until("its own key", || typed_if(&mut main, &keys, b"\x1b") == "done");
    desk.until("done\r\n");
    assert_eq!(std::fs::read(session.folder.join("got")).unwrap(), b"\x1b");
}

#[test]
fn what_a_stop_overtakes_on_its_way_here_is_not_typed() {
    let session = Session::start("overtaken");
    // It goes on after Ctrl-C, as what takes messages does. What reads for it takes no notice: ended
    // between a letter that it has read and the file, it would lose that one.
    let script = "trap : INT\nstty -icanon -echo\n: >got\necho rea''dy\n\
                  until [ $(wc -c <got) = 3 ]; do\n\
                  (trap '' INT; exec dd bs=1 count=1 2>/dev/null >>got)\ndone\n\
                  stty sane\necho do''ne\n";
    std::fs::write(session.folder.join("goes-on"), script).unwrap();
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let pid = in_front(&mut desk, &mut main, "sh ./goes-on\n");
    desk.until("ready\r\n");
    until("keys", || main.type_to(pid, b"a").is_ok());
    // A Ctrl-C also takes what nobody has read yet.
    let got = || std::fs::read_to_string(session.folder.join("got")).unwrap();
    until("the first letter", || got() == "a");
    let before = main.info().unwrap().desk.stops;
    desk.type_in(2, "\x03");
    until("the Ctrl-C", || main.info().unwrap().desk.stops == before + 1);
    let mut typed = |stops, bytes: &[u8]| {
        let request = Request { program: Some(pid), stops, ..Request::default() };
        let reply = main.ask(Request { op: "type".into(), ..request }, bytes).unwrap().0;
        (reply.error, reply.read)
    };
    // The Enter that was asked for before the Ctrl-C, and what is said after it.
    assert_eq!(typed(Some(before), b"\r"), (Some("gone".to_owned()), Some(0)));
    assert_eq!(typed(Some(before + 1), b"b"), (None, None));
    assert_eq!(typed(None, b"c"), (None, None));
    desk.until("done\r\n");
    assert_eq!(got(), "abc");
}

#[test]
fn of_lines_that_nobody_reads_only_the_first_is_gone() {
    let session = Session::start("lines-left");
    std::fs::write(session.folder.join("reads"), "read x\necho go''t-$x.\nsleep 5\n").unwrap();
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let pid = in_front(&mut desk, &mut main, "sh ./reads\n");
    let program = Some(Program { pid, started: started(pid).unwrap() });
    let request = Request {
        limit: Some(700),
        ..Request::type_if(&If { program, reads: Some(Reads::Lines), ..If::default() })
    };
    let reply = main.ask(request, b"one\rtwo\rhalf").unwrap().0;
    let said = (reply.error.as_deref(), reply.failed.as_deref(), reply.read);
    assert_eq!(said, (Some("part"), Some("late"), Some(4)));
    desk.type_in(2, "\x03");
    desk.type_in(3, "echo la''st\n");
    let seen = desk.until("last\r\n");
    assert!(seen.contains("got-one.") && !seen.contains("two: "), "{seen}");
}

#[test]
fn what_is_for_whatever_reads_stays_until_it_does() {
    let session = Session::start("whoever");
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    in_front(&mut desk, &mut main, "sleep 1\n");
    let keys = Some(main.info().unwrap().desk.keys);
    let asked = Instant::now();
    let only_if = If { keys, ..If::default() };
    assert_eq!(typed_if(&mut main, &only_if, b"echo la''ter\r"), "done");
    assert!(asked.elapsed() < Duration::from_millis(500), "{:?}", asked.elapsed());
    desk.until("later\r\n");
}

#[test]
fn a_condition_that_a_holder_does_not_know_is_not_left_out() {
    let session = Session::start("unknown-if");
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let shell = main.info().unwrap().shell;
    let started = started(shell).unwrap();
    for only_if in [
        serde_json::json!({ "keys": 0, "moon": "full" }),
        serde_json::json!({ "reads": "poems" }),
        serde_json::json!({ "program": { "pid": shell, "started": started, "moon": "full" } }),
        // No program has this number, and it doesn't stand for any of them.
        serde_json::json!({ "program": { "pid": 0, "started": started } }),
    ] {
        let request = Request { only_if: Some(only_if), ..Request::type_if(&If::default()) };
        let reply = main.ask(request, b"echo ne''ver\n").unwrap().0;
        assert_eq!(reply.error.as_deref(), Some("unsupported"));
    }
    desk.type_in(1, "echo la''st\n");
    assert!(!desk.until("last\r\n").contains("never"));
}

/// `KR_OLD` is a released `kr` from before `type_if`. Nothing of it is built here, so the test runs
/// where somebody gives one.
#[test]
fn a_holder_from_before_types_nothing_that_asks_for_something() {
    let Ok(old) = std::env::var("KR_OLD") else { return };
    let session = Session::held_by(&old, "older", |_| {});
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let pid = in_front(&mut desk, &mut main, "cat >got; echo do''ne\n");
    let program = Some(Program { pid, started: started(pid).unwrap() });
    for only_if in [If::default(), If { program, ..If::default() }] {
        assert_eq!(typed_if(&mut main, &only_if, b"never\r"), "unsupported");
    }
    assert_eq!(main.info().unwrap().desk.keys, 0);
    main.type_to(pid, b"as before\r").unwrap();
    desk.type_in(2, "\x04");
    desk.until("done\r\n");
    assert_eq!(std::fs::read_to_string(session.folder.join("got")).unwrap(), "as before\n");
}

#[test]
fn a_program_that_stops_itself_with_words_unread_gives_the_prompt_back() {
    let session = Session::start_as("stops-itself", |start| {
        // The one that may miss it.
        if cfg!(target_os = "macos") {
            start.shell = "/bin/bash".into();
            start.args = ["--noprofile", "--norc"].map(Into::into).to_vec();
        }
    });
    let stops = "echo ready\nread -r l\nkill -STOP $$\n";
    std::fs::write(session.folder.join("stops"), stops).unwrap();
    let mut desk = session.attach_as("desk", true);
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    let pid = in_front(&mut desk, &mut main, "sh ./stops\n");
    desk.until("ready\r\n");
    let program = Some(Program { pid, started: started(pid).unwrap() });
    let request =
        Request { limit: Some(2000), ..Request::type_if(&If { program, ..If::default() }) };
    // The shell behind it doesn't run while the second line waits, so it sees nothing of the stop.
    let reply = main.ask(request, b"first\rtouch ran\r").unwrap().0;
    let said = (reply.error.as_deref(), reply.failed.as_deref(), reply.read);
    assert_eq!(said, (Some("part"), Some("late"), Some(6)));
    desk.type_in(2, "echo ba''ck\n");
    desk.until("back\r\n");
    assert!(!session.folder.join("ran").exists());
}

#[test]
fn a_shell_gets_its_words_and_another_one_may_take_its_place() {
    let session = Session::start_as("words", |start| {
        start.args = vec!["-c".into(), "echo wo''rds; exec cat".into()];
        start.shells = vec!["cat".into()];
    });
    session.attach("one").until("words\r\n");
    let mut main = Conn::connect(&session.socket, "test", false).unwrap();
    until("cat counts as a shell", || main.info().unwrap().alone);
}

#[test]
fn two_type_at_once_and_what_is_sent_twice_is_typed_once() {
    let session = Session::start("typing");
    let mut one = session.attach("one");
    let mut two = session.attach("two");
    // No echo: it would land in the middle of the answers.
    one.type_in(1, "stty -echo; echo loop''ing; while read -r l; do echo \"got:$l.\"; done\n");
    one.until("looping\r\n");
    for i in 2..=40 {
        one.type_in(i, &format!("one{i}\n"));
        two.type_in(i, &format!("two{i}\n"));
    }
    while one.typed < 40 {
        one.hear();
    }
    // A phone that lost its connection sends again what it isn't sure of.
    let mut again = session.attach("one");
    again.type_in(40, "one40\n");
    again.type_in(41, "after\n");
    // Lines from two screens arrive in no set order.
    again.until("got:after.");
    again.until("got:one40.");
    let seen = again.until("got:two40.");
    for i in 2..=40 {
        for who in ["one", "two"] {
            assert_eq!(seen.matches(&format!("got:{who}{i}.")).count(), 1, "{who}{i}: {seen}");
        }
    }
    // Each is told how far its own input got.
    while again.typed < 41 {
        again.hear();
    }
}

#[test]
fn a_screen_that_reads_nothing_holds_up_nobody() {
    let session = Session::start("stalled");
    let mut stalled = session.attach("stalled");
    let mut reader = session.attach("reader");
    reader.type_in(1, "yes | head -c 20000000; echo end''mark\n");
    // The reader gets to the end at its own pace, whatever the other one does. `hear` fails the
    // test when the output stops. How long 20 MB take depends on the computer.
    while !reader.seen.windows(7).any(|part| part == b"endmark") {
        reader.seen.drain(..reader.seen.len().saturating_sub(16));
        reader.hear();
    }
    // The stalled one is told what is left, and goes on from there.
    while !stalled.seen.windows(7).any(|part| part == b"endmark") {
        stalled.seen.drain(..stalled.seen.len().saturating_sub(16));
        stalled.hear();
    }
    assert!(stalled.gaps > 0, "20 MB fit nowhere");
}

/// Prints eight megabytes, more than the holder keeps.
const FLOOD: &str = "head -c 8000000 /dev/zero | tr '\\0' a; echo; echo end''mark";

/// Reads until the flood's end is there, keeping little of it.
fn drain(screen: &mut Screen, pause: Duration) {
    while !screen.seen.windows(7).any(|part| part == b"endmark") {
        screen.seen.drain(..screen.seen.len().saturating_sub(16));
        screen.hear();
        std::thread::sleep(pause);
    }
}

#[test]
fn a_window_that_draws_slowly_misses_nothing() {
    let session = Session::start("slow");
    let mut desk = session.attach_as("desk", true);
    desk.type_in(1, &format!("{FLOOD}\n"));
    drain(&mut desk, Duration::from_millis(5));
    assert_eq!(desk.gaps, 0);
}

#[test]
fn a_window_that_stands_still_holds_the_program_only_for_a_while() {
    let session = Session::start("still");
    let mut desk = session.attach_as("desk", true);
    let mut phone = session.attach("phone");
    let [interrupted, done] = ["interrupted", "done"].map(|name| session.folder.join(name));
    // The window takes nothing, as when a dialog holds its terminal app. What is typed still
    // arrives while the program is held back.
    let file = interrupted.display();
    phone.type_in(1, &format!("sh -c 'trap \"touch {file}\" INT; yes; :'\n"));
    std::thread::sleep(Duration::from_millis(500));
    let pressed = Instant::now();
    phone.type_in(2, "\x03");
    until("the program is interrupted", || interrupted.exists());
    assert!(pressed.elapsed() < Duration::from_secs(1));
    // After a while nobody waits for the window any more.
    phone.type_in(3, &format!("{FLOOD}; touch {}\n", done.display()));
    until("the program is over", || done.exists());
    // It goes on with what is left.
    drain(&mut desk, Duration::ZERO);
    assert!(desk.gaps > 0);
    desk.type_in(1, "echo ba''ck\n");
    desk.until("back\r\n");
}

#[test]
fn closing_ends_what_runs_but_not_what_was_made_to_stay() {
    let session = Session::start("closing");
    let mut screen = session.attach("one");
    // A plain job, one that only takes note of the hang-up, and one that was told to ignore it.
    screen.type_in(1, "sleep 300 & echo plain=$!\n");
    screen.type_in(2, "sh -c 'trap : HUP; while :; do sleep 1; done' & echo stubborn=$!\n");
    screen.type_in(3, "nohup sleep 301 >/dev/null 2>&1 & echo stays=$!\n");
    screen.type_in(4, "echo end''mark\n");
    let seen = screen.until("endmark\r\n");
    let [plain, stubborn, stays] = ["plain", "stubborn", "stays"].map(|name| number(&seen, name));
    let info = Conn::connect(&session.socket, "look", false).unwrap().info().unwrap();
    assert!(!info.alone);
    // `nohup` needs a moment to do its part.
    std::thread::sleep(Duration::from_millis(300));
    Conn::connect(&session.socket, "close", false).unwrap().close().unwrap();
    until("the plain job ends", || !alive(plain));
    until("the job that only notes the hang-up ends", || !alive(stubborn));
    until("the holder ends", || !alive(info.holder as i32) && !session.socket.exists());
    assert!(alive(stays));
    // SAFETY: the job that this test started.
    unsafe { libc::kill(stays, libc::SIGKILL) };
}

#[test]
fn the_end_of_the_shell_is_told_and_nothing_stays() {
    let session = Session::start("ending");
    let mut screen = session.attach("one");
    let holder = Conn::connect(&session.socket, "look", false).unwrap().info().unwrap().holder;
    screen.type_in(1, "echo by''e; exit 7\n");
    let ended = loop {
        if let Msg::Ended(ended) = screen.hear() {
            break ended;
        }
    };
    assert_eq!((ended.exit, ended.typed), (Some(7), true));
    assert!(String::from_utf8_lossy(&screen.seen).contains("bye"));
    drop(screen);
    until("the holder ends", || !alive(holder as i32) && !session.socket.exists());
}

#[test]
fn a_program_that_took_the_shells_place_is_something_else() {
    let session = Session::start("replaced");
    let mut screen = session.attach("one");
    let info = || Conn::connect(&session.socket, "look", false).unwrap().info().unwrap();
    screen.type_in(1, "echo rea''dy\n");
    screen.until("ready\r\n");
    assert!(info().alone);
    screen.type_in(2, "exec sleep 300\n");
    until("the program is where the shell was", || !info().alone);
    Conn::connect(&session.socket, "close", false).unwrap().close().unwrap();
    let ended = loop {
        if let Msg::Ended(ended) = screen.hear() {
            break ended;
        }
    };
    assert!(ended.closed);
}

#[test]
fn a_session_that_nobody_can_reach_ends_with_its_last_window() {
    let session = Session::start("unreachable");
    let mut screen = session.attach("one");
    let holder = Conn::connect(&session.socket, "look", false).unwrap().info().unwrap().holder;
    std::fs::remove_file(&session.socket).unwrap();
    // It goes on for as long as somebody is there.
    screen.type_in(1, "echo st''ill\n");
    screen.until("still\r\n");
    drop(screen);
    until("the holder ends", || !alive(holder as i32));
}

#[test]
fn one_window_answers_what_a_program_asks() {
    let session = Session::start("answers");
    let mut first = session.attach_as("first", true);
    let mut second = session.attach_as("second", true);
    first.type_in(1, "stty -echo; echo g''o; read -r a; echo \"got $a.\"\n");
    first.until("go\r\n");
    // What a terminal says by itself comes with no number. Both terminals say it.
    second.type_in(0, "second\n");
    std::thread::sleep(Duration::from_millis(200));
    first.type_in(0, "first\n");
    first.until("got first.");
}

#[test]
fn the_window_that_answers_says_whether_the_terminal_is_dark() {
    let session = Session::start("ground");
    let mut look = Conn::connect(&session.socket, "look", false).unwrap();
    let mut becomes = |dark: Option<bool>| {
        until("the news of the ground", || look.info().unwrap().desk.dark == dark);
    };
    let mut phone = session.attach("phone");
    phone.sender.ground(true).unwrap();
    // Its own look says nothing about a terminal at the desk.
    assert_eq!(phone.conn.info().unwrap().desk.dark, None);
    let mut first = session.attach_as("first", true);
    becomes(None);
    first.sender.ground(true).unwrap();
    becomes(Some(true));
    let mut second = session.attach_as("second", true);
    second.sender.fits(kr_wire::TermSize { cols: 90, rows: 30 }, (0, 0)).unwrap();
    second.sender.ground(false).unwrap();
    assert_eq!(second.conn.info().unwrap().desk.dark, Some(true), "the first one answers");
    second.type_in(1, "\n");
    becomes(Some(false));
    drop(second);
    becomes(Some(true));
    drop(first);
    becomes(None);
}

#[test]
fn a_session_takes_the_size_of_who_types() {
    let session = Session::start_as("sizes", |start| {
        start.size = kr_wire::TermSize { cols: 90, rows: 30 };
    });
    let mut desk = session.attach_as("desk", true);
    desk.sender.fits(kr_wire::TermSize { cols: 120, rows: 40 }, (0, 0)).unwrap();
    // Number 0 is nobody's typing.
    desk.type_in(0, "stty size; echo o''ne\n");
    assert!(desk.until("one\r\n").contains("40 120"), "nobody else shows it");
    let mut phone = session.attach("phone");
    phone.sender.fits(kr_wire::TermSize { cols: 40, rows: 20 }, (0, 0)).unwrap();
    phone.type_in(0, "stty size; echo t''wo\n");
    let since = |seen: String, before: &str| seen.rsplit(before).next().unwrap().to_owned();
    let seen = since(phone.until("two\r\n"), "one\r\n");
    assert!(seen.contains("40 120"), "looking changes nothing: {seen:?}");
    phone.type_in(1, "stty size; echo thr''ee\n");
    assert!(phone.until("three\r\n").contains("20 40"));
    desk.type_in(1, "stty size; echo fo''ur\n");
    assert!(since(desk.until("four\r\n"), "three\r\n").contains("40 120"));
}

/// The size of the session. Asked on the screen's own connection, so the answer comes after what
/// the screen said before. Output that is on the way is read past and lost.
fn size(screen: &mut Screen) -> (u16, u16) {
    let size = screen.conn.info().unwrap().size;
    (size.cols, size.rows)
}

/// Says what fits, and returns the size that the session has then.
fn fits(screen: &mut Screen, cols: u16, rows: u16) -> (u16, u16) {
    screen.sender.fits(kr_wire::TermSize { cols, rows }, (0, 0)).unwrap();
    size(screen)
}

#[test]
fn a_session_that_only_one_screen_shows_takes_its_size_at_once() {
    let session = Session::start_as("lone", |start| {
        start.size = kr_wire::TermSize { cols: 90, rows: 30 };
    });
    let mut one = session.attach("one/screen");
    // Opening is enough, and so are turning and the keyboard. The same phone's other screen is
    // not somebody else.
    assert_eq!(fits(&mut one, 40, 20), (40, 20));
    assert_eq!(fits(&mut one, 80, 25), (80, 25));
    let mut again = session.attach("one/other");
    assert_eq!(fits(&mut again, 41, 21), (41, 21));
    drop(again);

    // With a second phone the size stays until somebody types.
    let mut two = session.attach("two/screen");
    assert_eq!(fits(&mut two, 50, 22), (41, 21));
    assert_eq!(fits(&mut one, 60, 23), (41, 21));
    two.type_in(1, "\n");
    assert_eq!(size(&mut two), (50, 22));
    drop(two);
    until("the second phone is gone", || fits(&mut one, 61, 24) == (61, 24));

    // And so it does with a window at the desk.
    let mut desk = session.attach_as("desk", true);
    assert_eq!(fits(&mut desk, 120, 40), (61, 24));
    assert_eq!(fits(&mut one, 62, 25), (61, 24));
    desk.type_in(1, "\n");
    assert_eq!(size(&mut desk), (120, 40));
    drop(desk);
    until("the window is gone", || fits(&mut one, 63, 26) == (63, 26));

    // A window that opens a session which nobody shows is the only one too. It says what fits
    // before it asks for the output.
    one.type_in(1, "\n");
    assert_eq!(size(&mut one), (63, 26));
    drop(one);
    let mut desk = Conn::connect(&session.socket, "another desk", true).unwrap();
    let mut sender = desk.sender().unwrap();
    until("the phone is gone", || {
        sender.fits(kr_wire::TermSize { cols: 70, rows: 24 }, (0, 0)).unwrap();
        desk.info().unwrap().size.cols == 70
    });
    desk.attach(From::Start).unwrap();
    // The phone that typed last comes back by itself, and another window opens.
    let mut one = session.attach("one/screen");
    assert_eq!(fits(&mut one, 63, 26), (70, 24));
    let mut third = session.attach_as("third desk", true);
    assert_eq!(fits(&mut third, 100, 40), (70, 24));
}
