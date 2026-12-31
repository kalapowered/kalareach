// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! How the main process talks to a holder. Windows have a smaller client of their own in `kr-hold`,
//! over the same messages.

use super::transport::{self, Stream};
use kr_hold::proto::{self, Hello, Msg, Reply, Request};
pub use kr_hold::{Desk, From, If, Info};
use kr_wire::TermSize;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout};

/// A holder answers at once. One that doesn't is stuck, and nothing may wait for it.
const ANSWER: Duration = Duration::from_secs(10);

/// Who attaches to a session.
#[derive(Clone, Debug)]
pub struct Screen {
    /// The same after a reconnect, so that input which was sent twice is typed once.
    pub id: String,
    /// The size that fits this screen. The terminal takes it with the first input from here.
    /// Nothing for somebody who only reads, or who types without a screen (the Conversation).
    pub size: Option<TermSize>,
}

/// What a holder tells everybody who is attached.
#[derive(Clone, Debug)]
pub enum News {
    Output {
        /// Of the first byte. A jump forward means that the holder no longer had what came between.
        offset: u64,
        bytes: Vec<u8>,
    },
    /// The terminal has this size from here on.
    Size(TermSize),
    /// All input from this screen up to this number has been typed.
    Typed(u64),
    /// A window at the desk came or went, or somebody typed there.
    Desk(Desk),
    /// The shell ended. Nothing follows. A holder that was killed only closes the channel.
    /// `meant`: it finished, or somebody closed the session. Any other end may be the first sign that
    /// the computer goes down.
    Ended { meant: bool },
}

/// The holder isn't there any more.
#[derive(Debug)]
pub struct Closed;

impl std::fmt::Display for Closed {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("this session has ended")
    }
}

impl std::error::Error for Closed {}

/// What became of typing for one program.
#[derive(Debug, PartialEq, Eq)]
pub enum Typed {
    /// It has read all of it.
    Read,
    /// It isn't the one that reads any more, and what it hadn't read is thrown away.
    Gone,
    /// The same, and nothing had gone in.
    Untouched,
    /// The same, and it had read some of it.
    Part,
    /// The holder is from before it could tell: nothing is typed.
    Unsupported,
}

/// What became of typing that asks for something. With each `failed`: what didn't hold, as the
/// holder names it in `failed` of its reply.
#[derive(Debug, PartialEq, Eq)]
pub enum TypedIf {
    /// The program has read all of it. Without a program: all of it is in the terminal.
    Done,
    /// Nothing went in.
    Refused { failed: String },
    /// It had read this many bytes, or none, and the rest is taken back or wasn't typed. On Windows
    /// nobody can say how many, only that it was none.
    Part { failed: String, read: Option<u64> },
    /// The holder is from before it could ask for that: nothing is typed.
    Unsupported,
}

/// A connection to one holder. Clones share it.
///
/// Input and news go over one connection. Questions go over a second one, so that they are answered
/// while the news wait to be read, and while a program doesn't read its input. Typing for one
/// program, which is answered once it has read, goes over a third, so that no question waits for it.
#[derive(Clone)]
pub struct Client {
    typing: mpsc::Sender<Vec<u8>>,
    calls: mpsc::Sender<Call>,
    reads: mpsc::Sender<Call>,
    /// How often what waits for `reads` was dropped.
    drops: Arc<AtomicU64>,
    instance: u64,
}

struct Call {
    /// Of a call that is not made any more once `drops` has another value.
    drops: Option<u64>,
    /// Nothing of it happens after that. The holder hears how long that is when its turn comes.
    until: Option<Instant>,
    request: Request,
    blob: Vec<u8>,
    answer: oneshot::Sender<(Box<Reply>, Vec<u8>)>,
}

impl Client {
    /// For a test without a holder: nothing that it is asked is done.
    #[cfg(all(test, unix))]
    pub fn without_holder() -> Client {
        let nobody = || mpsc::channel(1).0;
        let (typing, drops) = (mpsc::channel(1).0, Arc::default());
        Client { typing, calls: nobody(), reads: nobody(), drops, instance: 0 }
    }

