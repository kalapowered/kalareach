//! The client's state machine: what it writes and what it makes of each frame the agent writes.
//!
//! The core does no input or output. A caller reads the agent's lines, hands each to
//! [`Core::receive`] or [`Core::oversized`], writes the frames [`Core::take_frames`] returns, and
//! reads what happened from [`Core::next_event`]. The deadlines read the clock the caller passes
//! in, so a test moves time by moving its clock.
//!
//! The core is closed. It advertises no file access and no terminal, offers no authentication, and
//! starts the session with no MCP server. It answers a request of any method it did not offer with
//! `-32601`, and it never runs the operation a request asked for.

use std::collections::VecDeque;
use std::time::Duration;

use kr_plugin_sdk::acp::{AcpDialect, AcpMember, PROTOCOL_VERSION};
use kr_transport::clock::ContinuousInstant;
use serde_json::{Value, json};

use crate::acp::approval::{Answer, Decision, Permission, Refused};
use crate::acp::frame::{MAX_LINE_BYTES, PREFIX_BYTES};
use crate::acp::oversize::{Oversize, read_oversized_prefix};
use crate::acp::text::{TextRefusal, admit};

/// How long the agent has to answer `initialize`, and then `session/new`.
pub const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(30);

/// The largest approval request that is shown: a larger one is answered `cancelled`.
pub const MAX_APPROVAL_BYTES: usize = 512 * 1024;

/// How many lines in a row may be no JSON-RPC before the agent is ended.
pub const MAX_UNREADABLE_IN_A_ROW: u32 = 20;

/// The shortest time between two notices the person is shown.
pub const NOTICE_SPACING: Duration = Duration::from_secs(1);

/// The most notices the person is shown in one turn.
pub const MAX_NOTICES_A_TURN: u32 = 20;

/// The longest session identifier the core accepts.
const MAX_SESSION_ID_BYTES: usize = 256;

/// JSON-RPC: no such method.
const METHOD_NOT_FOUND: i64 = -32601;

/// JSON-RPC: invalid parameters.
const INVALID_PARAMS: i64 = -32602;

