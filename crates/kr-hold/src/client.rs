// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A small client without an async runtime, for windows and commands. The main process has its own
//! over the same messages.

use crate::proto::{self, From, Hello, If, Info, Msg, Reply, Request, Welcome};
#[cfg(windows)]
use crate::windows::pipe::Stream;
use kr_wire::TermSize;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::net::UnixStream as Stream;
use std::path::Path;
use std::time::Duration;

/// A holder answers at once. One that doesn't is stuck.
const ANSWER: Duration = Duration::from_secs(5);

pub struct Conn {
    stream: Stream,
    pub welcome: Welcome,
    last: u64,
    /// Read and not yet taken apart.
    read: Vec<u8>,
}

impl Conn {
    pub fn connect(socket: &Path, client: &str, window: bool) -> io::Result<Conn> {
        Conn::connect_within(socket, client, window, ANSWER)
    }

    /// Like `connect`, with another limit for each answer.
    pub fn connect_within(
        socket: &Path,
        client: &str,
        window: bool,
        within: Duration,
    ) -> io::Result<Conn> {
        let mut stream = Stream::connect(socket)?;
        stream.set_read_timeout(Some(within))?;
        let version = crate::VERSION.into();
        let hello = Hello { client: client.into(), window, version };
        stream.write_all(&proto::json(proto::HELLO, &hello))?;
        let mut conn = Conn { stream, welcome: Welcome::default(), last: 0, read: Vec::new() };
        conn.welcome = loop {
            match conn.receive()?.ok_or(io::ErrorKind::UnexpectedEof)? {
                Msg::Welcome(welcome) => break welcome,
                _ => continue,
            }
        };
        Ok(conn)
    }

    /// The next message, or nothing when the holder closed the connection. Call it only when the
    /// socket has something to read if it mustn't block.
    pub fn receive(&mut self) -> io::Result<Option<Msg>> {
        loop {
            if let Some(msg) = self.buffered()? {
                return Ok(Some(msg));
            }
            if !self.fill()? {
                return Ok(None);
            }
        }
    }

    /// A message that has been read already.
    pub fn buffered(&mut self) -> io::Result<Option<Msg>> {
        let Some(head) = self.read.first_chunk::<5>() else { return Ok(None) };
        let (kind, end) = (head[0], 5 + proto::length(head)?);
        if self.read.len() < end {
            return Ok(None);
        }
        let body = self.read[5..end].to_vec();
        self.read.drain(..end);
        Ok(Some(Msg::decode(kind, body)))
    }

    /// Reads once. False when the holder closed the connection.
    pub fn fill(&mut self) -> io::Result<bool> {
        let had = self.read.len();
        self.read.resize(had + 64 * 1024, 0);
        let got = loop {
            match self.stream.read(&mut self.read[had..]) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                got => break got,
            }
        };
        self.read.truncate(had + *got.as_ref().unwrap_or(&0));
        Ok(got? > 0)
    }

    #[cfg(unix)]
    pub fn fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }

    /// The writing side, for another thread.
    pub fn sender(&self) -> io::Result<Sender> {
        Ok(Sender { stream: self.stream.try_clone()?, instance: self.welcome.instance })
    }

    fn request(&mut self, request: Request, blob: &[u8]) -> io::Result<(Box<Reply>, Vec<u8>)> {
        let (reply, blob) = self.ask(request, blob)?;
        match &reply.error {
            Some(why) => Err(io::Error::other(why.clone())),
            None => Ok((reply, blob)),
        }
    }

    /// Asks, and gives the answer also if that is a no.
    pub fn ask(&mut self, mut request: Request, blob: &[u8]) -> io::Result<(Box<Reply>, Vec<u8>)> {
        self.last += 1;
        request.id = self.last;
        self.stream.write_all(&proto::with_blob(proto::REQUEST, &request, blob))?;
        loop {
            match self.receive()?.ok_or(io::ErrorKind::UnexpectedEof)? {
                Msg::Reply(reply, blob) if reply.id == request.id => return Ok((reply, blob)),
                _ => continue,
            }
        }
    }

    pub fn info(&mut self) -> io::Result<Info> {
        let reply = self.request(Request::op(0, "info"), &[])?.0;
        reply.info.ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    /// Types these bytes for one program. Fails with "gone" once it isn't the one that reads, and
    /// then nothing of them is left for what comes after it.
    pub fn type_to(&mut self, program: u32, bytes: &[u8]) -> io::Result<()> {
        let request = Request { program: Some(program), ..Request::op(0, "type") };
        self.request(request, bytes).map(drop)
    }

    /// The same, only while the terminal doesn't show what is typed.
    pub fn type_unshown(&mut self, program: u32, bytes: &[u8]) -> io::Result<()> {
        let request = Request { program: Some(program), ..Request::op(0, "type_unshown") };
        self.request(request, bytes).map(drop)
    }

    /// The same for a program that reads now: what it leaves alone for this long is taken back.
    /// `lines`: only while the terminal keeps typing until a line ends.
    pub fn type_within(
        &mut self,
        program: u32,
        bytes: &[u8],
        within: Duration,
        lines: bool,
    ) -> io::Result<()> {
        let within = Some(within.as_millis() as u64);
        let request = Request { program: Some(program), within, lines, ..Request::op(0, "type") };
        self.request(request, bytes).map(drop)
    }

    /// Types these bytes if what `only_if` asks for holds in the moment that they go in. The reply
    /// says what didn't.
    pub fn type_if(&mut self, only_if: &If, bytes: &[u8]) -> io::Result<Box<Reply>> {
        self.ask(Request::type_if(only_if), bytes).map(|(reply, _)| reply)
    }

    /// What waits to be typed for a program isn't any more, and what it hasn't read is taken back.
    pub fn stop(&mut self) -> io::Result<()> {
        self.request(Request::op(0, "stop"), &[]).map(drop)
    }

    /// Drops what this phone typed and no program has taken yet.
    pub fn forget(&mut self, phone: &str) -> io::Result<()> {
        self.request(Request::named(0, "forget", phone), &[]).map(drop)
    }

    /// Ends the programs in the session.
    pub fn close(&mut self) -> io::Result<()> {
        self.request(Request::op(0, "close"), &[]).map(drop)
    }

    /// Output follows from here on. Nothing times out any more.
    pub fn attach(&mut self, from: From) -> io::Result<Box<Reply>> {
        let reply = self.request(Request::attach(0, from), &[])?.0;
        self.stream.set_read_timeout(None)?;
        Ok(reply)
    }
}

pub struct Sender {
    stream: Stream,
    instance: u64,
}

impl Sender {
    pub fn input(&mut self, number: u64, bytes: &[u8]) -> io::Result<()> {
        self.stream.write_all(&proto::input(self.instance, number, bytes))
    }

    pub fn fits(&mut self, size: TermSize, pixels: (u16, u16)) -> io::Result<()> {
        self.stream.write_all(&proto::fits(size, pixels))
    }

    /// Whether the terminal of this window is dark.
    pub fn ground(&mut self, dark: bool) -> io::Result<()> {
        self.stream.write_all(&proto::ground(dark))
    }

    /// Asks for the output again from `from`. The answer comes among the messages.
    pub fn attach(&mut self, id: u64, from: From) -> io::Result<()> {
        let request = Request::attach(id, from);
        self.stream.write_all(&proto::with_blob(proto::REQUEST, &request, &[]))
    }
}