    /// Attaches to a session. News starts with the output from `from`.
    pub async fn attach(
        session: &str,
        screen: Screen,
        from: From,
    ) -> anyhow::Result<(Client, mpsc::Receiver<News>)> {
        let (mut stream, welcome) = connect(session, &screen.id).await?;
        if let Some(size) = screen.size {
            stream.write_all(&proto::fits(size, (0, 0))).await?;
        }
        let attach = Request::attach(1, from);
        stream.write_all(&proto::with_blob(proto::REQUEST, &attach, &[])).await?;
        let (read, write) = tokio::io::split(stream);
        let (news, hear) = mpsc::channel(64);
        let (typing, typed) = mpsc::channel(64);
        let (calls, called) = mpsc::channel(16);
        let (reads, read_calls) = mpsc::channel(16);
        let (listening, listened) = oneshot::channel();
        tokio::spawn(async move {
            listen(read, news).await;
            drop(listening);
        });
        tokio::spawn(write_all(write, typed, listened));
        let drops = Arc::new(AtomicU64::new(0));
        tokio::spawn(answer(session.to_owned(), screen.id.clone(), drops.clone(), called));
        tokio::spawn(answer(session.to_owned(), screen.id, drops.clone(), read_calls));
        Ok((Client { typing, calls, reads, drops, instance: welcome.instance }, hear))
    }

    pub async fn info(&self) -> Result<Info, Closed> {
        let (reply, _) = self.call(Request::op(0, "info"), Vec::new()).await?;
        reply.info.ok_or(Closed)
    }

    /// Types these bytes once. `number` goes up by one with every input from this screen.
    pub async fn input(&self, number: u64, bytes: &[u8]) -> Result<(), Closed> {
        self.send(proto::input(self.instance, number, bytes)).await
    }

    /// Like `input`, for somebody who doesn't count.
    pub async fn type_in(&self, bytes: &[u8]) -> Result<(), Closed> {
        self.send(proto::input(self.instance, 0, bytes)).await
    }

    /// Types these bytes for one program, and waits until it has read them. `stops`: only while
    /// [`Desk::stops`] is still this.
    pub async fn type_to(&self, program: u32, stops: u64, bytes: &[u8]) -> Result<Typed, Closed> {
        self.typed_for(Request::op(0, "type"), program, stops, bytes).await
    }

    /// The same for a program that reads now: what it leaves alone for this long is taken back.
    /// `lines`: only while the terminal keeps typing until a line ends.
    pub async fn type_within(
        &self,
        program: u32,
        stops: u64,
        bytes: &[u8],
        within: Duration,
        lines: bool,
    ) -> Result<Typed, Closed> {
        let within = Some(within.as_millis() as u64);
        let request = Request { within, lines, ..Request::op(0, "type") };
        self.typed_for(request, program, stops, bytes).await
    }

    /// The same, and only while the terminal doesn't show what is typed.
    pub async fn type_unshown(
        &self,
        program: u32,
        stops: u64,
        bytes: &[u8],
    ) -> Result<Typed, Closed> {
        self.typed_for(Request::op(0, "type_unshown"), program, stops, bytes).await
    }

    /// Types these bytes if what `only_if` asks for holds in the moment that they go in, and not
    /// after `until`, which is 30 seconds from now at most.
    pub async fn type_if(
        &self,
        only_if: &If,
        bytes: &[u8],
        until: Instant,
    ) -> Result<TypedIf, Closed> {
        let (answer, reply) = oneshot::channel();
        let drops = Some(self.drops.load(Ordering::Relaxed));
        let (request, blob, until) = (Request::type_if(only_if), bytes.to_vec(), Some(until));
        let call = Call { drops, until, request, blob, answer };
        self.reads.send(call).await.map_err(|_| Closed)?;
        let (reply, _) = reply.await.map_err(|_| Closed)?;
        let failed = reply.failed.unwrap_or_default();
        Ok(match reply.error.as_deref() {
            None => TypedIf::Done,
            Some("unsupported") => TypedIf::Unsupported,
            Some("part") => TypedIf::Part { failed, read: reply.read },
            Some(_) => TypedIf::Refused { failed },
        })
    }