/// What the core tells its caller.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// The handshake is done and the session is open.
    Ready {
        /// The agent's name, as it reported it.
        agent_name: Option<String>,
        /// The agent's version, as it reported it.
        agent_version: Option<String>,
    },
    /// An update of this session: the `update` member of a `session/update`.
    Update(Value),
    /// An approval request of this session, under the agent's request id.
    Approval {
        /// The request's id.
        id: u64,
        /// What the request offers.
        request: Permission,
    },
    /// The reply to the prompt sent under this request id.
    PromptReply {
        /// The prompt's request id.
        id: u64,
        /// The stop reason, or none when the reply was an error.
        stop_reason: Option<String>,
    },
    /// Something the person is told, and no more than that.
    Notice(&'static str),
    /// How many notices were not shown, because of the bound on notices, since the last count.
    NoticesSkipped(u32),
    /// The agent is to be ended, for this reason.
    Ended(&'static str),
}

/// Why a message to the agent is not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The text is refused.
    #[error(transparent)]
    Text(#[from] TextRefusal),
    /// The session is not open.
    #[error("the agent's session is not open")]
    NotReady,
    /// A prompt is running.
    #[error("a turn is running")]
    TurnRunning,
    /// The turn the person saw is not the running one.
    #[error("that turn is over; the cancel is stale")]
    Stale,
    /// No prompt runs and the agent's dialect has nothing to cancel then.
    #[error("there is nothing to cancel")]
    NothingToCancel,
}

#[derive(Debug)]
enum Phase {
    Initializing(ContinuousInstant),
    OpeningSession(ContinuousInstant),
    Ready,
    Ended,
}

/// How many notices have been shown and how many were not, since the last count.
#[derive(Debug, Default)]
struct NoticeBudget {
    last_shown: Option<ContinuousInstant>,
    shown: u32,
    skipped: u32,
}

/// What the core is started with.
#[derive(Clone, Debug)]
pub struct Config {
    /// The working directory the session is opened in.
    pub cwd: String,
    /// What the connector's table pins about the agent.
    pub member: AcpMember,
    /// The version the agent must report, from the binding it was started under. The agent is
    /// ended when it reports another.
    pub expected_version: String,
}

/// The client's state.
#[derive(Debug)]
pub struct Core {
    config: Config,
    phase: Phase,
    next_id: u64,
    initialize_id: u64,
    session_request_id: Option<u64>,
    session_id: Option<String>,
    prompt: Option<u64>,
    largest_seen: Option<u64>,
    unreadable_in_a_row: u32,
    now: ContinuousInstant,
    notices: NoticeBudget,
    agent: Option<Event>,
    frames: Vec<Vec<u8>>,
    events: VecDeque<Event>,
}

impl Core {
    /// Starts the handshake at `now`: the `initialize` request is the first frame.
    #[must_use]
    pub fn new(config: Config, now: ContinuousInstant) -> Self {
        let mut core = Self {
            config,
            phase: Phase::Initializing(now),
            next_id: 1,
            initialize_id: 0,
            session_request_id: None,
            session_id: None,
            prompt: None,
            largest_seen: None,
            unreadable_in_a_row: 0,
            now,
            notices: NoticeBudget::default(),
            agent: None,
            frames: Vec::new(),
            events: VecDeque::new(),
        };
        // The client offers no file access, no terminal, no authentication and no elicitation.
        core.initialize_id = core.request(
            "initialize",
            &json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": { "readTextFile": false, "writeTextFile": false },
                    "terminal": false
                }
            }),
        );
        core
    }

    /// The frames to write to the agent, oldest first.
    pub fn take_frames(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.frames)
    }

    /// The next thing that happened, if anything did.
    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Whether the agent has been ended.
    #[must_use]
    pub const fn is_ended(&self) -> bool {
        matches!(self.phase, Phase::Ended)
    }

    fn write(&mut self, frame: &Value) {
        self.frames
            .push(serde_json::to_vec(frame).unwrap_or_default());
    }

    fn request(&mut self, method: &str, params: &Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    fn respond(&mut self, id: u64, result: &Value) {
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn refuse(&mut self, id: u64, code: i64, message: &str) {
        self.write(&json!({
            "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message }
        }));
    }

    /// Tells the person something, unless a notice was shown in the last second or twenty were
    /// shown in this turn: then it is counted and the count is given when the turn ends.
    fn notice(&mut self, text: &'static str) {
        let spaced = self
            .notices
            .last_shown
            .is_none_or(|last| self.now.saturating_duration_since(last) >= NOTICE_SPACING);
        if spaced && self.notices.shown < MAX_NOTICES_A_TURN {
            self.notices.last_shown = Some(self.now);
            self.notices.shown += 1;
            self.events.push_back(Event::Notice(text));
        } else {
            self.notices.skipped = self.notices.skipped.saturating_add(1);
        }
    }

    /// Gives the count of the notices that were not shown, and starts the next turn's twenty.
    fn close_notices(&mut self) {
        if self.notices.skipped > 0 {
            self.events
                .push_back(Event::NoticesSkipped(self.notices.skipped));
        }
        self.notices.shown = 0;
        self.notices.skipped = 0;
    }

    fn end(&mut self, reason: &'static str) {
        if !self.is_ended() {
            self.close_notices();
            self.phase = Phase::Ended;
            self.events.push_back(Event::Ended(reason));
        }
    }

    /// Ends the agent when a handshake step has had its deadline.
    pub fn expire(&mut self, now: ContinuousInstant) {
        match self.phase {
            Phase::Initializing(since)
                if now.saturating_duration_since(since) >= HANDSHAKE_DEADLINE =>
            {
                self.end(
                    "the agent did not answer initialize in time: is it waiting for a sign-in?",
                );
            }
            Phase::OpeningSession(since)
                if now.saturating_duration_since(since) >= HANDSHAKE_DEADLINE =>
            {
                self.end("the agent did not open a session in time");
            }
            _ => {}
        }
    }

    /// The agent's output ended.
    pub fn agent_output_ended(&mut self) {
        self.end("the agent's output ended");
    }

    /// Takes a line of the agent's that is over the frame bound, from its kept prefix. An approval
    /// request or an update that the prefix shows is a message, so it ends a run of lines that are
    /// not JSON-RPC messages.
    pub fn oversized(&mut self, prefix: &[u8], now: ContinuousInstant) {
        if self.is_ended() {
            return;
        }
        self.now = now;
        match read_oversized_prefix(prefix, self.largest_seen) {
            Oversize::Approval(id) => {
                self.unreadable_in_a_row = 0;
                self.largest_seen = Some(id);
                self.respond(id, &Answer::Cancelled.result());
                self.send_cancel();
                self.notice("an approval request was too large to show and was cancelled");
            }
            Oversize::Update => {
                self.unreadable_in_a_row = 0;
                self.notice("an update was too large to read and was skipped");
            }
            Oversize::Unreadable => self.end("an oversized message that could not be read"),
        }
    }

    /// Takes one line of the agent's, whole. A line over the frame bound is taken by its form, from
    /// its first bytes, as [`Core::oversized`] takes it.
    pub fn receive(&mut self, line: &[u8], now: ContinuousInstant) {
        if line.len() > MAX_LINE_BYTES {
            self.oversized(&line[..PREFIX_BYTES], now);
            return;
        }
        if self.is_ended() {
            return;
        }
        self.now = now;
        let frame = serde_json::from_slice::<Value>(line).unwrap_or_default();
        let Some(envelope) = Envelope::read(&frame) else {
            self.unreadable();
            return;
        };
        self.unreadable_in_a_row = 0;
        match envelope {
            Envelope::Request { method, id } => {
                self.on_request(method, id, &frame["params"], line.len());
            }
            Envelope::Notification { method } => self.on_notification(method, &frame["params"]),
            Envelope::Response { id } => self.on_response(id, &frame, now),
        }
    }

    /// Counts a line that is not a JSON-RPC message the client reads.
    fn unreadable(&mut self) {
        self.unreadable_in_a_row += 1;
        self.notice("a line that is not a JSON-RPC message was dropped");
        if self.unreadable_in_a_row >= MAX_UNREADABLE_IN_A_ROW {
            self.end("too many lines in a row that are not JSON-RPC messages");
        }
    }

    fn is_this_session(&self, params: &Value) -> bool {
        self.session_id.is_some() && params["sessionId"].as_str() == self.session_id.as_deref()
    }

    fn on_request(&mut self, method: &str, id: u64, params: &Value, size: usize) {
        self.largest_seen = Some(self.largest_seen.map_or(id, |seen| seen.max(id)));
        if method == "session/request_permission" {
            if !self.is_this_session(params) {
                self.refuse(id, INVALID_PARAMS, "not this session");
                self.notice("a request for another session was refused");
            } else if size > MAX_APPROVAL_BYTES {
                self.respond(id, &Answer::Cancelled.result());
                self.notice("an approval request was too large to keep and was cancelled");
            } else if let Some(request) = Permission::parse(params, &self.config.member) {
                if !request.offers_a_mapped_option() {
                    self.respond(id, &Answer::Cancelled.result());
                    self.notice("an approval request offered no option the client can answer and was cancelled");
                } else {
                    if !request.can_accept() {
                        self.notice(
                            "an approval request can only be declined here; use the agent in its terminal for it",
                        );
                    }
                    self.events.push_back(Event::Approval { id, request });
                }
            } else {
                self.refuse(id, INVALID_PARAMS, "not a permission request");
                self.notice("a request that could not be read was refused");
            }
        } else if method.starts_with("fs/") || method.starts_with("terminal/") {
            // Neither is advertised, so a request for one is a fault of the agent's. Nothing runs.
            self.refuse(id, METHOD_NOT_FOUND, "method not found");
            self.notice("the agent asked for a file or terminal operation, which is not offered");
        } else {
            self.refuse(id, METHOD_NOT_FOUND, "method not found");
            self.notice("the agent asked for a method that is not offered");
        }
    }

    fn on_notification(&mut self, method: &str, params: &Value) {
        if method != "session/update" {
            self.notice("a notification of an unknown kind was dropped");
        } else if self.is_this_session(params) {
            self.events
                .push_back(Event::Update(params["update"].clone()));
        } else {
            self.notice("an update for another session was dropped");
        }
    }

    fn on_response(&mut self, id: u64, frame: &Value, now: ContinuousInstant) {
        let failed = frame.get("error").is_some();
        if id == self.initialize_id && matches!(self.phase, Phase::Initializing(_)) {
            self.on_initialized(frame, failed, now);
        } else if Some(id) == self.session_request_id {
            self.session_request_id = None;
            self.on_session_opened(frame, failed);
        } else if Some(id) == self.prompt {
            self.prompt = None;
            self.close_notices();
            let stop_reason = frame["result"]["stopReason"].as_str().map(str::to_owned);
            self.events.push_back(Event::PromptReply {
                id,
                stop_reason: stop_reason.filter(|_| !failed),
            });
        } else {
            self.notice("an answer to a request that was not asked was dropped");
        }
    }

    fn on_initialized(&mut self, frame: &Value, failed: bool, now: ContinuousInstant) {
        if failed {
            self.end("the agent answered initialize with an error");
            return;
        }
        let result = &frame["result"];
        if result["protocolVersion"].as_u64() != Some(u64::from(PROTOCOL_VERSION)) {
            self.end("the agent does not speak the protocol version the host speaks");
            return;
        }
        let agent_version = result["agentInfo"]["version"].as_str().map(str::to_owned);
        if agent_version.as_deref() != Some(self.config.expected_version.as_str()) {
            self.end("the agent reports a version other than the one it was started as");
            return;
        }
        let agent_name = result["agentInfo"]["name"].as_str().map(str::to_owned);
        self.agent = Some(Event::Ready {
            agent_name,
            agent_version,
        });
        let cwd = self.config.cwd.clone();
        self.session_request_id =
            Some(self.request("session/new", &json!({ "cwd": cwd, "mcpServers": [] })));
        self.phase = Phase::OpeningSession(now);
    }

    fn on_session_opened(&mut self, frame: &Value, failed: bool) {
        match frame["result"]["sessionId"].as_str() {
            Some(session)
                if !failed && !session.is_empty() && session.len() <= MAX_SESSION_ID_BYTES =>
            {
                self.session_id = Some(session.to_owned());
                self.phase = Phase::Ready;
                self.events.extend(self.agent.take());
            }
            _ => self.end("the agent did not open a session"),
        }
    }

    fn running(&self) -> Result<&str, Refusal> {
        match (&self.phase, &self.session_id) {
            (Phase::Ready, Some(session)) => Ok(session),
            _ => Err(Refusal::NotReady),
        }
    }

    /// Admits `text` as a prompt that the worker's queue will send later. Both ways of sending a
    /// prompt go through this one admission.
    ///
    /// # Errors
    ///
    /// Returns why the text is refused.
    pub fn queue(&self, text: &str) -> Result<(), Refusal> {
        Ok(admit(text, &self.config.member.text_prefixes)?)
    }

    /// Sends `text` as a prompt now, and returns its request id.
    ///
    /// # Errors
    ///
    /// Returns why the prompt is not sent: the text, a session that is not open, or a turn that
    /// runs.
    pub fn submit(&mut self, text: &str) -> Result<u64, Refusal> {
        admit(text, &self.config.member.text_prefixes)?;
        let session = self.running()?.to_owned();
        if self.prompt.is_some() {
            return Err(Refusal::TurnRunning);
        }
        self.close_notices();
        let id = self.request(
            "session/prompt",
            &json!({ "sessionId": session, "prompt": [{ "type": "text", "text": text }] }),
        );
        self.prompt = Some(id);
        Ok(id)
    }

    /// Sends `session/cancel` for the turn the person saw, `seen`: the request id of the prompt
    /// that was running then.
    ///
    /// A cancel for a turn that is no longer the running one is stale and is refused, so a late
    /// cancel never ends the next turn. With no prompt running a Gemini-dialect agent has nothing
    /// to cancel; a Qoder-dialect agent may run a turn of its own, so the cancel goes to it.
    ///
    /// # Errors
    ///
    /// Returns why the cancel is refused.
    pub fn cancel(&mut self, seen: Option<u64>) -> Result<(), Refusal> {
        self.running()?;
        match (self.prompt, self.config.member.dialect) {
            (Some(running), _) if seen != Some(running) => return Err(Refusal::Stale),
            (None, AcpDialect::Gemini) => return Err(Refusal::NothingToCancel),
            _ => {}
        }
        self.send_cancel();
        Ok(())
    }

    fn send_cancel(&mut self) {
        if let Some(session) = self.session_id.clone() {
            self.write(&json!({
                "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": session }
            }));
        }
    }

    /// Answers the approval request `id` with a person's decision.
    ///
    /// # Errors
    ///
    /// Returns why the answer is not sent.
    pub fn decide(
        &mut self,
        id: u64,
        request: &Permission,
        decision: Decision,
    ) -> Result<(), Refused> {
        let answer = request.answer(decision)?;
        self.respond(id, &answer.result());
        Ok(())
    }
}

