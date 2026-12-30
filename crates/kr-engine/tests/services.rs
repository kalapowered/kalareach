// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin can ask for: files, its own program, HTTP and streams.

mod support;

use kr_engine::api::{Error, Http, OWN_FILES, On, Reply, Want};
use kr_engine::{Limits, Stream, Wrong};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};
use support::{Heard, Plugin, failed, limits, local, next, runtime, stream};

#[test]
fn it_reads_its_files_and_no_others() {
    let plugin = Plugin::start("reads", limits());
    std::fs::write(plugin.theirs("a.txt"), "0123456789").unwrap();
    std::fs::write(plugin.folder.join("secret"), "x").unwrap();
    let read = |path: String, from, most| plugin.get(Want::Read { path, from, most }, &[]);
    let (reply, bytes) = read(plugin.theirs("a.txt"), 2, 3);
    assert!(matches!(reply, Reply::Bytes { size: 10 }) && bytes == b"234", "{reply:?}");
    assert_eq!(read(plugin.theirs("a.txt"), 20, 3).1, b"");
    assert_eq!(failed(&read(plugin.theirs("none"), 0, 3).0), Error::NotFound);
    let secret = plugin.folder.join("secret").to_str().unwrap().to_owned();
    for path in [secret, plugin.theirs("../secret"), "/net/x".into(), "a.txt".into()] {
        assert_eq!(failed(&read(path.clone(), 0, 3).0), Error::NotAllowed, "{path}");
    }
    // A folder is no file.
    assert_eq!(failed(&read(plugin.theirs(""), 0, 3).0), Error::Failed);

    let (reply, _) = plugin.get(Want::Look { path: plugin.theirs("a.txt") }, &[]);
    let Reply::File { file: Some(file) } = reply else { panic!("{reply:?}") };
    assert_eq!((file.name.as_str(), file.size, file.folder), ("a.txt", 10, false));
    let (reply, _) = plugin.get(Want::Look { path: plugin.theirs("none") }, &[]);
    assert!(matches!(reply, Reply::File { file: None }));
    let (reply, _) = plugin.get(Want::List { path: plugin.theirs("") }, &[]);
    let Reply::Files { files } = reply else { panic!("{reply:?}") };
    assert_eq!(files.len(), 1);
}

#[test]
fn it_writes_only_into_its_own_folder() {
    let plugin = Plugin::start("writes", limits());
    let write = |name: &str, bytes: &[u8]| plugin.get(Want::Write { name: name.into() }, bytes).0;
    assert!(matches!(write("hooks.json", b"one"), Reply::Done));
    assert!(matches!(write("hooks.json", b"two"), Reply::Done));
    assert_eq!(std::fs::read(plugin.folder.join("own/hooks.json")).unwrap(), b"two");
    for name in ["../out", "a/b", "", ".new", "C:x", "a\\b", "nul\0"] {
        assert_eq!(failed(&write(name, b"x")), Error::NotAllowed, "{name}");
    }
    let large = vec![0; 10 << 20];
    for name in ["1", "2", "3", "4", "5", "6", "1", "2"] {
        assert!(matches!(write(name, &large), Reply::Done), "{name}");
    }
    assert_eq!(failed(&write("7", &large)), Error::TooLarge);
    assert!(!plugin.folder.join("own/7").exists());
    let remove = |name: &str| plugin.get(Want::Remove { name: name.into() }, &[]).0;
    assert!(matches!(remove("6"), Reply::Done) && matches!(remove("6"), Reply::Done));
    assert_eq!(failed(&remove("../theirs")), Error::NotAllowed);
    assert!(matches!(write("7", &large), Reply::Done));
    let there = std::fs::read_dir(plugin.folder.join("own")).unwrap().count();
    for one in there..OWN_FILES {
        std::fs::write(plugin.folder.join(format!("own/small-{one}")), "").unwrap();
    }
    assert_eq!(failed(&write("one-more", b"")), Error::TooLarge);
    assert!(matches!(write("hooks.json", b"three"), Reply::Done));
}