    async fn typed_for(
        &self,
        request: Request,
        program: u32,
        stops: u64,
        bytes: &[u8],
    ) -> Result<Typed, Closed> {
        let request = Request { program: Some(program), stops: Some(stops), ..request };
        let drops = Some(self.drops.load(Ordering::Relaxed));
        let (reply, _) = Self::over(&self.reads, request, bytes.to_vec(), drops).await?;
        Ok(match reply.error.as_deref() {
            None => Typed::Read,
            Some("unsupported") => Typed::Unsupported,
            Some("part") => Typed::Part,
            Some(_) if reply.read == Some(0) => Typed::Untouched,
            Some(_) => Typed::Gone,
        })
    }

    /// What waits here behind other typing for a program isn't typed any more. The holder drops
    /// what it has got already by itself, for Ctrl-C.
    pub fn drop_waiting(&self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }

    /// The same for a Stop that isn't Ctrl-C, at the holder too, and what a program hasn't read of
    /// what is being typed for it is taken back. A holder from before this still types what it has
    /// got. What is on its way there at this moment may come behind this: `If::stops` says so.
    pub async fn stop(&self) -> Result<(), Closed> {
        self.drop_waiting();
        self.call(Request::op(0, "stop"), Vec::new()).await.map(drop)
    }

    /// Like `type_in`, for the answer to what a program asked. It is dropped, not waited for, while
    /// the holder doesn't take input, because what reads the answer may wait for us.
    pub fn answer(&self, bytes: &[u8]) {
        let _ = self.typing.try_send(proto::input(self.instance, 0, bytes));
    }

    /// The size that fits this screen now.
    pub async fn fits(&self, size: TermSize) -> Result<(), Closed> {
        self.send(proto::fits(size, (0, 0))).await
    }

    /// Keeps a blob with the session, for the next main process. False if it has no room for that.
    pub async fn stash(&self, name: &str, blob: Vec<u8>) -> Result<bool, Closed> {
        let (reply, _) = self.call(Request::named(0, "stash", name), blob).await?;
        Ok(reply.error.is_none())
    }

    pub async fn stashed(&self, name: &str) -> Result<Option<Vec<u8>>, Closed> {
        let (reply, blob) = self.call(Request::named(0, "stashed", name), Vec::new()).await?;
        Ok(reply.found.then_some(blob))
    }

    /// Ends the programs in the session the way a closed terminal does, and makes sure of it.
    pub async fn close(&self) -> Result<(), Closed> {
        self.call(Request::op(0, "close"), Vec::new()).await.map(drop)
    }

    async fn send(&self, frame: Vec<u8>) -> Result<(), Closed> {
        self.typing.send(frame).await.map_err(|_| Closed)
    }

    async fn call(&self, request: Request, blob: Vec<u8>) -> Result<(Box<Reply>, Vec<u8>), Closed> {
        Self::over(&self.calls, request, blob, None).await
    }

    async fn over(
        connection: &mpsc::Sender<Call>,
        request: Request,
        blob: Vec<u8>,
        drops: Option<u64>,
    ) -> Result<(Box<Reply>, Vec<u8>), Closed> {
        let (answer, reply) = oneshot::channel();
        let call = Call { drops, until: None, request, blob, answer };
        connection.send(call).await.map_err(|_| Closed)?;
        reply.await.map_err(|_| Closed)
    }
}

/// Has a session's holder drop what a removed phone typed there and no program has taken yet.
pub async fn forget(session: &str, phone: &str) -> io::Result<()> {
    // Under a name of its own: a holder that drops by the name of who asks must hit nobody else.
    let (mut stream, _) = connect(session, "forget").await?;
    let request = Request::named(1, "forget", phone);
    stream.write_all(&proto::with_blob(proto::REQUEST, &request, &[])).await?;
    let replied = async {
        while !matches!(next(&mut stream).await?, Msg::Reply(..)) {}
        Ok(())
    };
    timeout(ANSWER, replied).await.map_err(|_| io::ErrorKind::TimedOut)?
}

/// Returns once the holder greets, or can't. One that hangs is waited for with one connection for as
/// long as it takes: it finds each of them when it goes on, and there is no room for many.
pub async fn greets(session: &str) {
    let _ = greet(session, "greets").await;
}

async fn connect(session: &str, screen: &str) -> io::Result<(Stream, proto::Welcome)> {
    timeout(ANSWER, greet(session, screen)).await.map_err(|_| io::ErrorKind::TimedOut)?
}