/// The kinds of JSON-RPC message the client reads. Both agents number their requests from 0, so an
/// id is a non-negative integer, and a response carries exactly one of `result` and `error`, where
/// an `error` is an object with an integer `code` and a string `message`. A frame of any other
/// shape is not a message the client can answer.
enum Envelope<'a> {
    Request { method: &'a str, id: u64 },
    Notification { method: &'a str },
    Response { id: u64 },
}

impl<'a> Envelope<'a> {
    fn read(frame: &'a Value) -> Option<Self> {
        let object = frame.as_object()?;
        if *object.get("jsonrpc")? != "2.0" {
            return None;
        }
        let method = object.get("method").map(Value::as_str);
        let id = object.get("id").map(Value::as_u64);
        match (method, id) {
            (Some(method), Some(id)) => Some(Self::Request {
                method: method?,
                id: id?,
            }),
            (Some(method), None) => Some(Self::Notification { method: method? }),
            (None, Some(id)) if is_whole_response(object) => Some(Self::Response { id: id? }),
            _ => None,
        }
    }
}

/// Whether a response has exactly one of `result` and `error`, and an `error` that is whole.
fn is_whole_response(object: &serde_json::Map<String, Value>) -> bool {
    match (object.get("result"), object.get("error")) {
        (Some(_), None) => true,
        (None, Some(error)) => error["code"].is_i64() && error["message"].is_string(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use kr_plugin_sdk::acp::{AcpDialect, AcpMember};
    use kr_transport::clock::{ContinuousClock, SystemContinuousClock};

    use super::*;

    #[test]
    fn the_count_of_notices_that_were_not_shown_stops_at_its_largest_value() {
        let mut core = Core::new(
            Config {
                cwd: "/work".to_owned(),
                member: AcpMember {
                    protocol_version: 1,
                    dialect: AcpDialect::Qoder,
                    allowed_kinds: Vec::new(),
                    text_prefixes: Vec::new(),
                },
                expected_version: "1.1.63".to_owned(),
            },
            SystemContinuousClock::new().now(),
        );
        core.notices.shown = MAX_NOTICES_A_TURN;
        core.notices.skipped = u32::MAX - 1;
        core.notice("one more than the count can hold");
        core.notice("and another");
        assert_eq!(core.notices.skipped, u32::MAX);
    }
}
