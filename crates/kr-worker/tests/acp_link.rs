//! The ACP link is cancel safe: a caller that drops the wait for an event, to serve a timer or a
//! person's action, loses no byte of the agent's output and writes no frame twice or cut short.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use kr_plugin_sdk::acp::{AcpDialect, AcpMember, AcpToolKind};
use kr_transport::clock::{ContinuousClock, ManualClock};
use kr_worker::acp::core::{Config, Core, Event, HANDSHAKE_DEADLINE};
use kr_worker::acp::frame::{Line, LineReader, MAX_LINE_BYTES};
use kr_worker::acp::link::Link;
use serde_json::Value;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader, DuplexStream};

fn member(dialect: AcpDialect) -> AcpMember {
    AcpMember {
        protocol_version: 1,
        dialect,
        allowed_kinds: vec![AcpToolKind::Read, AcpToolKind::Edit, AcpToolKind::Execute],
        text_prefixes: vec!["/".to_owned(), "$".to_owned()],
    }
}

#[derive(Default)]
struct GateState {
    written: Vec<u8>,
    allowance: usize,
    waker: Option<Waker>,
}

/// A writer that takes at most five bytes at a time, and only as many bytes as the test lets by.
#[derive(Clone, Default)]
struct Gate(Arc<Mutex<GateState>>);

impl Gate {
    fn allow(&self, bytes: usize) {
        let mut state = self.0.lock().expect("the gate");
        state.allowance = state.allowance.saturating_add(bytes);
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }

    fn written(&self) -> Vec<u8> {
        self.0.lock().expect("the gate").written.clone()
    }
}

impl AsyncWrite for Gate {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let mut state = self.0.lock().expect("the gate");
        if state.allowance == 0 {
            state.waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let taken = buf.len().min(state.allowance).min(5);
        state.written.extend_from_slice(&buf[..taken]);
        state.allowance -= taken;
        Poll::Ready(Ok(taken))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

struct Pipes {
    link: Link<BufReader<DuplexStream>, Gate>,
    /// The agent's output: what the test writes for the link to read.
    agent: DuplexStream,
    gate: Gate,
    clock: ManualClock,
}

const INITIALIZED: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"agent","version":"1.1.63"}}}"#;
const SESSION_OPENED: &str = r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"session-1"}}"#;
const UPDATE: &str = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session-1","update":{"sessionUpdate":"agent_message_chunk"}}}"#;

fn pipes(allow: usize) -> Pipes {
    let (agent, output) = tokio::io::duplex(4 * MAX_LINE_BYTES);
    let gate = Gate::default();
    gate.allow(allow);
    let clock = ManualClock::new();
    let core = Core::new(
        Config {
            cwd: "/work".to_owned(),
            member: member(AcpDialect::Qoder),
            expected_version: "1.1.63".to_owned(),
        },
        clock.now(),
    );
    let link = Link::new(
        BufReader::new(output),
        gate.clone(),
        core,
        Arc::new(clock.clone()),
    );
    Pipes {
        link,
        agent,
        gate,
        clock,
    }
}

/// What `future` gives within a second of the runtime's paused clock, or none when it was still
/// waiting: the future is dropped then, as a caller's timer drops it.
async fn waits<F: Future>(future: F) -> Option<F::Output> {
    tokio::time::timeout(Duration::from_secs(1), future)
        .await
        .ok()
}

async fn open_pipes() -> Pipes {
    let mut pipes = pipes(usize::MAX / 2);
    pipes
        .agent
        .write_all(format!("{INITIALIZED}\n").as_bytes())
        .await
        .expect("the agent writes");
    assert!(
        waits(pipes.link.next_event()).await.is_none(),
        "the session is not open yet"
    );
    pipes
        .agent
        .write_all(format!("{SESSION_OPENED}\n").as_bytes())
        .await
        .expect("the agent writes");
    let event = pipes.link.next_event().await.expect("the pipes work");
    assert!(matches!(event, Some(Event::Ready { .. })), "{event:?}");
    pipes
}