async fn greet(session: &str, screen: &str) -> io::Result<(Stream, proto::Welcome)> {
    let mut stream = transport::connect(session).await?;
    let version = kr_hold::VERSION.into();
    let hello = Hello { client: screen.into(), window: false, version };
    stream.write_all(&proto::json(proto::HELLO, &hello)).await?;
    loop {
        if let Msg::Welcome(welcome) = next(&mut stream).await? {
            return Ok((stream, welcome));
        }
    }
}

async fn next(from: &mut (impl AsyncRead + Unpin)) -> io::Result<Msg> {
    let mut head = [0; 5];
    from.read_exact(&mut head).await?;
    let mut body = vec![0; proto::length(&head)?];
    from.read_exact(&mut body).await?;
    Ok(Msg::decode(head[0], body))
}

/// Passes on what the holder says, until it has no more to say or nobody listens.
async fn listen(mut from: ReadHalf<Stream>, news: mpsc::Sender<News>) {
    let gone = news.clone();
    let read = async move {
        while let Ok(msg) = next(&mut from).await {
            let item = match msg {
                Msg::Output { offset, bytes } => News::Output { offset, bytes },
                Msg::Size(size) => News::Size(size),
                Msg::Typed(number) => News::Typed(number),
                Msg::Desk(desk) => News::Desk(desk),
                Msg::Ended(how) => News::Ended { meant: how.closed || how.exit == Some(0) },
                _ => continue,
            };
            if news.send(item).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        () = read => {}
        () = gone.closed() => {}
    }
}

async fn write_all(
    mut to: WriteHalf<Stream>,
    mut frames: mpsc::Receiver<Vec<u8>>,
    mut listened: oneshot::Receiver<()>,
) {
    let writing = async move {
        while let Some(frame) = frames.recv().await {
            if to.write_all(&frame).await.is_err() {
                return None;
            }
        }
        Some(to)
    };
    // The holder is gone, or nobody listens: the client is of no use to anybody then, also in the
    // middle of a write that a stuck holder doesn't take.
    let done = tokio::select! {
        done = writing => done,
        _ = &mut listened => return,
    };
    // Keep the connection open for whoever still listens: half a close would end the news.
    if done.is_some() {
        let _ = listened.await;
    }
}

/// Asks the holder one thing at a time.
async fn answer(
    session: String,
    screen: String,
    drops: Arc<AtomicU64>,
    mut calls: mpsc::Receiver<Call>,
) {
    let mut stream = None;
    let mut last = 0;
    while let Some(mut call) = calls.recv().await {
        if stream.is_none() {
            stream = connect(&session, &screen).await.ok().map(|(stream, _)| stream);
        }
        // Behind the connection, which can take a moment.
        if call.drops.is_some_and(|then| then != drops.load(Ordering::Relaxed)) {
            let (error, failed) = (Some("dropped".to_owned()), Some("stops".to_owned()));
            let dropped = Reply { error, failed, ..Reply::default() };
            let _ = call.answer.send((Box::new(dropped), Vec::new()));
            continue;
        }
        let Some(open) = stream.as_mut() else { continue };
        last += 1;
        call.request.id = last;
        let left = |until: Instant| until.saturating_duration_since(Instant::now());
        call.request.limit = call.until.map(|until| left(until).as_millis() as u64);
        let frame = proto::with_blob(proto::REQUEST, &call.request, &call.blob);
        // The holder itself ends what takes longer than it may.
        let limit = ANSWER + Duration::from_millis(call.request.limit.unwrap_or_default());
        match timeout(limit, ask(open, &frame, last)).await {
            Ok(Ok(reply)) => {
                let _ = call.answer.send(reply);
            }
            // Whoever asked hears that there is no answer. The next question tries anew.
            _ => stream = None,
        }
    }
}

async fn ask(to: &mut Stream, frame: &[u8], id: u64) -> io::Result<(Box<Reply>, Vec<u8>)> {
    to.write_all(frame).await?;
    loop {
        if let Msg::Reply(reply, blob) = next(to).await?
            && reply.id == id
        {
            return Ok((reply, blob));
        }
    }
}
