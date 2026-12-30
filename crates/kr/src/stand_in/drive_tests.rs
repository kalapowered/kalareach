// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The program is a script here, the plugin is the test, and so is what connects to the sockets.

use super::super::{Wraps, group_runs};
use super::*;
use kr_plugin_api::stand_in::Happened as H;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

/// Its server gives back what it gets, and its screen stays until it is ended.
const PROGRAM: &str = r#"#!/bin/sh
echo $$ >>"$0.pids"
case $1 in
serve) exec cat ;;
draw) exec sleep 60 ;;
stays) trap '' TERM HUP INT; echo >"$0.stays"; exec sleep 60 ;;
fails) echo last; exit 3 ;;
floods) seq 100000 ;;
endless) head -c 1000001 /dev/zero | tr '\0' x | sed 's/x/é/g'; echo; cat ;;
chatty) cat >/dev/null; seq 100000; echo >"$0.saved" ;;
esac
"#;

struct Test {
    folder: PathBuf,
    told: mpsc::UnboundedReceiver<(H, Vec<u8>)>,
    asks: mpsc::UnboundedSender<Asks>,
    ran: Option<tokio::task::JoinHandle<Result<u8, Plainly>>>,
    count: std::cell::Cell<u64>,
    keeps_up: std::rc::Rc<std::cell::Cell<bool>>,
    stalled: std::rc::Rc<std::cell::Cell<bool>>,
}

type Line = (Lines<BufReader<OwnedReadHalf>>, OwnedWriteHalf);

impl Test {
    /// Runs in a thread of its own runtime's, as the module isn't `Send`.
    fn new(name: &str) -> Test {
        Test::with(name, None)
    }