#[test]
fn it_finds_where_a_line_begins() {
    let plugin = Plugin::start("lines", limits());
    let path = plugin.theirs("log");
    // The chunks that are looked at are 64 KiB long.
    let long = "x".repeat(100_000);
    std::fs::write(&path, format!("first\n{long}\nthird\n")).unwrap();
    let before = |at, lines| {
        let want = Want::LineBefore { path: path.clone(), at, lines };
        let (Reply::Place { at }, _) = plugin.get(want, &[]) else { panic!() };
        at
    };
    let third = 6 + 100_001;
    assert_eq!(before(third + 2, 0), third);
    assert_eq!(before(third, 0), third);
    assert_eq!(before(third + 2, 1), 6);
    assert_eq!(before(third + 2, 2), 0);
    assert_eq!(before(third + 2, 9), 0);
    assert_eq!(before(u64::MAX, 1), third);
}

#[test]
fn it_follows_a_file_that_grows() {
    let plugin = Plugin::start("follows", limits());
    let path = plugin.theirs("log");
    let want = Want::Follow { path: path.clone(), from: 0, every: 20, cut: Some(20) };
    let of = stream(&plugin.get(want, &[]).0);
    // It isn't there yet, and then half a line is.
    let nothing = plugin.get(Want::Next { of, most: 1000, lines: true, now: true }, &[]);
    assert!(matches!(nothing, (Reply::Piece(piece), bytes) if bytes.is_empty() && !piece.over));
    plugin.ask(Want::Next { of, most: 1000, lines: true, now: false }, &[]);
    std::thread::sleep(Duration::from_millis(100));
    let mut file = std::fs::File::create(&path).unwrap();
    file.write_all(b"{\"a\":1}\n{\"pict").unwrap();
    let (Reply::Piece(piece), bytes) = plugin.reply() else { panic!() };
    assert_eq!((piece.at, piece.starts, bytes), (0, vec![0], b"{\"a\":1}\n".to_vec()));
    plugin.ask(Want::Next { of, most: 1000, lines: true, now: false }, &[]);
    std::thread::sleep(Duration::from_millis(100));
    let picture = "x".repeat(3 << 20);
    file.write_all(format!("ure\":\"{picture}\"}}\n{{\"b\":2}}\n").as_bytes()).unwrap();
    let (Reply::Piece(piece), bytes) = plugin.reply() else { panic!() };
    let after = 8 + 12 + picture.len() as u64 + 3;
    let half = "x".repeat(10);
    let hash = "3bea8a9a07c1e8dc";
    let note = format!("\\u0000{} {hash}\\u0000", picture.len());
    let cut = format!("{{\"picture\":\"{half}{note}{half}\"}}\n");
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with(&cut), "{text}");
    if text.len() == cut.len() {
        // The one behind it had not been read yet.
        assert_eq!(next(&plugin, of, 1000, true).0.starts, [after]);
    } else {
        assert_eq!(piece.starts, [8, after]);
    }
    // It is written anew.
    std::fs::write(&path, "{\"c\":3}\n").unwrap();
    let (piece, text) = next(&plugin, of, 1000, true);
    assert_eq!((piece.again, piece.at, text.as_str()), (true, 0, "{\"c\":3}\n"));
}

