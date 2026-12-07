//! `kr agent hook`: the call an agent makes into a session.
//!
//! An agent runs this command from a hook, once for each event it reports. The command reads the
//! event from its standard input, tells the worker of the session it runs in one small fact (this
//! agent works, waits, or has ended a turn), prints an empty object and ends with status 0. It
//! carries no decision: the empty object is what an agent reads as no opinion, so the command never
//! allows, denies or holds a tool call, and a hook that fails for any reason leaves the agent as it
//! was.
//!
//! What it sends is a hint. The request names the agent, one state and two digests: `source` stands
//! for the agent's own conversation, and `key` tells one wait of that conversation from another.
//! Nothing the agent wrote travels in it, and nothing is kept: the command writes no file, logs no
//! input and starts no process.
//!
//! Without `KR_SESSION` nothing is read and nothing is connected. With it, the worker is found from
//! the descriptor that the session published, and the one connection and the call share a bound of
//! half a second. The command never searches for a session.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::time::Duration;

use kr_ipc::paths::{EnvironmentPaths, HostPaths};
use kr_protocol::ids::{EnvironmentId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Digest256, Nullable};
use kr_protocol::signal::{
    AgentSignalSetParams, AgentSignalSetResult, AgentSignalState, SignalAgent,
};
use kr_protocol::worker::WorkerDescriptor;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::bind::{self, Bound};
use crate::cli::{AgentHookArguments, HookAgent};
use crate::error::{CliError, Result};
use crate::report::Completion;
use kr_client::shown::Shown;

/// The most bytes of an agent's input that the command reads. An input over it sends nothing.
pub const INPUT_LIMIT: u64 = 4 * 1024 * 1024;

/// How long the command waits for the agent's input to arrive whole.
pub const INPUT_BOUND: Duration = Duration::from_millis(400);

/// How long the one connection and the call take together.
pub const CALL_BOUND: Duration = Duration::from_millis(500);

/// The most environment directories the command looks into for the session's descriptor.
const ENVIRONMENTS_LOOKED_INTO: usize = 64;

/// What one event of an agent does to the host's record of that agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// The event is known and tells the host nothing it needs.
    Nothing,
    /// The agent works.
    Working,
    /// The agent waits, and the key names the wait.
    Blocked(Wait),
    /// The wait that the key names ended.
    Cleared(Wait),
    /// The turn ended.
    Done,
    /// The turn or the conversation ended with no end of a turn to report.
    Idle,
}

/// What a key is made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// A tool call: its name and its input.
    Call,
    /// An elicitation: its own identity.
    Elicitation,
}

/// One event of one agent, and what it does.
#[derive(Clone, Copy, Debug)]
pub struct Event {
    /// The agent that reports it.
    pub agent: SignalAgent,
    /// The agent's name for the event.
    pub name: &'static str,
    /// For a notice, the kind of notice the event stands for; the row applies to no other kind.
    pub notice: Option<&'static str>,
    /// What the event does.
    pub effect: Effect,
    /// Whether the event, when the agent says an interrupt caused it, is a turn-level `Idle`.
    pub idle_on_interrupt: bool,
}

impl Event {
    /// A row that an event of this name, and this kind of notice where it has one, selects.
    const fn of(agent: SignalAgent, name: &'static str, effect: Effect) -> Self {
        Self {
            agent,
            name,
            notice: None,
            effect,
            idle_on_interrupt: false,
        }
    }

    /// The row for a notice of one kind.
    const fn notice(agent: SignalAgent, kind: &'static str, effect: Effect) -> Self {
        Self {
            agent,
            name: "Notification",
            notice: Some(kind),
            effect,
            idle_on_interrupt: false,
        }
    }

    /// The row for a failed tool call: it clears its wait, unless an interrupt caused it.
    const fn failed_call(agent: SignalAgent) -> Self {
        Self {
            agent,
            name: "PostToolUseFailure",
            notice: None,
            effect: Effect::Cleared(Wait::Call),
            idle_on_interrupt: true,
        }
    }
}