    fn with(name: &str, proxy: Option<(Proxy, mpsc::UnboundedReceiver<Head>)>) -> Test {
        let folder = std::env::temp_dir().join(format!("kr-si-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join("p");
        std::fs::write(&program, PROGRAM).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        // It can't run while another test starts a process that still has it open.
        let end = Instant::now() + Duration::from_secs(10);
        while let Err(why) = std::process::Command::new(&program).status() {
            assert!(Instant::now() < end, "{why}");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_file(folder.join("p.pids")).unwrap();
        let (tell, told) = mpsc::unbounded_channel();
        let (asks, asked) = mpsc::unbounded_channel();
        let at = folder.clone();
        let keeps_up = std::rc::Rc::new(std::cell::Cell::new(true));
        let does = keeps_up.clone();
        let stalled = std::rc::Rc::new(std::cell::Cell::new(false));
        let gives_up = stalled.clone();
        let ran = tokio::task::spawn_local(async move {
            let place = Place {
                wraps: Wraps { name: "p".to_owned(), packages: Vec::new() },
                program,
                main: at.join("run").join("main"),
                beside: at.join("run").join("screen"),
                watch: None,
            };
            let tell = move |happened: H, tail: &[u8]| {
                let _ = tell.send((happened, tail.to_vec()));
            };
            let keeps_up = Box::new(move || does.get());
            let stalled = Box::new(move |_: &str| gives_up.set(true));
            let module = Module { tell: Box::new(tell), keeps_up, stalled, asks: asked };
            drive(&place, &at, proxy, module).await
        });
        Test { folder, told, asks, ran: Some(ran), count: Default::default(), keeps_up, stalled }
    }

    async fn act_with(&self, act: Act, tail: &str) -> Result<(), Error> {
        let (answer, answered) = tokio::sync::oneshot::channel();
        let answer: Answer = Box::new(move |done| drop(answer.send(done)));
        self.count.set(self.count.get() + 1);
        assert!(self.asks.send(Asks::Act(self.count.get(), act, tail.into(), answer)).is_ok());
        let answered = timeout(Duration::from_secs(60), answered).await.expect("no answer came");
        answered.expect("each act has its answer").map_err(|(error, _)| error)
    }

    async fn act(&self, act: Act) -> Result<(), Error> {
        self.act_with(act, "").await
    }

    /// Whether it can be told more. The driver looks before it waits, so it has something to do then.
    async fn keeps_up(&self, does: bool) {
        self.keeps_up.set(does);
        self.act(Act::Go).await.unwrap();
    }

    async fn serve(&self, word: &str) {
        let args = vec![word.to_owned()];
        let (set, unset) = Default::default();
        self.act(Act::Serve { args, set, unset, frames: Frames::Lines }).await.unwrap();
    }

    async fn draw(&self, word: &str) {
        let args = vec![word.to_owned()];
        let (set, unset) = Default::default();
        self.act(Act::Draw { args, set, unset }).await.unwrap();
    }

    async fn next(&mut self) -> (H, String) {
        let next = timeout(Duration::from_secs(10), self.told.recv()).await.expect("nothing came");
        let (happened, tail) = next.unwrap();
        (happened, String::from_utf8(tail).unwrap())
    }

    /// The next message: from whom, its number, its id and its text.
    async fn message(&mut self) -> (Side, u64, Option<String>, String) {
        match self.next().await {
            (H::Message { from, message, id, .. }, tail) => (from, message, id, tail),
            other => panic!("no message: {other:?}"),
        }
    }

    async fn join(&self, socket: &str) -> Line {
        let socket = self.folder.join("run").join(socket);
        for _ in 0..200 {
            if let Ok(stream) = UnixStream::connect(&socket).await {
                let (read, write) = stream.into_split();
                return (BufReader::new(read).lines(), write);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no socket");
    }

    /// The numbers of the processes that were started, in order.
    fn pids(&self) -> Vec<u32> {
        let pids = std::fs::read_to_string(self.folder.join("p.pids")).unwrap_or_default();
        pids.lines().map(|line| line.parse().unwrap()).collect()
    }

    async fn until(&self, not: &str, is: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !is() {
            assert!(Instant::now() < end, "{not}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until so many have said who they are.
    async fn started(&self, count: usize) {
        self.until("too few started", || self.pids().len() >= count).await;
    }

    /// How it ended, with nothing left of it.
    async fn over(mut self) -> Result<u8, Plainly> {
        let ran = self.ran.take().unwrap();
        let over = timeout(Duration::from_secs(60), ran).await.expect("it goes on").unwrap();
        // SAFETY: takes no pointer, and signal 0 only asks.
        let left = |pid: &u32| unsafe { libc::kill(*pid as libc::pid_t, 0) == 0 };
        // One that was only asked to end may take a moment.
        let until = Instant::now() + Duration::from_secs(10);
        while self.pids().iter().any(left) {
            assert!(Instant::now() < until, "something stayed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!self.folder.join("run").join("main").exists());
        std::fs::remove_dir_all(&self.folder).unwrap();
        over
    }
}

/// Runs the test on one thread, as a stand-in runs.
fn local(test: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, test);
}

#[test]
fn passes_messages_between_all_three() {
    local(async {
        let mut test = Test::new("passes");
        test.act(Act::Go).await.unwrap();
        test.serve("serve").await;
        test.act(Act::Listen { frames: Frames::Lines }).await.unwrap();
        test.draw("draw").await;

        let (mut screen, mut to) = test.join("screen").await;
        assert!(
            matches!(test.next().await.0, H::Connected { pid, .. } if pid == std::process::id())
        );
        let (mut main, mut from_main) = test.join("main").await;
        assert!(matches!(test.next().await.0, H::Joined { .. }));

        // A request of the screen's goes to the server under another id, and the answer back.
        to.write_all(b"{\"id\":7,\"method\":\"open\"}\n").await.unwrap();
        let (from, message, id, text) = test.message().await;
        assert_eq!((from, id.as_deref()), (Side::Screen, Some("7")));
        assert_eq!(text, r#"{"id":7,"method":"open"}"#);
        let pass = |message, to, id: &str| Act::Pass {
            message,
            to,
            conn: None,
            id: Some(id.to_owned()),
            around: None,
        };
        test.act(pass(message, Side::Server, "\"kr-1\"")).await.unwrap();
        let (from, message, id, _) = test.message().await;
        assert_eq!((from, id.as_deref()), (Side::Server, Some("\"kr-1\"")));
        test.act(pass(message, Side::Screen, "7")).await.unwrap();
        let line = screen.next_line().await.unwrap().unwrap();
        assert_eq!(line, r#"{"id":7,"method":"open"}"#);
        // The main process gets the same one with words around it.
        let around = Some((r#"{"kind":"server","message":"#.to_owned(), "}".to_owned()));
        test.act(Act::Pass { message, to: Side::Main, conn: None, id: None, around })
            .await
            .unwrap();
        let line = main.next_line().await.unwrap().unwrap();
        assert_eq!(line, r#"{"kind":"server","message":{"id":"kr-1","method":"open"}}"#);
        let missing = test.act(pass(message + 5, Side::Screen, "7")).await;
        assert_eq!(missing, Err(Error::NotFound));

        from_main.write_all(b"stop\n").await.unwrap();
        let (told, text) = test.next().await;
        assert!(matches!(told, H::Told) && text == "stop");
        // The person's words may have been said, so the plain program can't have them any more.
        test.act(Act::Later { text: None, args: None }).await.unwrap();
        assert_eq!(test.act(Act::Plain).await, Err(Error::NotAllowed));

        // What the main process is told last still arrives.
        test.act_with(Act::Tell, "bye").await.unwrap();
        let leave = Act::Leave { code: 5, text: None };
        test.act(leave).await.unwrap();
        assert_eq!(main.next_line().await.unwrap().as_deref(), Some("bye"));
        assert_eq!(main.next_line().await.unwrap(), None);
        assert_eq!(test.over().await, Ok(5));
    });
}

#[test]
fn a_long_message_comes_short_and_is_passed_on_whole() {
    local(async {
        let mut test = Test::new("long");
        test.serve("serve").await;
        let long =
            format!(r#"{{"id":1,"result":{{"text":"{}","last":true}}}}"#, "x".repeat(1 << 20));
        test.act_with(Act::Send { to: Side::Server, conn: None }, &long).await.unwrap();
        let (told, text) = test.next().await;
        let H::Message { message, size, short: true, .. } = told else { panic!("{told:?}") };
        assert_eq!(size, long.len() as u64);
        let text: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(text["result"]["last"], true);
        let (mut main, _to) = test.join("main").await;
        assert!(matches!(test.next().await.0, H::Joined { .. }));
        test.act(Act::Pass { message, to: Side::Main, conn: None, id: None, around: None })
            .await
            .unwrap();
        assert_eq!(main.next_line().await.unwrap().unwrap(), long);
        test.act(Act::Leave { code: 0, text: None }).await.unwrap();
        assert_eq!(test.over().await, Ok(0));
    });
}

#[test]
fn a_long_line_that_is_no_message_is_cut() {
    local(async {
        let mut test = Test::new("text");
        let args = vec!["endless".to_owned()];
        let (set, unset) = Default::default();
        test.act(Act::Serve { args, set, unset, frames: Frames::Text }).await.unwrap();
        let (told, text) = test.next().await;
        assert!(matches!(told, H::Message { size: 2_000_002, short: true, .. }), "{told:?}");
        assert_eq!(text, "é".repeat(WHOLE / 2));
        test.act(Act::Leave { code: 0, text: None }).await.unwrap();
        assert_eq!(test.over().await, Ok(0));
    });
}

#[test]
fn a_new_connection_ends_the_last_one_and_gets_none_of_its_replies() {
    local(async {
        let mut test = Test::new("replaced");
        test.act(Act::Listen { frames: Frames::Lines }).await.unwrap();
        test.draw("draw").await;
        let (mut old, _to_old) = test.join("screen").await;
        let H::Connected { conn: first, .. } = test.next().await.0 else { panic!() };
        let (mut new, mut to_new) = test.join("screen").await;
        let H::Connected { conn: second, .. } = test.next().await.0 else { panic!() };
        assert_eq!(old.next_line().await.unwrap(), None);
        let to = |conn| Act::Send { to: Side::Screen, conn: Some(conn) };
        assert_eq!(test.act_with(to(first), "late").await, Err(Error::Gone));
        test.act_with(to(second), "{}").await.unwrap();
        assert_eq!(new.next_line().await.unwrap().as_deref(), Some("{}"));
        // The end of the first one is no news. That of the second one is.
        to_new.write_all(b"{\"id\":1}\n").await.unwrap();
        assert_eq!(test.message().await.2.as_deref(), Some("1"));
        drop((new, to_new));
        assert!(matches!(test.next().await.0, H::Disconnected));
        test.act(Act::Leave { code: 0, text: None }).await.unwrap();
        assert_eq!(test.over().await, Ok(0));
    });
}

/// The port may be anybody's from then on, and a screen can take a while to end.
#[test]
fn nothing_goes_to_a_server_that_broke_while_the_screen_ends() {
    local(async {
        let proxy = Proxy::listen(Duration::from_secs(12)).await.unwrap();
        let front = proxy.0.url().strip_prefix("http://").unwrap().to_owned();
        let mut test = Test::with("port", Some(proxy));
        let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("http://{}", port.local_addr().unwrap());
        let word = [("the-long-word-of-ours".to_owned(), "theirs".to_owned())];
        test.serve("serve").await;
        // Another program's port. The word that the proxy puts in is none of its business.
        let act = Act::Proxy { target: target.clone(), change: word.into(), show: Vec::new() };
        assert_eq!(test.act(act).await, Err(Error::NotAllowed));
        // The next server has it from us, so it listens there too.
        // SAFETY: takes no pointer. The socket is this test's own.
        unsafe { libc::fcntl(port.as_raw_fd(), libc::F_SETFD, 0) };
        let aim = |ours: &[&str]| {
            let change =
                ours.iter().map(|ours| ((*ours).to_owned(), "theirs".to_owned())).collect();
            test.act(Act::Proxy { target: target.clone(), change, show: Vec::new() })
        };
        test.serve("serve").await;
        // Every request has such a word.
        assert_eq!(aim(&[""]).await, Err(Error::NotAllowed));
        assert_eq!(aim(&["the-long-word-of-ours", "GET"]).await, Err(Error::NotAllowed));
        assert_eq!(aim(&[]).await, Err(Error::NotAllowed));
        aim(&["the-long-word-of-ours"]).await.unwrap();
        test.started(2).await;
        test.draw("stays").await;
        test.until("it isn't there", || test.folder.join("p.stays").exists()).await;
        let mut screen = tokio::net::TcpStream::connect(&front).await.unwrap();
        let ours = b"GET / HTTP/1.1\r\nhost: x\r\nword: the-long-word-of-ours\r\n\r\n";
        screen.write_all(ours).await.unwrap();
        let head = loop {
            if let (H::Head { head, .. }, _) = test.next().await {
                break head;
            }
        };
        test.act(Act::Let { head, pass: true }).await.unwrap();
        let came = timeout(Duration::from_secs(10), port.accept()).await;
        let (_server, _) = came.expect("nothing came to the server").unwrap();
        let closed = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            // SAFETY: takes no pointer. The process is this test's own.
            unsafe { libc::kill(test.pids()[1] as libc::pid_t, libc::SIGKILL) };
            let read = tokio::io::AsyncReadExt::read(&mut screen, &mut [0; 1]).await;
            assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
            Instant::now()
        };
        let ended = async {
            test.act(Act::EndScreen).await.unwrap();
            Instant::now()
        };
        let (closed, ended) = tokio::join!(closed, ended);
        assert!(closed + Duration::from_secs(1) < ended, "it was closed only after the screen");
        test.act(Act::Leave { code: 0, text: None }).await.unwrap();
        assert_eq!(test.over().await, Ok(0));
    });
}

#[test]
fn tells_only_of_what_ended_by_itself() {
    local(async {
        let mut test = Test::new("ended");
        test.act(Act::Go).await.unwrap();
        test.draw("draw").await;
        test.started(1).await;
        test.draw("draw").await;
        let first = test.pids()[0];
        assert!(!group_runs(first));
        test.act(Act::EndScreen).await.unwrap();
        test.serve("serve").await;
        test.act(Act::EndServer { leave: false }).await.unwrap();
        test.serve("serve").await;
        test.act(Act::EndServer { leave: true }).await.unwrap();
        // A late reply for one before it isn't for this one.
        test.serve("serve").await;
        let now = test.count.get();
        let to = |conn| Act::Send { to: Side::Server, conn: Some(conn) };
        assert_eq!(test.act_with(to(now - 2), "{\"id\":1}").await, Err(Error::Gone));
        test.act_with(to(now), "{\"id\":2}").await.unwrap();
        assert_eq!(test.message().await.2.as_deref(), Some("2"));
        // This one says something and breaks, and both come, in this order.
        let args = vec!["fails".to_owned()];
        let (set, unset) = Default::default();
        test.act(Act::Serve { args, set, unset, frames: Frames::Text }).await.unwrap();
        let broke = test.count.get();
        let (from, _, _, text) = test.message().await;
        assert_eq!((from, text.as_str()), (Side::Server, "last"));
        assert!(
            matches!(test.next().await.0, H::Ended { side: Side::Server, code: 3, of } if of == broke)
        );
        test.draw("fails").await;
        assert!(
            matches!(test.next().await.0, H::Ended { side: Side::Screen, code: 3, of } if of == test.count.get())
        );
        // The person has said nothing yet, so the program can still run plainly.
        test.serve("serve").await;
        test.act(Act::Plain).await.unwrap();
        assert!(test.over().await.is_err());
    });
}

#[test]
fn a_server_that_says_too_much_waits_for_the_plugin() {
    local(async {
        let mut test = Test::new("floods");
        test.act(Act::Go).await.unwrap();
        test.keeps_up(false).await;
        let args = vec!["floods".to_owned()];
        let (set, unset) = Default::default();
        test.act(Act::Serve { args, set, unset, frames: Frames::Text }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(test.told.try_recv().is_err());
        assert!(test.pids().iter().all(|pid| group_runs(*pid)), "it should wait");
        test.keeps_up(true).await;
        for line in 1..=100_000 {
            assert_eq!(test.message().await.3, line.to_string());
            // Near its end, so that it has gone and the pipe still has its last words.
            if line == 95_000 {
                test.keeps_up(false).await;
                tokio::time::sleep(2 * REST).await;
                test.keeps_up(true).await;
            }
        }
        assert!(matches!(test.next().await.0, H::Ended { side: Side::Server, code: 0, .. }));
        test.act(Act::Plain).await.unwrap();
        assert!(test.over().await.is_err());
    });
}

#[test]
fn a_server_that_says_much_as_it_ends_has_the_time_to_save() {
    local(async {
        let leave = || Act::Leave { code: 0, text: None };
        for end in [leave(), Act::EndServer { leave: false }, Act::EndServer { leave: true }] {
            let leaves = matches!(end, Act::Leave { .. });
            let test = Test::new("chatty");
            test.act(Act::Go).await.unwrap();
            test.serve("chatty").await;
            test.keeps_up(false).await;
            let asked = Instant::now();
            test.act(end).await.unwrap();
            let saved = test.folder.join("p.saved");
            while !saved.exists() {
                assert!(asked.elapsed() < LEAVE, "it waited for a reader");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if !leaves {
                test.act(leave()).await.unwrap();
            }
            assert_eq!(test.over().await, Ok(0));
        }
    });
}

#[test]
fn what_a_screen_said_before_it_went_is_told_also_when_it_can_not_be_written_to() {
    local(async {
        let mut test = Test::new("last-words");
        test.act(Act::Listen { frames: Frames::Lines }).await.unwrap();
        test.draw("draw").await;
        let (screen, mut to) = test.join("screen").await;
        let H::Connected { conn, .. } = test.next().await.0 else { panic!() };
        test.keeps_up(false).await;
        to.write_all(b"{\"id\":1}\n").await.unwrap();
        drop((screen, to));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let send = Act::Send { to: Side::Screen, conn: Some(conn) };
        assert_eq!(test.act_with(send, "{}").await, Err(Error::Gone));
        test.keeps_up(true).await;
        assert_eq!(test.message().await.2.as_deref(), Some("1"));
        assert!(matches!(test.next().await.0, H::Disconnected));
        test.act(Act::Leave { code: 0, text: None }).await.unwrap();
        assert_eq!(test.over().await, Ok(0));
    });
}

#[test]
fn a_connection_of_an_earlier_screen_is_not_the_new_ones() {
    local(async {
        let mut test = Test::new("earlier");
        test.act(Act::Listen { frames: Frames::Lines }).await.unwrap();
        test.draw("draw").await;
        // It waits unseen until another screen runs.
        test.keeps_up(false).await;
        let (mut old, mut to_old) = test.join("screen").await;
        to_old.write_all(b"{\"id\":1}\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        test.draw("draw").await;
        test.keeps_up(true).await;
        assert_eq!(old.next_line().await.unwrap(), None);
        let (_new, mut to_new) = test.join("screen").await;
        let told = test.next().await;
        assert!(matches!(told.0, H::Connected { .. }), "{told:?}");
        to_new.write_all(b"{\"id\":2}\n").await.unwrap();
        assert_eq!(test.message().await.2.as_deref(), Some("2"));
        test.act(Act::Leave { code: 0, text: None }).await.unwrap();
        assert_eq!(test.over().await, Ok(0));
    });
}

/// It came and went while the plugin was busy.
#[test]
fn what_a_short_screen_said_comes_before_its_end() {
    local(async {
        let mut test = Test::new("short");
        test.act(Act::Listen { frames: Frames::Lines }).await.unwrap();
        test.draw("draw").await;
        test.started(1).await;
        test.keeps_up(false).await;
        // It has gone before anybody could take its connection.
        let mut screen =
            std::os::unix::net::UnixStream::connect(test.folder.join("run").join("screen"))
                .unwrap();
        std::io::Write::write_all(&mut screen, b"{\"id\":1}\n").unwrap();
        drop(screen);
        // SAFETY: takes no pointer. The process is this test's own.
        unsafe { libc::kill(test.pids()[0] as libc::pid_t, libc::SIGKILL) };
        tokio::time::sleep(Duration::from_millis(400)).await;
        test.keeps_up(true).await;
        let (told, _) = test.next().await;
        assert!(matches!(told, H::Connected { .. }), "{told:?}");
        assert_eq!(test.message().await.2.as_deref(), Some("1"));
        assert!(matches!(test.next().await.0, H::Disconnected));
        assert!(matches!(test.next().await.0, H::Ended { side: Side::Screen, code: 137, .. }));
        test.act(Act::Leave { code: 0, text: None }).await.unwrap();
        assert_eq!(test.over().await, Ok(0));
    });
}

#[test]
fn a_plugin_that_fails_leaves_the_person_with_a_terminal() {
    local(async {
        // Before the person has said something, that is the plain program.
        let test = Test::new("fails-early");
        test.act(Act::Go).await.unwrap();
        test.serve("serve").await;
        test.draw("draw").await;
        assert!(test.asks.send(Asks::Failed("it broke".to_owned())).is_ok());
        assert_eq!(test.over().await, Err("it broke".into()));

        // After that it is the shell, and how to go on.
        let mut test = Test::new("fails-late");
        test.act(Act::Listen { frames: Frames::Lines }).await.unwrap();
        test.draw("draw").await;
        let _screen = test.join("screen").await;
        assert!(matches!(test.next().await.0, H::Connected { .. }));
        let by_hand = |args| Act::Later { text: Some("Go on with: p go".to_owned()), args };
        test.act(by_hand(None)).await.unwrap();
        assert!(test.asks.send(Asks::Failed("it broke".to_owned())).is_ok());
        assert_eq!(test.over().await, Ok(1));

        // Or the plain program itself goes on, once nothing of ours runs any more.
        let test = Test::new("fails-and-goes-on");
        test.serve("serve").await;
        test.draw("draw").await;
        let args = Some(vec!["go".to_owned(), "1".to_owned()]);
        test.act(by_hand(args.clone())).await.unwrap();
        assert!(test.asks.send(Asks::Failed("it broke".to_owned())).is_ok());
        let over = test.over().await;
        assert_eq!(over, Err(Plainly { why: "it broke".to_owned(), args }));
    });
}

#[test]
fn a_plugin_that_says_nothing_gives_way_to_the_plain_program() {
    local(async {
        for (says, limit) in [(false, "10 seconds"), (true, "30 seconds")] {
            let test = Test::new("silent");
            if says {
                test.act(Act::Go).await.unwrap();
            }
            let stalled = test.stalled.clone();
            tokio::time::pause();
            let over = test.over().await;
            assert!(over.is_err_and(|plain| plain.why.contains(limit)));
            assert!(stalled.get());
            tokio::time::resume();
        }
    });
}

#[test]
fn a_plugin_that_never_shows_a_screen_gives_way_too() {
    local(async {
        let waits = async |seconds| {
            tokio::time::pause();
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            tokio::time::resume();
        };
        // What it tells the person is no progress, but a program that it starts is.
        let test = Test::new("no-screen");
        test.act(Act::Go).await.unwrap();
        test.act(Act::Listen { frames: Frames::Lines }).await.unwrap();
        waits(170).await;
        test.serve("serve").await;
        waits(170).await;
        test.act(Act::Say { text: "Starting ...".to_owned() }).await.unwrap();
        let stalled = test.stalled.clone();
        assert!(!stalled.get());
        tokio::time::pause();
        let over = timeout(Duration::from_secs(20), test.over()).await.expect("it gives way");
        tokio::time::resume();
        assert!(over.is_err_and(|plain| plain.why.contains("180 seconds")));
        assert!(stalled.get());

        // Once its screen runs, it may be as quiet as the person.
        let test = Test::new("quiet");
        test.act(Act::Go).await.unwrap();
        test.serve("serve").await;
        test.draw("draw").await;
        waits(600).await;
        test.act(Act::Leave { code: 0, text: None }).await.unwrap();
        let stalled = test.stalled.clone();
        assert_eq!(test.over().await, Ok(0));
        assert!(!stalled.get());
    });
}

#[test]
fn a_kill_signal_goes_to_the_plugin_which_then_leaves() {
    // The signal is for the whole process, so this runs in one of its own.
    if std::env::var_os("KR_TEST_SIGNAL").is_none() {
        let us = std::env::current_exe().unwrap();
        let name = "stand_in::drive::tests::a_kill_signal_goes_to_the_plugin_which_then_leaves";
        let ran = std::process::Command::new(us)
            .args(["--exact", name, "--test-threads=1"])
            .env("KR_TEST_SIGNAL", "1")
            .output()
            .unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stdout));
        return;
    }
    local(async {
        let mut test = Test::new("signal");
        test.act(Act::Go).await.unwrap();
        test.draw("draw").await;
        // SAFETY: takes no pointer.
        unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
        assert!(matches!(test.next().await.0, H::Signal { code: 143, gone: false }));
        // It has time to take back what it told others, and the screen has gone already.
        assert_eq!(test.act_with(Act::Tell, "x").await, Err(Error::Gone));
        // Nothing starts any more, whatever the plugin had in mind.
        let (args, set, unset) = Default::default();
        assert_eq!(test.act(Act::Draw { args, set, unset }).await, Err(Error::NotAllowed));
        test.act(Act::Leave { code: 143, text: None }).await.unwrap();
        assert_eq!(test.over().await, Ok(143));
        for fails in [false, true] {
            let mut test = Test::new("signal-early");
            test.act(Act::Go).await.unwrap();
            // SAFETY: takes no pointer.
            unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
            assert!(matches!(test.next().await.0, H::Signal { .. }));
            if fails {
                assert!(test.asks.send(Asks::Failed("it broke".to_owned())).is_ok());
            } else {
                assert_eq!(test.act(Act::Plain).await, Err(Error::NotAllowed));
            }
            assert_eq!(test.over().await, Ok(143), "the person has left");
        }
        // Nor what was to come in the place of a screen that takes its time.
        let mut test = Test::new("instead");
        test.draw("stays").await;
        test.until("it isn't there", || test.folder.join("p.stays").exists()).await;
        let (args, set, unset) = Default::default();
        let draws = test.act(Act::Draw { args, set, unset });
        let leaves = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            // SAFETY: takes no pointer.
            unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
        };
        assert_eq!(tokio::join!(draws, leaves).0, Err(Error::NotAllowed));
        assert_eq!(test.pids().len(), 1, "another one started");
        assert!(matches!(test.next().await.0, H::Signal { code: 143, .. }));
        test.act(Act::Leave { code: 143, text: None }).await.unwrap();
        assert_eq!(test.over().await, Ok(143));
        // The plain program doesn't start either, if they leave while the server takes its time.
        let test = Test::new("leaves");
        test.serve("stays").await;
        test.until("it isn't there", || test.folder.join("p.stays").exists()).await;
        test.act(Act::Plain).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        // SAFETY: takes no pointer.
        unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
        assert_eq!(test.over().await, Ok(143), "the plain program started");
    });
}