#[test]
fn what_a_given_up_request_would_have_taken_comes_with_the_next() {
    let plugin = Plugin::start("given-up", limits());
    let (ours, theirs) = tokio::io::duplex(1 << 16);
    plugin.ask(Want::Join, &[]);
    plugin.hear("the request", |heard| matches!(heard, Heard::Want(..)).then_some(()));
    let asked = plugin.kept.asked.lock().unwrap().pop().unwrap();
    let (reads, writes) = tokio::io::split(theirs);
    let _runs = runtime().enter();
    asked.stream(Stream::new(Box::new(reads), Some(Box::new(writes))));
    let of = stream(&plugin.reply().0);
    let (mut from, mut to) = tokio::io::split(ours);
    let lines: String = (0..3000).map(|n| format!("line {n}\n")).collect();
    let writes = lines.clone();
    let written = runtime().spawn(async move {
        for part in writes.as_bytes().chunks(17) {
            tokio::io::AsyncWriteExt::write_all(&mut to, part).await.unwrap();
            tokio::time::sleep(Duration::from_micros(100)).await;
        }
        to
    });
    // Each second request is given up, some of them in the moment in which they get something.
    let mut text = String::new();
    while text.len() < lines.len() {
        plugin.ask(Want::Next { of, most: 60, lines: true, now: false }, &[]);
        plugin.fault("give-up", &[]);
        plugin.ask(Want::Next { of, most: 60, lines: true, now: false }, &[]);
        plugin.fault("saved", &[]);
        plugin.hear("the last answer", |heard| {
            if let Heard::Reply(_, _, bytes) = heard {
                text += std::str::from_utf8(bytes).unwrap();
            }
            matches!(heard, Heard::Told(..)).then_some(())
        });
        plugin.fault("give-up", &[]);
    }
    assert!(text == lines, "something is lost or twice");
    let _to = runtime().block_on(written).unwrap();
    // And the other way: in the order in which it was told.
    for n in 0..100_u8 {
        plugin.ask(Want::Tell { to: of, on: On::Nobody }, &[n; 100]);
        // For a wish that is over: it isn't sent.
        plugin.ask(Want::Tell { to: of, on: On::Person { person: 2 } }, &[n; 7]);
    }
    let mut came = vec![0; 100 * 100];
    let read = tokio::io::AsyncReadExt::read_exact(&mut from, &mut came);
    runtime().block_on(read).unwrap();
    for _ in 0..100 {
        assert!(matches!(plugin.reply().0, Reply::Done));
        assert_eq!(failed(&plugin.reply().0), Error::NotSent);
    }
    // And one whose wish ends while the other side takes nothing.
    plugin.ask(Want::Tell { to: of, on: On::Nobody }, &vec![1; 1 << 16]);
    assert!(matches!(plugin.reply().0, Reply::Done));
    plugin.ask(Want::Tell { to: of, on: On::Person { person: 1 } }, b"late");
    std::thread::sleep(Duration::from_millis(200));
    plugin.kept.over.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(failed(&plugin.reply().0), Error::NotSent);
    // Nothing of what wasn't sent has come.
    plugin.get(Want::Close { of }, &[]);
    let mut rest = Vec::new();
    let read = tokio::io::AsyncReadExt::read_to_end(&mut from, &mut rest);
    runtime().block_on(tokio::time::timeout(Duration::from_secs(30), read)).unwrap().unwrap();
    assert_eq!(rest, vec![1; 1 << 16]);
    assert!(came.chunks(100).enumerate().all(|(n, part)| part == [n as u8; 100]));
}

/// Serves one answer after the other, each in a connection of its own.
fn serve(answers: Vec<&'static str>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for answer in answers {
            let (mut to, _) = listener.accept().unwrap();
            let mut asked = [0; 4096];
            let _ = to.read(&mut asked);
            for part in answer.split('|') {
                let _ = to.write_all(part.as_bytes());
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    });
    port
}