/// The one table of events. An event that no row names changes nothing.
///
/// A permission REQUEST sets a wait and the permission NOTICE sets none: the notice arrives after
/// a pause, the request at once. An agent's own names are the vendor's: a name that the vendor
/// changes is a row to change here and nowhere else.
pub const EVENTS: &[Event] = &[
    // Claude Code.
    Event::of(
        SignalAgent::ClaudeCode,
        "PermissionRequest",
        Effect::Blocked(Wait::Call),
    ),
    Event::of(
        SignalAgent::ClaudeCode,
        "PermissionDenied",
        Effect::Cleared(Wait::Call),
    ),
    Event::of(
        SignalAgent::ClaudeCode,
        "PostToolUse",
        Effect::Cleared(Wait::Call),
    ),
    Event::failed_call(SignalAgent::ClaudeCode),
    Event::of(
        SignalAgent::ClaudeCode,
        "Elicitation",
        Effect::Blocked(Wait::Elicitation),
    ),
    Event::of(
        SignalAgent::ClaudeCode,
        "ElicitationResult",
        Effect::Cleared(Wait::Elicitation),
    ),
    Event::of(SignalAgent::ClaudeCode, "UserPromptSubmit", Effect::Working),
    Event::of(SignalAgent::ClaudeCode, "Stop", Effect::Done),
    Event::of(SignalAgent::ClaudeCode, "StopFailure", Effect::Idle),
    Event::notice(SignalAgent::ClaudeCode, "idle_prompt", Effect::Idle),
    Event::notice(
        SignalAgent::ClaudeCode,
        "permission_prompt",
        Effect::Nothing,
    ),
    Event::of(SignalAgent::ClaudeCode, "SessionEnd", Effect::Idle),
    // Codex: the events whose meaning is the same.
    Event::of(
        SignalAgent::Codex,
        "PermissionRequest",
        Effect::Blocked(Wait::Call),
    ),
    Event::of(
        SignalAgent::Codex,
        "PostToolUse",
        Effect::Cleared(Wait::Call),
    ),
    Event::of(SignalAgent::Codex, "UserPromptSubmit", Effect::Working),
    Event::of(SignalAgent::Codex, "Stop", Effect::Done),
];

/// The members of an agent's input that the command reads. Every other member is ignored, and a
/// member of another type than the one expected reads as absent.
#[derive(Default, Deserialize)]
struct Input {
    #[serde(default, deserialize_with = "text")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "text")]
    hook_event_name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    notification_type: Option<String>,
    #[serde(default, deserialize_with = "text")]
    tool_name: Option<String>,
    #[serde(default)]
    tool_input: Option<Json>,
    #[serde(default, deserialize_with = "text")]
    elicitation_id: Option<String>,
    #[serde(default, deserialize_with = "text")]
    mcp_server_name: Option<String>,
    #[serde(default, deserialize_with = "flag")]
    is_interrupt: bool,
}

/// Reads a member that is text, and takes anything else, and an empty text, as absent.
fn text<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Member {
        Text(String),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Member::deserialize(deserializer)? {
        Member::Text(text) if !text.is_empty() => Some(text),
        Member::Text(_) | Member::Other(_) => None,
    })
}

/// Reads a member that is true or false, and takes anything else as false.
fn flag<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Member {
        Flag(bool),
        Other(serde::de::IgnoredAny),
    }
    Ok(matches!(
        Member::deserialize(deserializer)?,
        Member::Flag(true)
    ))
}

/// Runs `kr agent hook`.
///
/// It prints an empty object and ends with status 0 in every case: whatever the agent's input is,
/// whatever the worker says and however long it takes.
///
/// # Errors
///
/// Never fails: the result type is the command table's.
pub async fn run(
    paths: &HostPaths,
    arguments: &AgentHookArguments,
    _json: bool,
) -> Result<Completion> {
    let _ = hook(paths, signal_agent(arguments.agent)).await;
    say_nothing();
    Ok(Completion::Done)
}

/// Sends the signal that the agent's input stands for, when there is one.
async fn hook(paths: &HostPaths, agent: SignalAgent) -> Result<()> {
    let session = crate::resolve::current_session().ok_or_else(unsent)?;
    let input = read_input().await.ok_or_else(unsent)?;
    let signal = signal_for(agent, session, &input).ok_or_else(unsent)?;
    tokio::time::timeout(CALL_BOUND, deliver(paths, &signal))
        .await
        .map_err(|_| unsent())?
}

