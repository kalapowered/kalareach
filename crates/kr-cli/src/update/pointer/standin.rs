//! A server on a loopback address that stands in for the site that serves the pointer, for the
//! cases of this crate. It records the path of every request, answers a path with a body, holds a
//! body until the case lets it go, or says nothing at all, and ends with the case that started it.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a connection is held for a request that is never answered, at most.
const SILENCE: Duration = Duration::from_secs(12);

/// How the server answers a path.
#[derive(Clone)]
pub(crate) enum Reply {
    /// Answers with this body.
    Body(Vec<u8>),
    /// Reads the request and answers with this body once the flag is set; where the case ends or
    /// the silence is over first, says nothing.
    Held(Arc<AtomicBool>, Vec<u8>),
    /// Reads the request and says nothing, until the case ends or the silence is over.
    Silent,
    /// Answers with a redirect to this address.
    Redirect(String),
}

/// How long the server takes connections at most, whatever the case does.
const LIFETIME: Duration = Duration::from_secs(120);

/// How often the server looks for a connection and for its end.
const POLL: Duration = Duration::from_millis(20);

/// How long the end of the server waits for each thread of a connection, at most. A connection ends
/// when the flag is set, or at its own read or write timeout, which is shorter.
const CONNECTION_END: Duration = Duration::from_secs(10);

/// Waits for `thread` to end for `bound` at most and gives what it returned, or nothing where it
/// has not ended by then (it is left to end by itself).
pub(crate) fn join_within<T>(
    thread: std::thread::JoinHandle<T>,
    bound: Duration,
) -> Option<std::thread::Result<T>> {
    let began = Instant::now();
    while !thread.is_finished() {
        if began.elapsed() >= bound {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Some(thread.join())
}

pub(crate) struct Standin {
    port: u16,
    asked: Arc<Mutex<Vec<String>>>,
    replies: Arc<Mutex<Vec<(String, Reply)>>>,
    stop: Arc<AtomicBool>,
    serving: Option<std::thread::JoinHandle<Vec<std::thread::JoinHandle<()>>>>,
}

impl Standin {
    /// Starts the server on a loopback port of its own.
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback listener");
        listener
            .set_nonblocking(true)
            .expect("a listener that does not wait");
        let port = listener.local_addr().expect("an address").port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, known, stopped) = (Arc::clone(&asked), Arc::clone(&replies), Arc::clone(&stop));
        let serving = std::thread::spawn(move || {
            let started = Instant::now();
            let mut connections = Vec::new();
            while !stopped.load(Ordering::SeqCst) && started.elapsed() < LIFETIME {
                let Ok((connection, _)) = listener.accept() else {
                    std::thread::sleep(POLL);
                    continue;
                };
                let _ = connection.set_nonblocking(false);
                let (seen, known, stopped) =
                    (Arc::clone(&seen), Arc::clone(&known), Arc::clone(&stopped));
                connections.push(std::thread::spawn(move || {
                    answer(connection, &seen, &known, &stopped);
                }));
            }
            connections
        });
        Self {
            port,
            asked,
            replies,
            stop,
            serving: Some(serving),
        }
    }

    /// The address of `path` on this server.
    pub(crate) fn address(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// Answers `path` with `reply`.
    pub(crate) fn reply(&self, path: &str, reply: Reply) {
        let mut replies = self.replies.lock().expect("a lock");
        replies.retain(|(named, _)| named != path);
        replies.push((path.to_owned(), reply));
    }

    /// Holds the answer of `path`, which must be a body, until the returned flag is set.
    pub(crate) fn hold(&self, path: &str) -> Arc<AtomicBool> {
        let gate = Arc::new(AtomicBool::new(false));
        let mut held = false;
        let mut replies = self.replies.lock().expect("a lock");
        for (named, reply) in replies.iter_mut() {
            if named == path
                && let Reply::Body(body) = reply
            {
                *reply = Reply::Held(Arc::clone(&gate), std::mem::take(body));
                held = true;
            }
        }
        assert!(held, "{path} has no body to hold");
        gate
    }

    /// Every path the server was asked for.
    pub(crate) fn requests(&self) -> Vec<String> {
        self.asked.lock().expect("a lock").clone()
    }
}

impl Drop for Standin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // The accepting thread looks at the flag every few milliseconds, ends and closes the port;
        // it gives the threads of the connections, which end with the flag or at their timeouts.
        if let Some(serving) = self.serving.take()
            && let Ok(connections) = serving.join()
        {
            for connection in connections {
                let _ = join_within(connection, CONNECTION_END);
            }
        }
    }
}

/// Answers a request with `body`.
fn send(connection: &mut TcpStream, body: &[u8]) {
    let _ = write!(
        connection,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = connection.write_all(body);
}

/// Reads one request's first line and answers it.
fn answer(
    mut connection: TcpStream,
    asked: &Mutex<Vec<String>>,
    replies: &Mutex<Vec<(String, Reply)>>,
    stop: &AtomicBool,
) {
    let _ = connection.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = connection.set_write_timeout(Some(Duration::from_secs(5)));
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && head.len() < 8192 {
        match connection.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let line = String::from_utf8_lossy(&head);
    let path = line
        .lines()
        .next()
        .and_then(|first| first.split_whitespace().nth(1))
        .unwrap_or("")
        .to_owned();
    asked.lock().expect("a lock").push(path.clone());
    let reply = replies
        .lock()
        .expect("a lock")
        .iter()
        .find(|(named, _)| *named == path)
        .map(|(_, reply)| reply.clone());
    match reply {
        Some(Reply::Body(body)) => send(&mut connection, &body),
        Some(Reply::Held(gate, body)) => {
            let started = Instant::now();
            while !gate.load(Ordering::SeqCst)
                && !stop.load(Ordering::SeqCst)
                && started.elapsed() < SILENCE
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            if gate.load(Ordering::SeqCst) {
                send(&mut connection, &body);
            }
        }
        Some(Reply::Redirect(to)) => {
            let _ = write!(
                connection,
                "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
        Some(Reply::Silent) => {
            let started = Instant::now();
            while !stop.load(Ordering::SeqCst) && started.elapsed() < SILENCE {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        None => {
            let _ = connection.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    }
}