#[tokio::test(start_paused = true)]
async fn a_write_that_is_dropped_part_way_is_finished_by_the_next_call() {
    let mut pipes = pipes(10);
    assert!(
        waits(pipes.link.next_event()).await.is_none(),
        "the write is stuck after ten bytes"
    );
    assert_eq!(pipes.gate.written().len(), 10);
    pipes.gate.allow(usize::MAX / 2);
    pipes
        .agent
        .write_all(format!("{INITIALIZED}\n").as_bytes())
        .await
        .expect("the agent writes");
    assert!(waits(pipes.link.next_event()).await.is_none());
    pipes
        .agent
        .write_all(format!("{SESSION_OPENED}\n").as_bytes())
        .await
        .expect("the agent writes");
    let event = pipes.link.next_event().await.expect("the pipes work");
    assert!(matches!(event, Some(Event::Ready { .. })), "{event:?}");
    let written = pipes.gate.written();
    let methods: Vec<Option<String>> = written
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            serde_json::from_slice::<Value>(line)
                .ok()
                .and_then(|frame| frame["method"].as_str().map(str::to_owned))
        })
        .collect();
    assert_eq!(
        methods,
        [
            Some("initialize".to_owned()),
            Some("session/new".to_owned())
        ],
        "each frame is written once and whole"
    );
}

#[tokio::test(start_paused = true)]
async fn a_read_that_is_dropped_in_a_line_goes_on_with_the_rest_of_the_line() {
    let mut pipes = open_pipes().await;
    let (first, rest) = UPDATE.split_at(UPDATE.len() / 2);
    pipes
        .agent
        .write_all(first.as_bytes())
        .await
        .expect("the agent writes");
    assert!(waits(pipes.link.next_event()).await.is_none());
    pipes
        .agent
        .write_all(format!("{rest}\n").as_bytes())
        .await
        .expect("the agent writes");
    let event = pipes.link.next_event().await.expect("the pipes work");
    assert!(
        matches!(event, Some(Event::Update(_))),
        "the line is read whole: {event:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_read_that_is_dropped_in_an_oversized_line_still_ends_in_one_oversized_line() {
    let (mut agent, output) = tokio::io::duplex(4 * MAX_LINE_BYTES);
    let mut reader = LineReader::new(BufReader::new(output));
    agent
        .write_all(&vec![b'a'; MAX_LINE_BYTES + 50])
        .await
        .expect("the agent writes");
    assert!(waits(reader.next()).await.is_none());
    agent
        .write_all(b"aaaa\n{\"next\":1}\n")
        .await
        .expect("the agent writes");
    assert_eq!(
        reader.next().await.expect("a read"),
        Line::Oversized(vec![b'a'; 256])
    );
    assert_eq!(
        reader.next().await.expect("a read"),
        Line::Frame(b"{\"next\":1}".to_vec())
    );
}

#[tokio::test(start_paused = true)]
async fn the_handshake_deadline_runs_through_the_link_while_the_agent_is_silent() {
    let mut pipes = pipes(usize::MAX / 2);
    tokio::select! {
        event = pipes.link.next_event() => panic!("a silent agent gives no event: {event:?}"),
        () = tokio::time::sleep(HANDSHAKE_DEADLINE) => {}
    }
    pipes.clock.advance(HANDSHAKE_DEADLINE);
    pipes.link.expire();
    let event = waits(pipes.link.next_event()).await;
    assert!(
        matches!(&event, Some(Ok(Some(Event::Ended(why)))) if why.contains("sign-in")),
        "{event:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn the_handshake_deadline_ends_the_agent_while_the_agent_takes_no_byte_of_input() {
    let mut pipes = pipes(0);
    assert!(
        waits(pipes.link.next_event()).await.is_none(),
        "the first frame waits for the agent to read it"
    );
    assert!(pipes.gate.written().is_empty());
    pipes.clock.advance(HANDSHAKE_DEADLINE);
    pipes.link.expire();
    let event = waits(pipes.link.next_event()).await;
    assert!(
        matches!(&event, Some(Ok(Some(Event::Ended(why)))) if why.contains("sign-in")),
        "the end is given with no write: {event:?}"
    );
    let after = waits(pipes.link.next_event()).await;
    assert!(
        matches!(after, Some(Ok(None))),
        "and nothing follows it: {after:?}"
    );
}

/// A writer that takes no byte and says so.
struct Closed;

impl AsyncWrite for Closed {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Poll::Ready(Ok(0))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test(start_paused = true)]
async fn a_writer_that_takes_no_byte_and_says_so_is_an_error_not_a_wait() {
    let (_agent, output) = tokio::io::duplex(1024);
    let clock = ManualClock::new();
    let core = Core::new(
        Config {
            cwd: "/work".to_owned(),
            member: member(AcpDialect::Qoder),
            expected_version: "1.1.63".to_owned(),
        },
        clock.now(),
    );
    let mut link = Link::new(BufReader::new(output), Closed, core, Arc::new(clock));
    let error = link
        .flush()
        .await
        .expect_err("a write of no byte is an error");
    assert_eq!(error.kind(), std::io::ErrorKind::WriteZero);
}