/// The reason that nothing was sent. It is never shown.
fn unsent() -> CliError {
    CliError::Other(Shown::said("the hook sent no signal"))
}

/// The agent that a name on the command line stands for.
const fn signal_agent(agent: HookAgent) -> SignalAgent {
    match agent {
        HookAgent::ClaudeCode => SignalAgent::ClaudeCode,
        HookAgent::Codex => SignalAgent::Codex,
    }
}

/// Prints the empty object that tells an agent the hook has no opinion.
fn say_nothing() {
    crate::output::document(&crate::output::Document::new());
}

/// Reads the agent's input, up to [`INPUT_LIMIT`] bytes and for [`INPUT_BOUND`].
///
/// The read runs on a thread of its own, so an agent that holds its input open leaves the command
/// to go on without it: the thread ends with the process.
async fn read_input() -> Option<Vec<u8>> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("hook-input".to_owned())
        .spawn(move || {
            let mut buffer = Vec::new();
            let read = std::io::stdin()
                .lock()
                .take(INPUT_LIMIT + 1)
                .read_to_end(&mut buffer);
            let whole = read.is_ok() && u64::try_from(buffer.len()).is_ok_and(|n| n <= INPUT_LIMIT);
            let _ = sender.send(whole.then_some(buffer));
        })
        .ok()?;
    tokio::time::timeout(INPUT_BOUND, receiver)
        .await
        .ok()?
        .ok()?
}

/// Works out the signal that one event of `agent` stands for in the session `session`, or `None`
/// when the input cannot be read, names no conversation, or is an event that changes nothing.
#[must_use]
pub fn signal_for(
    agent: SignalAgent,
    session: SessionId,
    input: &[u8],
) -> Option<AgentSignalSetParams> {
    let input: Input = serde_json::from_slice(input).ok()?;
    let conversation = input.session_id.as_deref()?;
    let name = input.hook_event_name.as_deref()?;
    let event = EVENTS.iter().find(|event| {
        event.agent == agent
            && event.name == name
            && event
                .notice
                .is_none_or(|kind| Some(kind) == input.notification_type.as_deref())
    })?;
    let effect = if event.idle_on_interrupt && input.is_interrupt {
        Effect::Idle
    } else {
        event.effect
    };
    let (state, wait) = match effect {
        Effect::Nothing => return None,
        Effect::Working => (AgentSignalState::Working, None),
        Effect::Blocked(wait) => (AgentSignalState::Blocked, Some(wait)),
        Effect::Cleared(wait) => (AgentSignalState::Clear, Some(wait)),
        Effect::Done => (AgentSignalState::Done, None),
        Effect::Idle => (AgentSignalState::Idle, None),
    };
    Some(AgentSignalSetParams {
        session_id: session,
        agent,
        state,
        source: source_digest(agent, conversation),
        key: Nullable(wait.map(|wait| key_digest(agent, wait, &input))),
    })
}

/// The digest that stands for the agent's own conversation.
fn source_digest(agent: SignalAgent, conversation: &str) -> Digest256 {
    let mut hasher = Sha256::new();
    put(&mut hasher, b"kr-agent-signal-source/1");
    put(&mut hasher, agent.as_str().as_bytes());
    put(&mut hasher, conversation.as_bytes());
    Digest256::from_bytes(hasher.finalize().into())
}

/// The digest that tells one wait of a conversation from another.
///
/// A tool call is told by its name and its input at every event, because the identity that an
/// agent gives a call is not known to stand in the input of the request as well as in the input of
/// the call's end. An identical parallel call has the same key; the host counts such waits.
fn key_digest(agent: SignalAgent, wait: Wait, input: &Input) -> Digest256 {
    let mut hasher = Sha256::new();
    put(&mut hasher, b"kr-agent-signal-key/1");
    put(&mut hasher, agent.as_str().as_bytes());
    match wait {
        Wait::Call => {
            put(&mut hasher, b"call");
            put(
                &mut hasher,
                input.tool_name.as_deref().unwrap_or_default().as_bytes(),
            );
            absorb(
                &mut hasher,
                input.tool_input.as_ref().unwrap_or(&Json::Null),
            );
        }
        Wait::Elicitation => {
            put(&mut hasher, b"elicitation");
            let identity = input
                .elicitation_id
                .as_deref()
                .or(input.mcp_server_name.as_deref());
            put(&mut hasher, identity.unwrap_or_default().as_bytes());
        }
    }
    Digest256::from_bytes(hasher.finalize().into())
}