#[test]
fn it_talks_http_to_its_own_program_and_to_nobody_else() {
    let port = serve(vec![
        "HTTP/1.1 201 Created\r\nX-A: b\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
        // Half an answer.
        "HTTP/1.1 200 OK\r\nContent-Length: 500\r\nConnection: close\r\n\r\nhel",
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n[\"0123456789\",|\"a\"]",
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\ndone",
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\ndata: 1\n|data: |2\n",
    ]);
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let may = move |may: &mut kr_engine::May| {
        may.http = Some(local(move |asked| asked == port || asked == closed));
    };
    let plugin = Plugin::with("http", limits(), may, Default::default());
    let http = |url: String| Http { method: "GET".into(), url, ..Http::default() };
    let get = |url: String| plugin.get(Want::Http(http(url)), &[]);

    let (reply, body) = get(format!("http://127.0.0.1:{port}/a"));
    let Reply::Http { status: 201, headers } = reply else { panic!("{reply:?}") };
    assert!(headers.contains(&("x-a".into(), "b".into())) && body == b"hello");
    assert_eq!(failed(&get(format!("http://127.0.0.1:{port}/b")).0), Error::Unsure);
    assert_eq!(failed(&get(format!("http://127.0.0.1:{closed}/")).0), Error::NotSent);
    for url in ["http://127.0.0.1:1/", "http://example.com/", "https://127.0.0.1/", "x"] {
        assert_eq!(failed(&get(url.into()).0), Error::NotAllowed, "{url}");
    }

    let cut = Http { cut: Some(4), ..http(format!("http://127.0.0.1:{port}/c")) };
    assert_eq!(
        plugin.get(Want::Http(cut), &[]).1,
        b"[\"01\\u000010 84d89877f0d4041e\\u000089\",\"a\"]"
    );

    // What it is for is over, or still goes on.
    let on =
        |person| Http { on: On::Person { person }, ..http(format!("http://127.0.0.1:{port}/d")) };
    assert_eq!(failed(&plugin.get(Want::Http(on(2)), &[]).0), Error::NotSent);
    assert!(matches!(plugin.get(Want::Http(on(1)), &[]).0, Reply::Http { status: 200, .. }));

    let events = Want::HttpStream(http(format!("http://localhost:{port}/events")));
    let of = stream(&plugin.get(events, &[]).0);
    // Each line alone, also if they came at once.
    assert_eq!(next(&plugin, of, 8, true).1, "data: 1\n");
    assert_eq!(next(&plugin, of, 8, true).1, "data: 2\n");
    assert!(next(&plugin, of, 100, true).0.over);
}

#[test]
fn a_slow_look_for_a_port_has_an_end_and_holds_up_only_its_own() {
    let port = serve(vec![
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\none",
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\ntwo",
    ]);
    let may = move |may: &mut kr_engine::May| {
        may.http = Some(local(move |asked| {
            if asked != port {
                std::thread::sleep(Duration::from_secs(3));
            }
            true
        }));
    };
    let plugin = Plugin::with("slow-port", limits(), may, Default::default());
    let http = |port: u16, within| {
        let url = format!("http://127.0.0.1:{port}/");
        Want::Http(Http { method: "GET".into(), url, within, ..Http::default() })
    };
    assert_eq!(plugin.get(http(port, 0), &[]).1, b"one");
    let since = Instant::now();
    plugin.ask(http(1, 1000), &[]);
    // This one is known already.
    assert_eq!(plugin.get(http(port, 0), &[]).1, b"two");
    assert_eq!(failed(&plugin.reply().0), Error::NotSent);
    assert!(since.elapsed() < Duration::from_millis(2900), "{:?}", since.elapsed());
}

#[test]
fn with_too_many_streams_open_nothing_is_begun() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let may = move |may: &mut kr_engine::May| may.http = Some(local(move |asked| asked == port));
    let limits = Limits { streams: 1, ..limits() };
    let plugin = Plugin::with("streams", limits, may, Default::default());
    let follow = Want::Follow { path: plugin.theirs("a"), from: 0, every: 20, cut: None };
    let of = stream(&plugin.get(follow, &[]).0);
    let post =
        Http { method: "POST".into(), url: format!("http://127.0.0.1:{port}/"), ..Http::default() };
    assert_eq!(failed(&plugin.get(Want::HttpStream(post), &[]).0), Error::NotAllowed);
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "it was sent");
    plugin.get(Want::Close { of }, &[]);
    let follow = Want::Follow { path: plugin.theirs("a"), from: 0, every: 20, cut: None };
    stream(&plugin.get(follow, &[]).0);
}

#[test]
fn what_waits_to_be_sent_counts_also_when_nobody_waits_for_it() {
    let limits = Limits { answer: Duration::from_millis(50), ..limits() };
    let plugin = Plugin::start("stuck", limits);
    plugin.ask(forget("a"), &[]);
    plugin.hear("the request", |heard| matches!(heard, Heard::Want(..)).then_some(()));
    let asked = plugin.kept.asked.lock().unwrap().pop().unwrap();
    let (_stuck, ours) = tokio::io::duplex(10);
    let (reads, writes) = tokio::io::split(ours);
    let _runs = runtime().enter();
    asked.stream(Stream::new(Box::new(reads), Some(Box::new(writes))));
    let to = stream(&plugin.reply().0);
    let tell = || {
        plugin.ask(Want::Tell { to, on: On::Nobody }, &vec![0; 8 << 20]);
        plugin.fault("give-up", &[]);
        std::thread::sleep(Duration::from_millis(20));
    };
    (0..9).for_each(|_| tell());
    assert_eq!(plugin.down().why, Some(Wrong::Flood));
}

#[test]
fn a_file_that_takes_the_place_of_one_begins_at_its_start() {
    let plugin = Plugin::start("replaced", limits());
    let path = plugin.theirs("log");
    std::fs::write(&path, "12345678").unwrap();
    let follow = Want::Follow { path: path.clone(), from: 8, every: 20, cut: None };
    let of = stream(&plugin.get(follow, &[]).0);
    let look = || match plugin.get(Want::Next { of, most: 100, lines: false, now: true }, &[]) {
        (Reply::Piece(piece), bytes) => (piece.again, bytes),
        (other, _) => panic!("{other:?}"),
    };
    assert_eq!(look(), (false, Vec::new()));
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(plugin.theirs("new"), "abcdefghijkl").unwrap();
    std::fs::rename(plugin.theirs("new"), &path).unwrap();
    assert_eq!(look(), (true, b"abcdefghijkl".to_vec()));
}