/// Adds one field to a digest, with its length first, so that two fields never run together.
fn put(hasher: &mut Sha256, bytes: &[u8]) {
    count(hasher, bytes.len());
    hasher.update(bytes);
}

/// A JSON value of an agent's input, read to be digested. The members of an object stand in the
/// order of their names, so the order in which an agent wrote them changes nothing.
#[derive(Deserialize)]
#[serde(untagged)]
enum Json {
    Null,
    Flag(bool),
    Whole(i64),
    Large(u64),
    Real(f64),
    Text(String),
    List(Vec<Json>),
    Members(BTreeMap<String, Json>),
}

/// Adds how many there are of something to a digest.
fn count(hasher: &mut Sha256, number: usize) {
    hasher.update(u64::try_from(number).unwrap_or(u64::MAX).to_be_bytes());
}

/// Adds a JSON value to a digest, each kind of value under a mark of its own.
fn absorb(hasher: &mut Sha256, value: &Json) {
    match value {
        Json::Null => hasher.update([0]),
        Json::Flag(flag) => hasher.update([1, u8::from(*flag)]),
        Json::Whole(number) => {
            hasher.update([2]);
            hasher.update(number.to_be_bytes());
        }
        Json::Large(number) => {
            hasher.update([3]);
            hasher.update(number.to_be_bytes());
        }
        Json::Real(number) => {
            hasher.update([4]);
            hasher.update(number.to_bits().to_be_bytes());
        }
        Json::Text(text) => {
            hasher.update([5]);
            put(hasher, text.as_bytes());
        }
        Json::List(items) => {
            hasher.update([6]);
            count(hasher, items.len());
            for item in items {
                absorb(hasher, item);
            }
        }
        Json::Members(members) => {
            hasher.update([7]);
            count(hasher, members.len());
            for (name, member) in members {
                put(hasher, name.as_bytes());
                absorb(hasher, member);
            }
        }
    }
}

/// Makes the one connection to the session's worker and sends the signal.
async fn deliver(paths: &HostPaths, signal: &AgentSignalSetParams) -> Result<()> {
    let descriptor = published(paths, signal.session_id).ok_or_else(unsent)?;
    let bound = Bound { descriptor };
    let mut client = bind::open_for_a_call(&bound, crate::build_id()).await?;
    let _: AgentSignalSetResult =
        bind::mutate(&mut client, Method::AgentSignalSet, bound.target(), signal).await?;
    Ok(())
}

/// Reads the descriptor that the session published, from the directories of this installation.
/// It reads and writes nothing else, and it makes no environment that does not exist.
fn published(paths: &HostPaths, session: SessionId) -> Option<WorkerDescriptor> {
    environments(paths).iter().find_map(|environment| {
        kr_ipc::descriptor::read(environment, session)
            .ok()
            .flatten()
    })
}

/// The environments that have a directory in this installation, read and never made.
fn environments(paths: &HostPaths) -> Vec<EnvironmentPaths> {
    let mut found: Vec<EnvironmentId> = Vec::new();
    if let Ok(text) = std::fs::read_to_string(paths.environment_id_file())
        && let Ok(own) = text.trim().parse::<EnvironmentId>()
    {
        found.push(own);
    }
    if let Ok(entries) = std::fs::read_dir(paths.state_root().join("environments")) {
        for entry in entries.flatten().take(ENVIRONMENTS_LOOKED_INTO) {
            if let Ok(other) = kr_ipc::paths::read_environment_marker(&entry.path())
                && !found.contains(&other)
            {
                found.push(other);
            }
        }
    }
    found
        .into_iter()
        .map(|identifier| paths.environment(identifier))
        .collect()
}