#[test]
fn a_write_that_fails_leaves_nothing_behind() {
    let plugin = Plugin::start("no-write", limits());
    std::fs::create_dir_all(plugin.folder.join("own/taken/by")).unwrap();
    let want = Want::Write { name: "taken".into() };
    failed(&plugin.get(want, b"x").0);
    assert_eq!(std::fs::read_dir(plugin.folder.join("own")).unwrap().count(), 1);
}

#[test]
fn closed_streams_and_given_up_requests_are_told_apart() {
    let plugin = Plugin::start("closes", limits());
    let path = plugin.theirs("never");
    let of = stream(&plugin.get(Want::Follow { path, from: 0, every: 20, cut: None }, &[]).0);
    plugin.ask(Want::Next { of, most: 10, lines: false, now: false }, &[]);
    // Another one at the same time gets nothing.
    let more = Want::Next { of, most: 10, lines: false, now: true };
    assert_eq!(failed(&plugin.get(more, &[]).0), Error::NotAllowed);
    let nothing = Want::Next { of, most: 0, lines: false, now: true };
    assert_eq!(failed(&plugin.get(nothing, &[]).0), Error::NotAllowed);
    plugin.ask(Want::Close { of }, &[]);
    let answer = || {
        plugin.hear("an answer", |heard| match heard {
            Heard::Reply(id, reply, _) => Some((*id, reply.clone())),
            _ => None,
        })
    };
    let mut answers = [answer(), answer()];
    // It asked for the first of them earlier.
    answers.sort_by_key(|(id, _)| *id);
    assert_eq!(failed(&answers[0].1), Error::Gone);
    assert!(matches!(answers[1].1, Reply::Done), "{answers:?}");
    assert_eq!(
        failed(&plugin.get(Want::Next { of, most: 1, lines: false, now: false }, &[]).0),
        Error::Gone
    );
    assert_eq!(failed(&plugin.get(Want::Tell { to: of, on: On::Nobody }, b"x").0), Error::Gone);
    // The host hears that nobody waits for its answer any more.
    plugin.ask(forget("a"), &[]);
    let id = plugin.hear("the request", |heard| match heard {
        Heard::Want(id, ..) => Some(*id),
        _ => None,
    });
    plugin.ask(Want::Cancel { id }, &[]);
    plugin.hear("that", |heard| matches!(heard, Heard::Cancelled(one) if *one == id).then_some(()));
}

#[test]
fn what_it_asks_for_at_its_end_is_still_done() {
    let mut plugin = Plugin::start("end", limits());
    let since = Instant::now();
    plugin.instance.take().unwrap().end();
    plugin.told("ended");
    assert_eq!(std::fs::read(plugin.folder.join("own/last")).unwrap(), b"the last words");
    // The answers still come, and then it is over.
    assert!(matches!([plugin.reply().0, plugin.reply().0], [Reply::Done, Reply::Done]));
    let down = plugin.down();
    assert!(down.why.is_none() && !down.again, "{down:?}");
    assert!(since.elapsed() < Duration::from_secs(4));

    // One that still waits for something gets five seconds.
    let mut plugin = Plugin::start("end-late", limits());
    let path = plugin.theirs("log");
    let want = Want::Follow { path: path.clone(), from: 0, every: 20, cut: None };
    let of = stream(&plugin.get(want, &[]).0);
    plugin.ask(Want::Next { of, most: 1000, lines: true, now: false }, &[]);
    plugin.instance.take().unwrap().end();
    std::thread::sleep(Duration::from_secs(1));
    std::fs::write(&path, "the last line\n").unwrap();
    plugin.hear("the last line", |heard| match heard {
        Heard::Reply(_, Reply::Piece(_), bytes) => (bytes == b"the last line\n").then_some(()),
        _ => None,
    });
    assert!(!plugin.down().again);
}

/// A request that anything can stand for.
fn forget(item: &str) -> Want {
    Want::Forget { item: item.to_owned(), text: String::new(), bad: false }
}
