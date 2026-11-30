//! The host and the voice service a phone's call runs against on a simulator or an emulator.
//!
//! This is not a test of the product by itself: it is the machine side of a device run, and a
//! script starts it (`scripts/e2e-voice-call-device.sh`), so it is ignored in an ordinary run.
//! It starts the real daemon, on the loopback interface, and a stand-in for the managed voice
//! service on one loopback port that answers a call's offer with an answer built from the offer's
//! sections. It then issues a direct invitation that a phone pairs with, approves the phone as the
//! host's owner, and stays up while the phone starts a call, until the script says the phone is
//! done. It writes what the voice service and the daemon saw, for the script to judge beside what
//! the phone reported.
//!
//! The script and this suite talk through files in `KR_HARNESS_DIR`, on the internal disk:
//!
//! | File | Written by | Holds |
//! | --- | --- | --- |
//! | `ready.json` | this suite | the voice service's origin and port and the token its control accepts |
//! | `go` | the script | nothing; the phone is installed and the invitation may be issued |
//! | `invitation.txt` | this suite | the direct invitation, with the host reachable at `KR_HARNESS_PEER` |
//! | `figures.txt` | the script | the phone's result lines, for the figure of the first audio |
//! | `down` | the script | nothing; the voice service goes down and stays down |
//! | `finish` | the script | nothing; the phone is done |
//! | `report.json` | this suite | what the voice service saw, and what the phone's peer reported |
//!
//! `KR_HARNESS_PEER` is the name the phone reaches this machine by: `127.0.0.1` for a simulator,
//! which shares the machine's network, and `10.0.2.2` for an emulator. `KR_HARNESS_SECONDS`
//! bounds the whole run. It is for the machines a simulator or an emulator runs on, which are Unix.
//!
//! A run of spoken requests (`KR_HARNESS_SESSIONS`, how many real sessions the host holds, which
//! `ready.json` names) has the host adopt that many sessions, so that a status can be read, and
//! `KR_HARNESS_LEG` names the leg: `dtx` has the peer answer the call's offer with an answer that
//! turns discontinuous transmission on. The report then also holds what the voice service's control
//! was told to carry to the model, and what the host's session workers were sent, in order.
//!
//! A run that names the phone's audio peer (`KR_HARNESS_AUDIO_PORT`, the loopback port on this
//! machine that reaches it, and `KR_HARNESS_AUDIO_TOKEN`) has the voice service ask the peer for
//! each call's answer, so that the call connects and carries audio, and has this suite read what
//! the peer received once a second. Without one the answer leads nowhere and the call fails. The
//! phone's figure of the first audio played out is written, beside the machine it was taken with,
//! as one section of the run's evidence; it asserts no value.
//!
//! A guarded run (`KR_HARNESS_GUARD=1`, from the script's `guarded` option) puts the live case's
//! guard in front of the host's voice service, with the limits of a call of the least length the
//! service accepts, and the stand-in keeps a ledger. The phone asks for those seconds (`ready.json`
//! names them as `call_seconds`), the guard holds the limits at the start, and once the phone has
//! ended the call the report holds the live case's own verdict on its hold, its rate version and
//! its settled balance. The stand-in stands for the service in every run of this suite.
//!
//! The case that names a live service (`a_phone_runs_a_live_call_through_the_managed_voice_service`)
//! reads the variables that name the service, the account and the limits (see that case), and
//! refuses to create a call from them until a phone makes the call: a run from the environment
//! stops at a named control before any request. The code that holds the limits and the assertions
//! runs in this suite against a stand-in on this machine, where the reds show the controls that
//! stop a call before it is created, and the assertions on its hold, its settled balance and its
//! close. A pass here is a stand-in's pass: it shows nothing of a provider, a real account or a
//! phone. No test here makes a live provider call.

#![cfg(unix)]

mod net_support;
mod voice_support;

#[path = "../../../apps/companion/src-tauri/src/probe/answer.rs"]
mod answer;
#[path = "../../../tests/perf/src/record.rs"]
mod record;

use std::future::Future;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use kr_client::error::ClientError;
use kr_client::services::ServiceFuture;
use kr_client::services::voice::{
    AcceptedRate, StartAttempt, VoiceClosure, VoiceMetadata, VoiceProviderService,
    VoiceProviderTerms, VoiceRefusal, VoiceRefusalReason, VoiceSession, VoiceSessionRequest,
    VoiceStart,
};
use kr_controller::managed_transport::{ManagedTransport, VOICE_DEADLINES};
use kr_controller::service::Clocks;
use kr_controller::voice::VoiceModule;
use kr_crypto::keys::DeviceKeys;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::ErrorCode;
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::ids::{EnvironmentId, SessionId};
use kr_protocol::invitation::InviteGrantKind;
use kr_protocol::method::Method;
use kr_protocol::pairing::{NetworkHint, QrPayload};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_protocol::service::GatewayOrigin;
use kr_protocol::voice::{
    VoiceGrantParams, VoicePrepareParams, VoicePrepareResult, VoiceRate, VoiceStartOutcome,
    VoiceStartParams, VoiceStopParams, VoiceStopResult,
};
use net_support::pairing::{self as calls, Signer};
use net_support::{Host, proposal};
use voice_support::StandIn;

/// The token the phone's account holds, which the stand-in's control accepts.
const TOKEN: &str = "harness-account-token";

/// How long the phone is given to ask for its invitation after the script says it is installed.
const INVITATION_WAIT: Duration = Duration::from_secs(60);

/// The phone's audio peer on this machine's loopback interface: the port that reaches it and the
/// token it accepts.
#[derive(Clone)]
struct AudioPeer {
    port: u16,
    token: String,
}

impl AudioPeer {
    /// The peer a run names, if it names one.
    fn named() -> Option<Self> {
        let port = std::env::var("KR_HARNESS_AUDIO_PORT").ok()?.parse().ok()?;
        let token = std::env::var("KR_HARNESS_AUDIO_TOKEN").ok()?;
        Some(Self { port, token })
    }

    /// One request to the peer: its status and its text.
    async fn ask(
        &self,
        method: &str,
        path: &str,
        body: &str,
        within: Duration,
    ) -> Result<(u16, String), String> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let exchange = async {
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", self.port))
                .await
                .map_err(|error| format!("no connection to the peer: {error}"))?;
            let request = format!(
                "{method} {path} HTTP/1.1\r\nhost: 127.0.0.1\r\nx-peer-token: {}\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                self.token,
                body.len()
            );
            stream
                .write_all(request.as_bytes())
                .await
                .map_err(|error| format!("the request was not sent: {error}"))?;
            let mut bytes = Vec::new();
            stream
                .read_to_end(&mut bytes)
                .await
                .map_err(|error| format!("the answer was not read: {error}"))?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let (head, body) = text
                .split_once("\r\n\r\n")
                .ok_or_else(|| "the peer answered with no head".to_owned())?;
            let status = head
                .split_whitespace()
                .nth(1)
                .and_then(|status| status.parse().ok())
                .ok_or_else(|| "the peer answered with no status".to_owned())?;
            Ok((status, body.to_owned()))
        };
        tokio::time::timeout(within, exchange)
            .await
            .map_err(|_| "the peer did not answer in time".to_owned())?
    }
}

/// What the phone's peer was asked and what it said, for the report.
#[derive(Default)]
struct PeerLog {
    /// How many offers were relayed to it, and how many it answered.
    relayed: usize,
    answered: usize,
    /// Why an answer was not got.
    errors: Vec<String>,
    /// When each offer was relayed and each answer came back, in seconds since the run began.
    times: Vec<(String, u64)>,
}

/// The document an operator writes to name the voice service.
fn document_naming(origin: &str) -> ConfigurationDocument {
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    document.voice.broker_origin = Nullable::some(origin.to_owned());
    document
}

/// Waits until `file` exists, or `within` passes.
async fn appears(file: &Path, within: Duration) -> bool {
    let end = Instant::now() + within;
    while !file.exists() {
        if Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    true
}

/// Writes `text` to `file` where only this user can read it.
fn write_private(file: &Path, text: &str) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let mut open = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(file)
        .expect("a file in the harness directory");
    open.write_all(text.as_bytes())
        .expect("the file is written");
}

/// The invitation's text with the host reachable at `peer`: the port the host bound, on the name
/// the phone reaches this machine by. The hint is only where to dial; the host's endpoint identity
/// is what authenticates it.
fn invitation_for(invited: &kr_protocol::invitation::PairInviteResult, peer: &str) -> String {
    let mut payload = calls::direct_payload(invited);
    let port = payload
        .network_config
        .direct_addresses
        .first()
        .and_then(|hint| hint.as_str().rsplit_once(':'))
        .map(|(_, port)| port.to_owned())
        .expect("the host names an address to dial");
    payload.network_config.direct_addresses =
        vec![NetworkHint::new(format!("{peer}:{port}")).expect("an address that is a hint")];
    QrPayload::Direct(Box::new(payload))
        .to_text()
        .expect("a payload that is text")
        .to_string()
}

/// The file the figure of the first audio is kept in, under the run's evidence directory.
const RECORD: &str = "kr-voice-first-audio.md";

/// The heading of the section that holds the figure.
const MEASUREMENT: &str = "KR-PERF-010 first audio played out of a phone (stand-in figure)";

/// The check the phone's result names its figure by.
const FIGURE_CHECK: &str = "check=the first audio played out ok=";

/// The section's lines for the figure a phone's result holds: the conditions of the machine the
/// run was made with, then the figure or the reason there is none, with both boundaries it was
/// taken between and the rule that makes it an estimate. It asserts nothing about the value: the
/// stand-in service answers at once and the peer is a full agent, so the figure says how this
/// application's own path behaves against a stand-in, and not what a person hears from a provider.
fn figure_section(
    platform: &str,
    phone_result: &str,
    conditions: &record::Conditions,
) -> Vec<String> {
    let line = phone_result
        .lines()
        .find(|line| line.starts_with(FIGURE_CHECK));
    let figure = line.and_then(|line| {
        line.split_once("figure first_audio_ms=")
            .and_then(|(_, rest)| rest.split(';').next())
            .and_then(|ms| ms.trim().parse::<u64>().ok())
    });
    let mut lines = conditions.lines();
    lines.push(format!(
        "  phone             {platform}, a debug build against the stand-in voice service"
    ));
    lines.push(match (figure, line) {
        (Some(ms), _) => format!("  first audio       {ms} ms, an estimate"),
        (None, Some(line)) => format!(
            "  first audio       not measured: {}",
            line.split_once(" detail=")
                .map_or("no reason given", |(_, why)| why)
        ),
        (None, None) => {
            "  first audio       not measured: the phone's result holds no figure".to_owned()
        }
    });
    lines.push(
        "  from              the entry of the call's start in this application, not the person's press"
            .to_owned(),
    );
    lines.push(
        "  to                this application's receipt of the news that native code observed audio \
         played out, not the observation itself"
            .to_owned(),
    );
    lines.push(match platform {
        "android" => "  rule              the first buffer handed to the speaker side with a sample above a \
                      floor, while playback is on, unmuted and uninterrupted"
            .to_owned(),
        _ => "  rule              the first reading of the connection's statistics in which the audio \
              energy and the playout sample count both grew while playback was on, and the reading did \
              not span a change of that state"
            .to_owned(),
    });
    lines.push(
        "  verdict           recorded, not asserted: the target is a person's release build against the \
         managed service, which no stand-in run measures"
            .to_owned(),
    );
    lines.push(
        "  delegation        latency unavailable: no delegation reaches a host action in this \
         version, and the fixed commentary calls no host"
            .to_owned(),
    );
    lines
}

/// What the peer has received now, with the seconds since the run began; an error is kept as one.
async fn read_figures(peer: &AudioPeer, since: Instant) -> serde_json::Value {
    let seconds = since.elapsed().as_secs();
    match peer
        .ask("GET", "/figures", "", Duration::from_secs(5))
        .await
    {
        Ok((200, text)) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(figures) => serde_json::json!({ "seconds": seconds, "figures": figures }),
            Err(error) => serde_json::json!({ "seconds": seconds, "error": error.to_string() }),
        },
        Ok((status, _)) => {
            serde_json::json!({ "seconds": seconds, "error": format!("status {status}") })
        }
        Err(error) => serde_json::json!({ "seconds": seconds, "error": error }),
    }
}

/// KR-REQ-15.01: runs the host and the voice service for one phone, from its invitation to its end.
///
/// The script's `outage` and `delegating` modes show, on a simulator or an emulator, a call from the
/// pairing to its end through the real daemon and the real native code: native code holds the
/// capture and the playback, audio is carried in both directions (read from the connection's
/// counters), and each leg of the gate that hands spoken requests to the host is answered against a
/// stand-in for the voice service. A simulator has no microphone, so there the capture is a
/// synthetic device or reads unavailable. That is the client delegation and the provider interface,
/// with the provider replaced.
///
/// It does not show the provider's own answer, the live model, a production broker origin, or what
/// a phone's audio session does to a call. The peer that answers the offer is the application's own,
/// marked as the provider's. It holds no provider key and makes no live provider call, and the one
/// other case here that names a service refuses, from the environment, to create a call at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "started by scripts/e2e-voice-call-device.sh beside a simulator or an emulator"]
async fn a_phone_is_paired_and_runs_a_call_against_a_real_host() {
    let directory = PathBuf::from(std::env::var("KR_HARNESS_DIR").expect("KR_HARNESS_DIR"));
    let peer = std::env::var("KR_HARNESS_PEER").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let seconds: u64 = std::env::var("KR_HARNESS_SECONDS")
        .ok()
        .and_then(|seconds| seconds.parse().ok())
        .unwrap_or(900);
    let end = Instant::now() + Duration::from_secs(seconds);
    let left = || end.saturating_duration_since(Instant::now());

    let sessions: u64 = std::env::var("KR_HARNESS_SESSIONS")
        .ok()
        .and_then(|sessions| sessions.parse().ok())
        .unwrap_or(0);
    // The answer path the peer is asked for: the leg that has the answer turn discontinuous
    // transmission on asks for it.
    let answer_path = if std::env::var("KR_HARNESS_LEG").as_deref() == Ok("dtx") {
        "/answer?dtx=1"
    } else {
        "/answer"
    };

    let began = Instant::now();
    let window = record::Window::open_without_speed();
    let stand_in = StandIn::start().await;
    let audio = AudioPeer::named();
    let relay = Arc::new(Mutex::new(PeerLog::default()));
    match audio.clone() {
        Some(peer) => {
            let relay = Arc::clone(&relay);
            stand_in.answer_offers_with(move |offer| {
                let (peer, relay) = (peer.clone(), Arc::clone(&relay));
                async move {
                    {
                        let mut log = relay.lock().expect("the relay's log");
                        log.relayed += 1;
                        log.times
                            .push(("offer relayed".to_owned(), began.elapsed().as_secs()));
                    }
                    match peer
                        .ask("POST", answer_path, &offer, Duration::from_secs(45))
                        .await
                    {
                        Ok((200, answer)) => {
                            let mut log = relay.lock().expect("the relay's log");
                            log.answered += 1;
                            log.times
                                .push(("answer back".to_owned(), began.elapsed().as_secs()));
                            answer
                        }
                        Ok((status, text)) => {
                            relay
                                .lock()
                                .expect("the relay's log")
                                .errors
                                .push(format!("the peer answered {status}: {text}"));
                            String::new()
                        }
                        Err(error) => {
                            relay.lock().expect("the relay's log").errors.push(error);
                            String::new()
                        }
                    }
                }
            });
        }
        None => stand_in.answer_offers_with(|offer| async move {
            answer::answer_for(&offer).unwrap_or_default()
        }),
    }
    stand_in.accept_control_token(TOKEN);
    let (host, owner, workers) = if sessions == 0 {
        let owner = DeviceKeys::generate().expect("owner keys");
        let host = Host::start_with_document(&owner, &document_naming(stand_in.origin())).await;
        (host, owner, Vec::new())
    } else {
        let adopted = net_support::worker::Adopted::start_with_document(
            sessions,
            &document_naming(stand_in.origin()),
        )
        .await;
        (adopted.host, adopted.owner, adopted.workers)
    };
    host.controller()
        .host_account()
        .keep_for_test(stand_in.host_grant())
        .await;

    // A guarded run puts the live case's guard in front of the host's service, and the phone then
    // asks for the seconds its limits allow.
    let guarded = if std::env::var("KR_HARNESS_GUARD").as_deref() == Ok("1") {
        Some(guard_the_host(&host, &stand_in).await)
    } else {
        None
    };

    write_private(
        &directory.join("ready.json"),
        &serde_json::json!({
            "origin": stand_in.origin(),
            "token": TOKEN,
            "call_seconds": guarded.as_ref().map(|guarded| guarded.terms.seconds),
            "session_ids": workers
                .iter()
                .map(|worker| worker.session_id.to_string())
                .collect::<Vec<_>>(),
        })
        .to_string(),
    );
    assert!(
        appears(&directory.join("go"), INVITATION_WAIT.min(left())).await,
        "the script never said the phone was ready"
    );

    // The invitation lives for minutes, so it is issued only now, with the phone installed.
    let mut client = host.client().await;
    let signer = Signer::OwnerDevice(&owner);
    // Paired with the history of a session from its start where the run reads one: what a call is
    // told of a session is decided against the history the pairing reaches, and none reaches nothing.
    let mut proposed = proposal(&[ActionRight::SessionView, ActionRight::AgentPrompt]);
    if sessions > 0 {
        proposed.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    }
    let invited = calls::invite_direct(
        host.environment_id,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &proposed,
        &signer,
    )
    .await
    .expect("a direct invitation");
    write_private(
        &directory.join("invitation.txt"),
        &invitation_for(&invited, &peer),
    );

    // The phone redeems it, and the host's owner approves the device that did.
    let approval = async {
        loop {
            let status = calls::owner_status(&mut client, invited.invitation_id)
                .await
                .expect("the invitation's status");
            if status.owner.0.and_then(|view| view.approval.0).is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    tokio::time::timeout(left(), approval)
        .await
        .expect("the phone redeemed the invitation");
    calls::confirm_candidate(
        host.environment_id,
        &mut client,
        invited.invitation_id,
        &signer,
    )
    .await
    .expect("the owner approves the phone");

    // The phone runs its call. The script says when the voice service goes down and when the phone
    // is done; while it runs, what the phone's peer has received is read once a second.
    let mut figures = Vec::new();
    let mut went_down = false;
    let started = Instant::now();
    while !directory.join("finish").exists() && !left().is_zero() {
        if !went_down && directory.join("down").exists() {
            stand_in.go_down();
            went_down = true;
        }
        if let Some(peer) = &audio
            && relay.lock().expect("the relay's log").answered > 0
        {
            figures.push(read_figures(peer, started).await);
        }
        tokio::time::sleep(Duration::from_millis(750)).await;
    }
    if let Some(peer) = &audio {
        figures.push(read_figures(peer, started).await);
    }

    // The phone's figure, from the lines the script handed over, kept beside the machine's conditions.
    if let Ok(result) = std::fs::read_to_string(directory.join("figures.txt")) {
        let platform =
            std::env::var("KR_HARNESS_PLATFORM").unwrap_or_else(|_| "unknown".to_owned());
        record::report(
            RECORD,
            MEASUREMENT,
            &figure_section(&platform, &result, &window.close()),
        );
    }

    let control = stand_in.control().report();
    let guard = guarded.as_ref().map(|guarded| guarded.report(&stand_in));
    let report = serde_json::json!({
        "guard": guard,
        "creations": stand_in.count("/api/voice/sessions"),
        // The closes the host sent, which it signs with its own account's token: the phone may close
        // a call over HTTP too, with its own, and that is not the host telling the service.
        "host_closes": stand_in
            .seen()
            .iter()
            .filter(|request| {
                request.path == "/api/voice/sessions/call-1/close"
                    && request.authorization.as_deref()
                        == Some(format!("Bearer {}", voice_support::HOST_TOKEN).as_str())
            })
            .count(),
        "control_tokens": control
            .upgrades
            .iter()
            .map(|upgrade| upgrade.authorization.clone())
            .collect::<Vec<_>>(),
        // What the phone asked of the control: its frames, whatever became of them. The route only
        // lets some of them through to the provider, and a close is the service's own.
        "control_commands": control
            .frames
            .iter()
            .filter_map(|frame| serde_json::from_str::<serde_json::Value>(frame).ok())
            .filter_map(|frame| frame["command"].as_str().map(str::to_owned))
            .collect::<Vec<_>>(),
        "token": TOKEN,
        // What the control carried on to the model, whatever it was about: the attach words and the
        // sentence each delegation was answered with, by the delegation's identifier.
        "control_sent": control
            .sent
            .iter()
            .map(|sent| serde_json::json!({
                "id": sent.id,
                "command": sent.command,
                "delegation": sent.delegation,
                "content": sent.content,
            }))
            .collect::<Vec<_>>(),
        // What the host's session workers were sent, in order, by method.
        "worker_received": workers
            .iter()
            .map(|worker| worker
                .service
                .received()
                .iter()
                .map(|(method, _)| method.as_str().to_owned())
                .collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        "went_down": went_down,
        // When each request reached the voice service, for reading a run's delays against the
        // phone's own log.
        "requests": stand_in
            .seen()
            .iter()
            .map(|request| serde_json::json!({ "path": request.path, "at_ms": request.at_ms.to_string() }))
            .collect::<Vec<_>>(),
        "peer": audio.as_ref().map(|_| {
            let log = relay.lock().expect("the relay's log");
            serde_json::json!({
                "relayed": log.relayed,
                "answered": log.answered,
                "errors": log.errors,
                "times": log.times,
                "figures": figures,
            })
        }),
    });
    write_private(&directory.join("report.json"), &report.to_string());
    host.stop().await;
    for worker in workers {
        worker.stop().await;
    }
}

// ---------------------------------------------------------------------------------------------
// The live leg: the limits of one managed call under a real account, and what it must show
// ---------------------------------------------------------------------------------------------

/// The names of the variables that give the live case its terms.
const ORIGIN_VARIABLE: &str = "KR_LIVE_VOICE_ORIGIN";
const ACCOUNT_FILE_VARIABLE: &str = "KR_LIVE_VOICE_ACCOUNT_FILE";
const SECONDS_VARIABLE: &str = "KR_LIVE_VOICE_SECONDS";
const RATE_VERSION_VARIABLE: &str = "KR_LIVE_VOICE_RATE_VERSION";
const MAX_UNITS_VARIABLE: &str = "KR_LIVE_VOICE_MAX_UNITS";
const BALANCE_BEFORE_VARIABLE: &str = "KR_LIVE_VOICE_BALANCE_BEFORE";
/// The file the balance after the call is written to, once the call is over. A running process
/// cannot be handed a variable it was not started with, so the balance read after the call comes
/// from a file that does not exist when the run starts, and that the case then waits for.
const BALANCE_AFTER_FILE_VARIABLE: &str = "KR_LIVE_VOICE_BALANCE_AFTER_FILE";

/// What a person is told when a call may still be open, and metered, at the service.
const CALL_MAY_BE_OPEN: &str =
    "the call may still be open and metered: check the account before anything else";

/// How long the case waits for the file that holds the balance after the call.
const BALANCE_WAIT: Duration = Duration::from_secs(300);

/// The least a call may be authorised for: the service refuses a request for fewer seconds.
const LIVE_MINIMUM_SECONDS: u32 = 60;

/// What a live run may spend and under which terms. Every value is named by the person who starts
/// the run: there is no default and no shipped setting.
#[derive(Clone)]
struct LiveTerms {
    /// The service's origin.
    origin: String,
    /// The access token of the account the call is made under.
    token: String,
    /// The seconds the call is authorised for: at least the service's minimum, and the most this
    /// run may ask for.
    seconds: u32,
    /// The version of the rate the person read and approved.
    rate_version: String,
    /// The most the call's hold may be, in minor units.
    max_units: u64,
    /// The account's settled balance before the call, read by the person.
    balance_before: u64,
    /// The file the balance after the call is written to. It did not exist when the terms were
    /// read, so a result in it was written for this call.
    balance_after_file: PathBuf,
    /// Whether the terms were read from the environment, which names a service that this case
    /// does not make a call to until a phone makes it.
    from_environment: bool,
}

impl std::fmt::Debug for LiveTerms {
    /// The terms without the access token, which this case never renders.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LiveTerms")
            .field("origin", &self.origin)
            .field("seconds", &self.seconds)
            .field("rate_version", &self.rate_version)
            .field("max_units", &self.max_units)
            .field("balance_before", &self.balance_before)
            .finish_non_exhaustive()
    }
}

/// Where the terms' variables are read from.
type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// A limit that was not kept, or a term that was not given, found before anything is created. It is
/// local: no request has been made when one of these is returned, so none of them says anything of
/// what the service would have answered.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Control {
    /// A variable that names a term is not set, or is empty.
    NotGiven(&'static str),
    /// A variable that names a number does not hold one.
    NotANumber(&'static str),
    /// The account's file is not there.
    AccountFileMissing,
    /// The account's file is not a regular file that only its owner can read and write.
    AccountFileNotPrivate,
    /// The account's file holds no token.
    AccountFileEmpty,
    /// The file the balance after the call is written to exists already, so what it holds could be
    /// from another call.
    BalanceAfterFileExists,
    /// The folder the balance after the call is written to is not there, or is not a folder: the
    /// wait for the file could not end in a number.
    BalanceAfterFolderMissing,
    /// The file the balance after the call is written to cannot be looked at for a reason other
    /// than that it is not there, so its absence is not known.
    BalanceAfterFileUnchecked,
    /// The terms were read from the environment, and this case creates no call from them until a
    /// phone makes it.
    CreationNeedsAPhone,
    /// The authorised seconds are fewer than the service accepts.
    SecondsBelowMinimum { seconds: u32 },
    /// The call would be made with a synthetic offer, and the origin is not plainly this machine's.
    OfferNeedsAPhone { origin: String },
    /// The host read no quote from the service.
    NoQuote { why: String },
}

/// How the settled balance fell short of what a call of this kind must settle.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Settled {
    /// The balance after is more than the balance before.
    Rose { before: u64, after: u64 },
    /// The account was charged less than the provider's minimum at the quoted rate.
    BelowMinimum { charged: u64, minimum: u64 },
    /// The account was charged more than the call's hold.
    AboveCeiling { charged: u64, ceiling: u64 },
    /// The call was metered to the end and the charge is not the metered seconds, or the minimum,
    /// at the quoted rate, capped at the hold.
    OffTheRate { charged: u64, expected: u64 },
    /// The service answered the close with the metering it last saw, not a final one, so the exact
    /// charge cannot be shown.
    NotFinal { usage_seconds: u64 },
}

/// What a call must show once it has been made.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Assertion {
    /// The host's answer is not a running call.
    NoCall,
    /// The hold is not the whole authorised duration at the quoted rate.
    HoldCeiling { held: String, expected: u64 },
    /// The call runs under a version of the rate other than the quote's.
    RateVersion { answered: String, quoted: String },
    /// The service gave no answer to the close, because it refused it or did not answer in time.
    /// The call may still be open and metering.
    CloseNotConfirmed,
    /// The balance after the call was not given, or is not a number.
    NoBalanceAfter,
    /// The file that holds the balance after the call was written before the call was stopped, so
    /// it is not the balance after this call.
    BalanceAfterBeforeTheStop,
    /// The settled balance is not what the call must leave.
    Settled(Settled),
}

/// Why a live leg ended other than as it should.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Failure {
    /// Found before anything was created.
    Control(Control),
    /// The start was stopped on this machine, before the service saw it.
    Blocked(String),
    /// The service refused the start. A refusal is an answer, whatever its reason: it says what the
    /// service decided, and nothing about what a call would cost.
    Refused(String),
    /// The host or the connection answered the start with an error, by its code. The service
    /// decided nothing, and the error says nothing of what it would have decided.
    Client { code: ErrorCode, said: String },
    /// The start's outcome is not known: the service may have created and held a call.
    Unknown(String),
    /// The service refused the start because the rate it would run under is not the one this run
    /// accepted, and answered with the rate as it is now. The request created no new call; an
    /// answer that names an existing call describes that call, whose own hold stands.
    RateMoved { rate: VoiceRate },
    /// The start answered something other than a running call.
    Start(String),
    /// The call was started and the host's stop of it ended in an error.
    StopFailed(String),
    /// The call ran and did not show what it must.
    Call(Assertion),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Control(control) => write!(
                formatter,
                "a control failed on this machine, before anything was created: {control:?}"
            ),
            Self::Blocked(why) => write!(
                formatter,
                "the start was stopped on this machine and never sent: {why}"
            ),
            Self::Refused(why) => write!(formatter, "the service refused the start: {why}"),
            Self::Client { code, said } => write!(
                formatter,
                "the start ended in a client error ({code:?}), not in an answer of the service: {said}"
            ),
            Self::Unknown(why) => write!(
                formatter,
                "the outcome of the start is not known, and the service may have created and held a \
                 call: check the account before anything else: {why}"
            ),
            Self::RateMoved { rate } => write!(
                formatter,
                "the service refused the start and the request created no new call: the rate it \
                 would run under is no longer the one this run accepted, and is now {rate:?}"
            ),
            Self::Start(why) => write!(formatter, "the call did not run: {why}"),
            Self::StopFailed(why) => write!(
                formatter,
                "the call did not stop, and {CALL_MAY_BE_OPEN}: {why}"
            ),
            Self::Call(Assertion::CloseNotConfirmed) => write!(
                formatter,
                "the service gave no answer to the close, and {CALL_MAY_BE_OPEN}"
            ),
            Self::Call(assertion) => write!(formatter, "the call did not show: {assertion:?}"),
        }
    }
}

/// A variable the run needs, or the control that says it is missing.
fn given(lookup: Lookup<'_>, name: &'static str) -> Result<String, Control> {
    lookup(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or(Control::NotGiven(name))
}

/// A variable the run needs, as a number.
fn given_number<T: std::str::FromStr>(
    lookup: Lookup<'_>,
    name: &'static str,
) -> Result<T, Control> {
    given(lookup, name)?
        .parse()
        .map_err(|_| Control::NotANumber(name))
}

/// The access token an account's file holds. The file is the only place the token is named: it is
/// never an argument, a variable or a line of output, and the case refuses a file that others can
/// read.
fn token_in(file: &Path) -> Result<String, Control> {
    let metadata = std::fs::metadata(file).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Control::AccountFileMissing
        } else {
            Control::AccountFileNotPrivate
        }
    })?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o777 != 0o600 {
        return Err(Control::AccountFileNotPrivate);
    }
    let token = std::fs::read_to_string(file)
        .map_err(|_| Control::AccountFileNotPrivate)?
        .trim()
        .to_owned();
    if token.is_empty() {
        return Err(Control::AccountFileEmpty);
    }
    Ok(token)
}

/// Whether `origin` is one the host's transport accepts, and names this machine's own loopback
/// interface. The transport's own parser reads it first, so that this control and the transport
/// read one origin the same way. That the host would reach a stand-in there is not shown: a local
/// broker or a reverse proxy answers on a loopback address too.
fn on_this_machine(origin: &str) -> bool {
    if GatewayOrigin::new(origin).is_err() {
        return false;
    }
    let authority = origin
        .split_once("://")
        .map_or(origin, |(_, rest)| rest)
        .split('/')
        .next()
        .unwrap_or("");
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host),
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// What the service quoted for a call started now, as the host read it before any creation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Quote {
    /// The version of the rate table.
    version: String,
    /// Minor units charged for a second of call.
    minor_units_per_second: u64,
    /// The shortest call the service accepts a request for.
    request_minimum_seconds: u32,
    /// The shortest duration the provider bills, whatever the call did.
    billing_minimum_seconds: u32,
    /// The currency the amounts are in, spelled as the service quoted it.
    currency: String,
}

impl Quote {
    /// The figures a start of this run asks the service to hold the call to: the quote's price, its
    /// billing minimum and its currency, as the quote spelled them.
    fn accepted_rate(&self) -> AcceptedRate {
        AcceptedRate {
            minor_units_per_second: self.minor_units_per_second,
            minimum_seconds: self.billing_minimum_seconds,
            currency: self.currency.clone(),
        }
    }
}

impl Quote {
    /// The quote `metadata` makes, when its price is one that can be shown.
    fn of(metadata: &VoiceMetadata) -> Option<Self> {
        Some(Self {
            version: metadata.rate.version.clone(),
            minor_units_per_second: metadata.rate.amount_per_second()?,
            request_minimum_seconds: metadata.minimum_request_seconds,
            billing_minimum_seconds: metadata.rate.minimum_seconds,
            currency: metadata.rate.currency.clone(),
        })
    }
}

impl LiveTerms {
    /// The terms a person gave in the environment, or the first one that is missing or unusable.
    fn from_env() -> Result<Self, Control> {
        Self::from_lookup(&|name| std::env::var(name).ok())
    }

    /// The terms `lookup` gives, or the first one that is missing or unusable. The file the balance
    /// after the call is written to is checked here, before any request: it must be named, and it
    /// must not exist, since a result already in it is not one of this call.
    fn from_lookup(lookup: Lookup<'_>) -> Result<Self, Control> {
        let balance_after_file = PathBuf::from(given(lookup, BALANCE_AFTER_FILE_VARIABLE)?);
        let folder = balance_after_file
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if !std::fs::metadata(folder).is_ok_and(|folder| folder.is_dir()) {
            return Err(Control::BalanceAfterFolderMissing);
        }
        match std::fs::symlink_metadata(&balance_after_file) {
            Ok(_) => return Err(Control::BalanceAfterFileExists),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(Control::BalanceAfterFileUnchecked),
        }
        Ok(Self {
            seconds: given_number(lookup, SECONDS_VARIABLE)?,
            origin: given(lookup, ORIGIN_VARIABLE)?,
            token: token_in(Path::new(&given(lookup, ACCOUNT_FILE_VARIABLE)?))?,
            rate_version: given(lookup, RATE_VERSION_VARIABLE)?,
            max_units: given_number(lookup, MAX_UNITS_VARIABLE)?,
            balance_before: given_number(lookup, BALANCE_BEFORE_VARIABLE)?,
            balance_after_file,
            from_environment: true,
        })
    }

    /// The controls that need nothing from the service.
    fn local_controls(&self) -> Result<(), Control> {
        // A service the environment names may be a real one, and the call this case makes would
        // carry an offer that no connection stands behind. Nothing is created from such terms until
        // a phone makes the call.
        if self.from_environment {
            return Err(Control::CreationNeedsAPhone);
        }
        if self.seconds < LIVE_MINIMUM_SECONDS {
            return Err(Control::SecondsBelowMinimum {
                seconds: self.seconds,
            });
        }
        // The call is made here, with an offer that is not a real connection's. An origin that is
        // not plainly this machine's is refused. An origin that is plainly local can still be a
        // broker that forwards to a service, so this is a second line and not the first.
        if !on_this_machine(&self.origin) {
            return Err(Control::OfferNeedsAPhone {
                origin: self.origin.clone(),
            });
        }
        Ok(())
    }
}

/// What the live case's host saw its managed service do: the managed service the daemon builds from
/// its configuration document, which this stands in front of so that the answers of a start and a
/// close can be read. Every start passes it, whoever made the call and whoever prepared it, and it
/// holds the run's limits itself: a start goes on only if it asks for seconds within the run's
/// limits, names the approved rate version and asks for no reasoning budget, and finds, when the
/// rate is read again right before it, the rate table, the price, the billing minimum and the
/// currency that the last read through this service showed, the approved version, and the whole
/// duration at that price within the most the run allows. The limits are the run's, not a start's:
/// one start goes on in a run, and every later one is stopped, so that the run's units are held and
/// spent once. The interval between that read and the broker's creation is the service's to close:
/// the start it sends on carries the figures of the read it was checked against, which a later read
/// made while the check waited does not change.
struct Observing {
    /// The service the daemon itself would have built.
    inner: Arc<dyn VoiceProviderService>,
    /// The most seconds a start may ask for.
    most_seconds: u32,
    /// The version of the rate a start must name.
    rate_version: String,
    /// The most the hold of a call may be, in minor units.
    max_units: u64,
    /// The rate the last read of the terms through this service showed. No start goes on before
    /// one, and a read that shows no rate that can be shown takes it away.
    read: Mutex<Option<Quote>>,
    seen: Mutex<Observed>,
}

/// What an [`Observing`] service saw.
#[derive(Default)]
struct Observed {
    /// The seconds each start sent on asked for.
    requested: Vec<u32>,
    /// What each start sent on was answered with.
    starts: Vec<VoiceStart>,
    /// Why a start was stopped here, for each one.
    blocked: Vec<String>,
    /// What each close was answered with.
    closures: Vec<VoiceClosure>,
}

impl std::fmt::Debug for Observing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Observing").finish_non_exhaustive()
    }
}

impl Observing {
    fn new(inner: Arc<dyn VoiceProviderService>, terms: &LiveTerms) -> Self {
        Self {
            inner,
            most_seconds: terms.seconds,
            rate_version: terms.rate_version.clone(),
            max_units: terms.max_units,
            read: Mutex::new(None),
            seen: Mutex::new(Observed::default()),
        }
    }

    /// The rate the last read of the terms through this service showed.
    fn quote(&self) -> Option<Quote> {
        self.read.lock().expect("the rate read").clone()
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Observed> {
        self.seen.lock().expect("what the service was seen to do")
    }

    /// Why a start may not be sent on, when it may not.
    fn stops(&self, request: &VoiceSessionRequest) -> Option<String> {
        if request.duration_seconds < LIVE_MINIMUM_SECONDS {
            return Some(format!(
                "{} seconds are fewer than the service accepts",
                request.duration_seconds
            ));
        }
        if request.duration_seconds > self.most_seconds {
            return Some(format!(
                "{} seconds are more than this run may ask for",
                request.duration_seconds
            ));
        }
        if request.expected_rate_version.as_deref() != Some(self.rate_version.as_str()) {
            return Some("the start names a rate version this run did not approve".to_owned());
        }
        // A reasoning budget is held beside the call's own hold, and this run's limit on units counts
        // the call alone: a start that carries a budget could hold more than the run may spend. This
        // case asks for none, so a start that carries one is not its own.
        if request
            .reasoning_budget_minor
            .is_some_and(|minor| minor > 0)
        {
            return Some(
                "the start asks for a reasoning budget, a second reservation that this run \
                 does not count"
                    .to_owned(),
            );
        }
        None
    }

    /// Takes the run's one start for a start that is about to go on, or says why it may not have
    /// it. The look and the taking are one step under one lock: two starts that are in the rate's
    /// read together cannot both pass.
    fn takes_the_runs_start(&self, seconds: u32) -> Option<String> {
        let mut seen = self.seen();
        if seen.requested.is_empty() {
            seen.requested.push(seconds);
            return None;
        }
        Some(
            "a start was already sent on in this run, and the run's limits hold for the whole \
             run, which allows one start"
                .to_owned(),
        )
    }

    /// The quote a start runs under, when the rate it would run under is the one the last read
    /// showed and is within the run's limits; otherwise why it may not be sent on. The rate is read
    /// again here, and only the service's own answer to that read counts: the version alone does
    /// not bind the price. The quote returned is the one the answer was compared with. The stored
    /// read can be replaced while the answer is awaited, so the start is sent under this quote and
    /// never under what is stored by then.
    async fn checks_the_rate(&self, request: &VoiceSessionRequest) -> Result<Quote, String> {
        let Some(read) = self.quote() else {
            return Err("no rate was read through this service before the start".to_owned());
        };
        let now = match self.inner.terms().await {
            Ok(VoiceProviderTerms::Managed(metadata)) => metadata.rate,
            Ok(_) => return Err("the service publishes no terms now".to_owned()),
            Err(error) => {
                return Err(format!(
                    "the rate could not be read again before the start: {error:?}"
                ));
            }
        };
        let Some(price) = now.amount_per_second() else {
            return Err("the rate read again is not one that can be shown".to_owned());
        };
        if now.version != read.version {
            return Err(format!(
                "the rate table moved after it was read: it was version {} and is now version {}",
                read.version, now.version
            ));
        }
        if now.version != self.rate_version {
            return Err(format!(
                "the service quotes version {} and this run approved version {}",
                now.version, self.rate_version
            ));
        }
        let units = u64::from(request.duration_seconds).checked_mul(price);
        if units.is_none_or(|units| units > self.max_units) {
            return Err(format!(
                "{} seconds at the {price} per second now quoted are more than the {} units this \
                 run may spend",
                request.duration_seconds, self.max_units
            ));
        }
        if price != read.minor_units_per_second {
            return Err(format!(
                "the price moved under version {} after it was read: it was {} per second and is \
                 now {price}",
                read.version, read.minor_units_per_second
            ));
        }
        if now.minimum_seconds != read.billing_minimum_seconds {
            return Err(format!(
                "the minimum moved under version {} after it was read: it was {} seconds and is \
                 now {} seconds",
                read.version, read.billing_minimum_seconds, now.minimum_seconds
            ));
        }
        if now.currency != read.currency {
            return Err(format!(
                "the currency moved under version {} after it was read: it was {} and is now {}",
                read.version, read.currency, now.currency
            ));
        }
        Ok(read)
    }
}

impl VoiceProviderService for Observing {
    fn terms(&self) -> ServiceFuture<'_, VoiceProviderTerms> {
        Box::pin(async move {
            let answer = self.inner.terms().await;
            *self.read.lock().expect("the rate read") = match &answer {
                Ok(VoiceProviderTerms::Managed(metadata)) => Quote::of(metadata),
                _ => None,
            };
            answer
        })
    }

    fn account_bound(&self) -> bool {
        self.inner.account_bound()
    }

    fn begin<'a>(&'a self, request: &'a VoiceSessionRequest) -> ServiceFuture<'a, StartAttempt> {
        self.inner.begin(request)
    }

    fn abandon<'a>(&'a self, attempt: StartAttempt) -> ServiceFuture<'a, ()> {
        self.inner.abandon(attempt)
    }

    fn dispatch<'a>(
        &'a self,
        attempt: StartAttempt,
        request: &'a VoiceSessionRequest,
    ) -> ServiceFuture<'a, VoiceStart> {
        Box::pin(async move {
            let checked = match self.stops(request) {
                Some(why) => Err(why),
                None => self.checks_the_rate(request).await,
            };
            let checked = checked.and_then(|quote| {
                match self.takes_the_runs_start(request.duration_seconds) {
                    Some(why) => Err(why),
                    None => Ok(quote),
                }
            });
            let quote = match checked {
                Ok(quote) => quote,
                Err(why) => {
                    self.seen().blocked.push(why.clone());
                    return Ok(VoiceStart::Refused(Box::new(VoiceRefusal {
                        reason: VoiceRefusalReason::InvalidRequest,
                        message: why,
                        alternatives: Vec::new(),
                        attempt_id: None,
                        call_id: None,
                    })));
                }
            };
            // The service is asked to hold the call to the figures of the quote the guard checked
            // the start against, not to those of the stored read: a read made while the guard waited
            // for the service's answer may have replaced it, and the start would then be bound to a
            // quote nothing checked. The guard is the first line against a rate that moved; the
            // service's own compare is the second, for a rate that moves after the guard's read. Every
            // start that goes on carries these figures: one sent without them would be bound to the
            // rate version alone, which is the start this wrapper exists to stop.
            let accepting = VoiceSessionRequest {
                accepted_rate: Some(quote.accepted_rate()),
                ..request.clone()
            };
            let answer = self.inner.dispatch(attempt, &accepting).await?;
            self.seen().starts.push(answer.clone());
            Ok(answer)
        })
    }

    fn close<'a>(&'a self, call_id: &'a str) -> ServiceFuture<'a, VoiceClosure> {
        Box::pin(async move {
            let closure = self.inner.close(call_id).await?;
            self.seen().closures.push(closure.clone());
            Ok(closure)
        })
    }

    fn call_is_open<'a>(&'a self, call_id: &'a str) -> ServiceFuture<'a, bool> {
        self.inner.call_is_open(call_id)
    }

    fn provider(&self) -> String {
        self.inner.provider()
    }
}

/// Runs one voice mutation over a paired device's connection.
async fn mutate_voice<P: serde::Serialize + ?Sized>(
    session: &kr_client::session::Session,
    environment_id: EnvironmentId,
    method: Method,
    params: &P,
) -> Result<kr_protocol::envelope::ParamsValue, kr_client::error::ClientError> {
    session
        .mutate(
            method,
            ActionTarget::environment(environment_id),
            None,
            &kr_protocol::envelope::ParamsValue::empty(),
            params,
            kr_protocol::scalars::DurationMs::new(120_000),
        )
        .await
        .map(|settled| {
            settled
                .result()
                .cloned()
                .expect("a voice mutation answers with its result")
        })
}

/// What the call showed: the quote it was started under, what the service answered, and what the
/// close was answered with.
struct Evidence {
    quote: Quote,
    /// The seconds the start asked for.
    requested_seconds: u32,
    /// The most the account could be charged: the hold's ceiling.
    ceiling: u64,
    /// What the service answered the host's close with.
    closure: VoiceClosure,
    /// When the host's stop returned: a balance written before it is not this call's.
    stopped_at: SystemTime,
}

impl std::fmt::Debug for Evidence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Evidence")
            .field("quote", &self.quote)
            .field("requested_seconds", &self.requested_seconds)
            .field("ceiling", &self.ceiling)
            .field("metered_seconds", &self.closure.usage_seconds)
            .finish_non_exhaustive()
    }
}

/// Puts the guard in front of the host's voice service and returns it. The host's own sign-in at the
/// service is the token the terms hold: it is not the host owner's own browser sign-in, which this
/// case does not show. The service behind the guard is the one the daemon builds from its
/// document, built the same way and on the daemon's own clock: a start's send limit is set on that
/// clock, so a broker that read another one would read another time.
async fn attach_the_guard(host: &Host, terms: &LiveTerms) -> Result<Arc<Observing>, Failure> {
    let account = host.controller().host_account();
    account
        .keep_for_test(voice_support::grant_for_token(&terms.token))
        .await;
    let gateway = GatewayOrigin::new(&terms.origin).map_err(|error| {
        Failure::Start(format!(
            "the origin is not one a service can be reached at: {error}"
        ))
    })?;
    let transport = Arc::new(ManagedTransport::new(gateway, None, VOICE_DEADLINES));
    let inner = VoiceModule::managed_provider(
        &terms.origin,
        transport,
        account.tokens_for(&terms.origin),
        host.controller().continuous_clock(),
    )
    .map_err(|error| Failure::Start(format!("no service could be built: {error}")))?;
    let observing = Arc::new(Observing::new(inner, terms));
    host.controller()
        .voice()
        .attach_provider(Some(Arc::clone(&observing) as Arc<dyn VoiceProviderService>));
    Ok(observing)
}

/// What the guard and the run's limits stand for in a guarded device run.
struct Guarded {
    observing: Arc<Observing>,
    terms: LiveTerms,
    quote: Quote,
}

/// The balance of the ledger a guarded run's stand-in keeps, and the seconds it meters.
const GUARDED_BALANCE: u64 = 1_000;
const GUARDED_METERED_SECONDS: u64 = 20;

/// Puts the guard in front of the host's service, with the limits of a call of the least length
/// the service accepts at the stand-in's rate, and reads the quote through it, as the phone's own
/// read will.
async fn guard_the_host(host: &Host, stand_in: &StandIn) -> Guarded {
    stand_in.keep_a_ledger(GUARDED_BALANCE, GUARDED_METERED_SECONDS);
    let terms = LiveTerms {
        origin: stand_in.origin().to_owned(),
        token: voice_support::HOST_TOKEN.to_owned(),
        seconds: LIVE_MINIMUM_SECONDS,
        rate_version: "2026-09".to_owned(),
        max_units: u64::from(LIVE_MINIMUM_SECONDS),
        balance_before: GUARDED_BALANCE,
        balance_after_file: PathBuf::new(),
        from_environment: false,
    };
    let observing = attach_the_guard(host, &terms)
        .await
        .unwrap_or_else(|failure| panic!("{failure}"));
    observing
        .terms()
        .await
        .expect("the stand-in publishes its rate");
    let quote = observing
        .quote()
        .expect("the stand-in's rate is one that can be shown");
    Guarded {
        observing,
        terms,
        quote,
    }
}

impl Guarded {
    /// The live case's own verdict on the call the phone made, and what the guard saw: `ok`, or
    /// what the call did not show.
    fn report(&self, stand_in: &StandIn) -> serde_json::Value {
        let seen = self.observing.seen();
        let verdict = match (
            evidence_of(&seen, &self.quote, SystemTime::now()),
            seen.blocked.first(),
        ) {
            // A call that may still be open and metered comes before every other word.
            (
                Err(open @ (Failure::Unknown(_) | Failure::Call(Assertion::CloseNotConfirmed))),
                _,
            ) => open.to_string(),
            (_, Some(why)) => format!("the guard stopped a start: {why}"),
            (Err(failure), None) => failure.to_string(),
            (Ok(evidence), None) => match stand_in.balance() {
                None => "the stand-in kept no ledger".to_owned(),
                Some(after) => assert_the_settlement(&self.terms, &evidence, after).map_or_else(
                    |settled| Failure::Call(Assertion::Settled(settled)).to_string(),
                    |()| "ok".to_owned(),
                ),
            },
        };
        serde_json::json!({
            "verdict": verdict,
            "requested": seen.requested,
            "blocked": seen.blocked,
        })
    }
}

/// Makes the call through the host, from the controls to the stop, and returns what the service
/// was seen to do. Nothing is asserted about the settled balance here.
async fn make_the_call(
    host: &Host,
    owner: &DeviceKeys,
    terms: &LiveTerms,
) -> Result<Evidence, Failure> {
    let observing = attach_the_guard(host, terms).await?;

    let (_device, session) = net_support::paired_device(
        host,
        owner,
        &[ActionRight::SessionView, ActionRight::AgentPrompt],
    )
    .await;
    let environment_id = host.environment_id;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let device_id = host
        .controller()
        .devices()
        .devices()
        .expect("the device directory answers")
        .into_iter()
        .find(|record| {
            let owner = host.owner.as_ref().map(|owner| owner.device_id);
            record.is_paired() && owner != Some(record.device_id)
        })
        .expect("the paired device")
        .device_id;
    mutate_voice(
        &session,
        environment_id,
        Method::VoiceGrant,
        &VoiceGrantParams {
            device_id,
            session_ids: [session_id].into_iter().collect(),
            actions: Nullable::null(),
        },
    )
    .await
    .map_err(|error| Failure::Start(format!("no voice grant: {error:?}")))?;

    // The quote is the host's own read of the service, which creates nothing. The guard kept the
    // rate that read showed, and holds every limit on it itself when a start is made.
    let prepared: VoicePrepareResult = session
        .read(
            Method::VoicePrepare,
            &VoicePrepareParams {
                session_ids: [session_id].into_iter().collect(),
                selected: CanonicalSet::from_iter([]),
            },
        )
        .await
        .map_err(|error| Failure::Start(format!("no preparation: {error:?}")))?;
    let Some(quote) = observing.quote() else {
        return Err(Failure::Control(Control::NoQuote {
            why: prepared.unavailable().unwrap_or_default().to_owned(),
        }));
    };
    eprintln!(
        "live quote: rate version {}, {} per second, request minimum {} s, billing minimum {} s",
        quote.version,
        quote.minor_units_per_second,
        quote.request_minimum_seconds,
        quote.billing_minimum_seconds
    );

    let started = mutate_voice(
        &session,
        environment_id,
        Method::VoiceStart,
        &VoiceStartParams {
            session_ids: [session_id].into_iter().collect(),
            offer_sdp: "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n".to_owned(),
            duration_seconds: terms.seconds,
            reasoning_budget_minor: Nullable::null(),
            prepared: prepared.prepared,
            expected_rate_version: Nullable::some(quote.version.clone()),
        },
    )
    .await;
    if let Some(why) = observing.seen().blocked.first() {
        return Err(Failure::Blocked(why.clone()));
    }
    let outcome = started
        .map_err(|error| start_failure(&error))?
        .to_typed::<kr_protocol::voice::VoiceStartResult>()
        .map_err(|error| Failure::Start(format!("an unreadable start result: {error:?}")))?
        .outcome;
    let call = match outcome {
        VoiceStartOutcome::Started { session } => session,
        VoiceStartOutcome::Unavailable { reason, .. } => return Err(Failure::Refused(reason)),
        VoiceStartOutcome::CreationUnknown { message, .. } => {
            return Err(Failure::Unknown(message));
        }
        VoiceStartOutcome::RateChanged { rate, .. } => return Err(Failure::RateMoved { rate }),
        other => return Err(Failure::Start(format!("{other:?}"))),
    };
    let stopped = mutate_voice(
        &session,
        environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await
    .map_err(|error| Failure::StopFailed(format!("{error:?}")))?
    .to_typed::<VoiceStopResult>()
    .map_err(|error| Failure::StopFailed(format!("an unreadable stop result: {error:?}")))?;
    let stopped_at = SystemTime::now();
    // A close the service refused or did not answer leaves the call possibly open and metering,
    // which is the finding, and a balance read after it would show nothing of the call's charge.
    if !stopped.broker_notified {
        return Err(Failure::Call(Assertion::CloseNotConfirmed));
    }

    let seen = observing.seen();
    evidence_of(&seen, &quote, stopped_at)
}

/// What the guard saw of the last call, as the evidence of it: the start the service answered with
/// a running call, held as the quote said, and the answer to the close. `stopped_at` is when the
/// host's stop returned. A start that was sent on and has no answer, or whose answer says that the
/// provider may hold a call, and a started call with no answer to its close, may have left a call
/// open and metered: each is a failure that says so, and none says that the call did not run.
fn evidence_of(
    seen: &Observed,
    quote: &Quote,
    stopped_at: SystemTime,
) -> Result<Evidence, Failure> {
    if seen.requested.len() > seen.starts.len() {
        return Err(Failure::Unknown(
            "a start was sent on and no answer to it was recorded".to_owned(),
        ));
    }
    if let Some(VoiceStart::CreationUnknown { message, .. }) = seen.starts.last() {
        return Err(Failure::Unknown(message.clone()));
    }
    let (Some(VoiceStart::Started(answer)), Some(requested_seconds)) =
        (seen.starts.last(), seen.requested.last())
    else {
        return Err(Failure::Call(Assertion::NoCall));
    };
    let Some(closure) = seen.closures.last().cloned() else {
        return Err(Failure::Call(Assertion::CloseNotConfirmed));
    };
    Ok(assert_the_answer(answer, *requested_seconds, quote)?.with(
        quote.clone(),
        *requested_seconds,
        closure,
        stopped_at,
    ))
}

/// What a start's error from the host or the connection is. A refusal that the service itself
/// typed is the service's answer; an error whose code says the outcome is unknown is called
/// unknown, since the service may have created and held a call; anything else is a client error,
/// reported by its code, since it says nothing of what the service decided.
fn start_failure(error: &ClientError) -> Failure {
    let said = format!("{error:?}");
    match error {
        ClientError::Refused { .. } => Failure::Refused(said),
        _ if error.code() == ErrorCode::OutcomeUnknown => Failure::Unknown(said),
        _ => Failure::Client {
            code: error.code(),
            said,
        },
    }
}

/// The hold of a call's answer, once it is shown to be what the quote says it must be.
struct Held(u64);

impl Held {
    fn with(
        self,
        quote: Quote,
        requested_seconds: u32,
        closure: VoiceClosure,
        stopped_at: SystemTime,
    ) -> Evidence {
        Evidence {
            quote,
            requested_seconds,
            ceiling: self.0,
            closure,
            stopped_at,
        }
    }
}

/// The assertions of the service's answer to the start: it holds the whole authorised duration at
/// the quoted rate before it answers, and it names the version the quote named.
fn assert_the_answer(
    answer: &VoiceSession,
    requested_seconds: u32,
    quote: &Quote,
) -> Result<Held, Failure> {
    let expected = u64::from(requested_seconds) * quote.minor_units_per_second;
    let held = answer.hold.ceiling.parse::<u64>().ok();
    if held != Some(expected) {
        return Err(Failure::Call(Assertion::HoldCeiling {
            held: answer.hold.ceiling.clone(),
            expected,
        }));
    }
    if answer.rate.version != quote.version {
        return Err(Failure::Call(Assertion::RateVersion {
            answered: answer.rate.version.clone(),
            quoted: quote.version.clone(),
        }));
    }
    Ok(Held(expected))
}

/// The assertions of the settled balance: the account was charged at least the provider's minimum at
/// the quoted rate and at most the hold, the service finalised the call's metering, and the charge
/// is exactly the larger of the metered seconds and that minimum at the quoted rate, capped at the
/// hold. A call stopped at 15 seconds is charged no more than 15 units only if the minimum is 15.
/// A close answered with metering that is not final fails here: without a final figure the exact
/// charge cannot be shown, and a pass on the bounds alone would be a pass without it.
fn assert_the_settlement(
    terms: &LiveTerms,
    evidence: &Evidence,
    after: u64,
) -> Result<(), Settled> {
    let before = terms.balance_before;
    let charged = before
        .checked_sub(after)
        .ok_or(Settled::Rose { before, after })?;
    let rate = evidence.quote.minor_units_per_second;
    let minimum = u64::from(evidence.quote.billing_minimum_seconds) * rate;
    if charged < minimum {
        return Err(Settled::BelowMinimum { charged, minimum });
    }
    if charged > evidence.ceiling {
        return Err(Settled::AboveCeiling {
            charged,
            ceiling: evidence.ceiling,
        });
    }
    let closure = &evidence.closure;
    if closure.usage_provisional {
        return Err(Settled::NotFinal {
            usage_seconds: closure.usage_seconds,
        });
    }
    let billed = closure
        .usage_seconds
        .max(u64::from(evidence.quote.billing_minimum_seconds));
    let expected = (billed * rate).min(evidence.ceiling);
    if charged != expected {
        return Err(Settled::OffTheRate { charged, expected });
    }
    Ok(())
}

/// One live leg: the controls, the call through the host, and the assertions of the call and of the
/// balance that `balance_after` reads once the call is over.
async fn live_leg<After, Read>(terms: &LiveTerms, balance_after: After) -> Result<Evidence, Failure>
where
    After: FnOnce(SystemTime) -> Read,
    Read: Future<Output = Result<u64, Assertion>>,
{
    terms.local_controls().map_err(Failure::Control)?;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_with_document(&owner, &document_naming(&terms.origin)).await;
    let call = make_the_call(&host, &owner, terms).await;
    host.stop().await;
    let evidence = call?;
    let after = balance_after(evidence.stopped_at)
        .await
        .map_err(Failure::Call)?;
    assert_the_settlement(terms, &evidence, after)
        .map_err(|settled| Failure::Call(Assertion::Settled(settled)))?;
    Ok(evidence)
}

/// The balance after the call, which the person reads once it is over and writes to the file the
/// terms name. The file did not exist when the terms were read, so a number in it was written for
/// this call. The wait starts after the call is over and the host is down, and the file is named
/// first, since the run's output shows it only with `--nocapture`.
async fn balance_read_after_the_call(
    file: PathBuf,
    stopped_at: SystemTime,
) -> Result<u64, Assertion> {
    eprintln!(
        "waiting up to {} s for the balance after the call in {}",
        BALANCE_WAIT.as_secs(),
        file.display()
    );
    if !appears(&file, BALANCE_WAIT).await {
        return Err(Assertion::NoBalanceAfter);
    }
    // A file written before the call was stopped cannot hold the balance after it.
    let written = std::fs::metadata(&file)
        .and_then(|file| file.modified())
        .map_err(|_| Assertion::NoBalanceAfter)?;
    if written < stopped_at {
        return Err(Assertion::BalanceAfterBeforeTheStop);
    }
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .ok_or(Assertion::NoBalanceAfter)
}

/// KR-REQ-23.51 and 15.01: a call made through the host under a real account is held, metered and
/// settled as the quote said, and every limit the person named is checked before anything is
/// created.
///
/// The person names the service (`KR_LIVE_VOICE_ORIGIN`), the file that holds the account's access
/// token and has mode 0600 (`KR_LIVE_VOICE_ACCOUNT_FILE`), the seconds the call is authorised for
/// (`KR_LIVE_VOICE_SECONDS`, at least the service's minimum of 60), the version of the rate they
/// approved (`KR_LIVE_VOICE_RATE_VERSION`), the most the hold may be in minor units
/// (`KR_LIVE_VOICE_MAX_UNITS`) and the account's settled balance before the call
/// (`KR_LIVE_VOICE_BALANCE_BEFORE`) and the file the balance after the call is written to
/// (`KR_LIVE_VOICE_BALANCE_AFTER_FILE`, which must not exist when the run starts, so that a number
/// in it was written for this call, and which the person writes whole once the call is over; the
/// run names it only with `--nocapture`). No stand-in is started: the host's own sign-in is the
/// token the file holds, which is not the owner's own browser sign-in, and which this case does
/// not show.
///
/// In this revision a run from the environment stops at a named control, `CreationNeedsAPhone`,
/// before any request: the call would be made by the host's paired device in this process, with an
/// offer that no connection stands behind, and nothing is created from terms that name a service
/// until a phone makes the call. What a pass means here is what the same code shows against a
/// stand-in on this machine, in the reds of this suite.
///
/// The code the case runs, against a stand-in, checks every control that needs nothing from the
/// service first, and then reads the quote through the guard that stands in front of the host's
/// service (the read creates nothing). Every start passes that guard, and it holds the limits
/// itself: right before the start it reads the rate again, and sends the start on only if it asks
/// for seconds within the run's limits, names the approved rate version, carries no reasoning
/// budget above zero, and finds the approved version and the price that the quote showed, with the
/// whole duration at that price within the most allowed. A reasoning budget is a second
/// reservation that the broker holds beside the call's hold; the guard refuses any above zero,
/// and this is its limit until that reservation is counted. The assertions are that the service holds exactly the authorised seconds at the
/// quoted rate before it answers, that the answer names the quote's rate version, that the service
/// confirmed the host's close with final metering, and that the balance fell by at least the
/// provider's minimum at the quoted rate and at most the hold, and by exactly the larger of the
/// seconds metered and that minimum, at the quoted rate, capped at the hold. A refusal of the start
/// fails the case: it says what the service decided, and nothing about the cost of a call.
///
/// It does not show the provider's session and its model, the media, the phone's own stop, the
/// revocation of the call's grant, or the service's confirmation of the close under a real
/// account; those need the phone's call. It does not show a delegation by the model, a real phone,
/// or a shipped default origin. The reds show the controls on the terms, the guards on a start, and
/// the assertions on the hold, the settlement and the close; they do not show the assertion that the
/// answer names the quote's rate version.
///
/// The start carries the figures the run accepted (`acceptedRate`: the quote's price, billing minimum
/// and currency, spelled as it spelled them), and a service that reads them refuses a start whose
/// current price, minimum or currency differs, before it holds anything. So a rate that moves after
/// the guard's last read and the service's compare of the creation ends the leg as
/// `Failure::RateMoved`, and the request creates no new call. A rate that moves after the service
/// compared the creation does not end the leg: that call is held at the accepted figures and runs.
/// Named limits: a service deployed before the member refuses the whole request as malformed
/// (`Failure::Refused("invalid_request")`), and this case never sends the request again without it;
/// the figures are echoed by this case from the quote it read, not shown to a person; and the
/// device harness builds its host's provider without this wrapper, so a call started through the
/// host's own device path binds the version only, and this case shows nothing about that path. This
/// case is not to be run against a real account until the managed service that reads the accepted
/// rate is deployed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "names a managed voice service and an account by variables, and is run by hand"]
async fn a_phone_runs_a_live_call_through_the_managed_voice_service() {
    let terms = LiveTerms::from_env()
        .map_err(Failure::Control)
        .unwrap_or_else(|failure| panic!("{failure}"));
    let after = terms.balance_after_file.clone();
    let evidence = live_leg(&terms, |stopped| {
        balance_read_after_the_call(after, stopped)
    })
    .await
    .unwrap_or_else(|failure| panic!("{failure}"));
    eprintln!(
        "live call at {}: {} s asked for, hold {} units, closure {} s metered, {}",
        terms.origin,
        evidence.requested_seconds,
        evidence.ceiling,
        evidence.closure.usage_seconds,
        if evidence.closure.usage_provisional {
            "provisional"
        } else {
            "final"
        }
    );
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use kr_protocol::ids::ActionId;

    use super::*;

    fn conditions() -> record::Conditions {
        record::Conditions::supplied(4, 8192, Some(0.0))
    }

    /// The phone's result becomes one section: the figure with both boundaries it lies between,
    /// labelled an estimate, with the machine's conditions and no verdict on the value.
    #[test]
    fn a_figure_in_the_phones_result_becomes_a_section_with_its_boundaries() {
        let result = "run=r\ncheck=the first audio played out ok=1 detail=figure first_audio_ms=843; \
                      from the entry of the start to the receipt of the news\ndone=1\n";
        let lines = figure_section("android", result, &conditions());
        let text = lines.join("\n");

        assert!(MEASUREMENT.starts_with("KR-PERF-010 "), "{MEASUREMENT}");
        assert!(MEASUREMENT.ends_with("(stand-in figure)"), "{MEASUREMENT}");
        for key in [
            "build",
            "host",
            "processors",
            "memory",
            "load average",
            "stolen share",
        ] {
            assert!(
                lines.iter().any(|line| line.trim_start().starts_with(key)),
                "the condition {key} is kept: {text}"
            );
        }
        assert!(text.contains("843 ms, an estimate"), "{text}");
        assert!(text.contains("the entry of the call's start"), "{text}");
        assert!(text.contains("receipt of the news"), "{text}");
        assert!(text.contains("recorded, not asserted"), "{text}");
        assert!(text.contains("latency unavailable"), "{text}");
    }

    /// A phone that could not measure leaves a section that says so, and no figure.
    #[test]
    fn a_phone_that_measured_no_figure_leaves_a_section_that_says_so() {
        let result = "check=the first audio played out ok=2 detail=native code told of no audio \
                      played out\n";
        let text = figure_section("ios", result, &conditions()).join("\n");

        assert!(
            text.contains("not measured: native code told of no audio played out"),
            "{text}"
        );
        assert!(!text.contains(" ms, an estimate"), "{text}");
        assert!(
            figure_section("ios", "", &conditions())
                .join("\n")
                .contains("the phone's result holds no figure")
        );
    }

    /// The terms of a leg against `stand_in`, which holds a call at the rate it quotes.
    fn terms_for(stand_in: &StandIn) -> LiveTerms {
        LiveTerms {
            origin: stand_in.origin().to_owned(),
            token: voice_support::HOST_TOKEN.to_owned(),
            seconds: 60,
            rate_version: "2026-09".to_owned(),
            max_units: 60,
            balance_before: 1_000,
            balance_after_file: PathBuf::from("balance-after"),
            from_environment: false,
        }
    }

    /// A leg whose balance after the call is the stand-in's ledger, or the balance before where
    /// the stand-in keeps none and so settles nothing.
    async fn leg(terms: &LiveTerms, stand_in: &StandIn) -> Result<Evidence, Failure> {
        live_leg(terms, |_| async {
            Ok(stand_in.balance().unwrap_or(terms.balance_before))
        })
        .await
    }

    /// The environment of a run: every term, naming `origin`, and a private account file and a
    /// balance file that does not exist in `directory`.
    fn environment(directory: &Path, origin: &str) -> HashMap<&'static str, String> {
        let account = directory.join("account");
        write_private(&account, "an-access-token\n");
        HashMap::from([
            (ORIGIN_VARIABLE, origin.to_owned()),
            (ACCOUNT_FILE_VARIABLE, account.display().to_string()),
            (SECONDS_VARIABLE, "60".to_owned()),
            (RATE_VERSION_VARIABLE, "2026-09".to_owned()),
            (MAX_UNITS_VARIABLE, "60".to_owned()),
            (BALANCE_BEFORE_VARIABLE, "1000".to_owned()),
            (
                BALANCE_AFTER_FILE_VARIABLE,
                directory.join("after").display().to_string(),
            ),
        ])
    }

    /// The terms `variables` give.
    fn terms_from(variables: &HashMap<&'static str, String>) -> Result<LiveTerms, Control> {
        LiveTerms::from_lookup(&|name| variables.get(name).cloned())
    }

    /// One HTTP POST to the stand-in with the host's token, and the whole answer.
    async fn post(origin: &str, path: &str, body: &str) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let address = origin.strip_prefix("http://").expect("an http origin");
        let mut stream = tokio::net::TcpStream::connect(address)
            .await
            .expect("the stand-in answers");
        let request = format!(
            "POST {path} HTTP/1.1\r\nhost: {address}\r\nauthorization: Bearer {}\r\n\
             content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            voice_support::HOST_TOKEN,
            body.len()
        );
        stream
            .write_all(request.as_bytes())
            .await
            .expect("the request is written");
        let mut answer = String::new();
        stream
            .read_to_string(&mut answer)
            .await
            .expect("the answer is read");
        answer
    }

    /// The control of the live leg: against a stand-in that holds, meters and settles as the quote
    /// says, a leg within its terms makes one call and every assertion of it holds. The quote's
    /// request minimum, billing minimum and rate are what the leg records.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_live_leg_within_its_terms_is_held_and_settled_as_the_quote_said() {
        let stand_in = StandIn::start().await;
        // Twenty seconds are metered, more than the fifteen the provider bills at least, so the
        // charge is the metered seconds and not the minimum.
        stand_in.keep_a_ledger(1_000, 20);
        let terms = terms_for(&stand_in);

        let evidence = leg(&terms, &stand_in)
            .await
            .unwrap_or_else(|failure| panic!("{failure}"));

        assert_eq!(
            evidence.quote,
            Quote {
                version: "2026-09".to_owned(),
                minor_units_per_second: 1,
                request_minimum_seconds: 60,
                billing_minimum_seconds: 15,
                currency: "usd".to_owned(),
            }
        );
        assert_eq!(evidence.requested_seconds, 60);
        assert_eq!(evidence.ceiling, 60);
        assert_eq!(evidence.closure.usage_seconds, 20);
        assert!(
            !evidence.closure.usage_provisional,
            "the close was answered with final metering"
        );
        assert_eq!(stand_in.balance(), Some(980));
        assert_eq!(stand_in.count("/api/voice/sessions"), 1);
    }

    /// Red 1: a service that refuses the start for the account's allowance fails the leg on the
    /// refusal, after every control passed and the quote was read: the refusal path is reached,
    /// and it is the service's answer, not a local control.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_the_service_refuses_for_the_allowance_fails_the_leg_on_the_refusal() {
        let stand_in = StandIn::start().await;
        stand_in.refuse_creations_for("account_allowance");
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in)
            .await
            .expect_err("the start is refused");

        let Failure::Refused(why) = &failure else {
            panic!("the service's refusal ends the leg: {failure}");
        };
        assert!(why.contains("account_allowance"), "{why}");
        assert!(
            stand_in.count("/api/voice/metadata") >= 1,
            "the quote was read"
        );
        assert_eq!(
            stand_in.count("/api/voice/sessions"),
            1,
            "the start reached the service"
        );
    }

    /// Red 2: a service that answers a call and settles nothing fails the leg on the settled
    /// balance, because the balance does not move: a case that read only the service's answers
    /// could not tell this stand-in from a ledger.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_service_that_answers_a_call_and_settles_nothing_fails_the_leg_on_the_balance() {
        let stand_in = StandIn::start().await;
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("nothing settled");

        assert_eq!(
            failure,
            Failure::Call(Assertion::Settled(Settled::BelowMinimum {
                charged: 0,
                minimum: 15
            }))
        );
        assert_eq!(stand_in.count("/api/voice/sessions"), 1, "a call was made");
    }

    /// Red 3: authorised seconds below the service's minimum fail at the control, on this machine,
    /// before the host starts: the stand-in is never asked anything.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn authorised_seconds_below_the_minimum_fail_at_a_control_before_anything_is_asked() {
        let stand_in = StandIn::start().await;
        let mut terms = terms_for(&stand_in);
        terms.seconds = 30;

        let failure = leg(&terms, &stand_in).await.expect_err("too few seconds");

        assert_eq!(
            failure,
            Failure::Control(Control::SecondsBelowMinimum { seconds: 30 })
        );
        assert!(
            stand_in.seen().is_empty(),
            "nothing was asked of the service"
        );
    }

    /// Red 4: a quote under another rate version than the one approved is read, and the start that
    /// names it is stopped on this machine: no start is sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_quote_under_another_rate_version_is_stopped_before_a_start_is_sent() {
        let stand_in = StandIn::start().await;
        stand_in.quote_rate_version("2026-10");
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("another version");

        let Failure::Blocked(why) = &failure else {
            panic!("the start is stopped here: {failure}");
        };
        assert!(why.contains("did not approve"), "{why}");
        assert!(
            stand_in.count("/api/voice/metadata") >= 1,
            "the quote was read"
        );
        assert_eq!(
            stand_in.count("/api/voice/sessions"),
            0,
            "no start was sent"
        );
    }

    /// Red 5: a quote whose whole authorised duration costs more than the person allows is read, and
    /// the start is stopped on this machine: no start is sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_quote_that_costs_more_than_allowed_is_stopped_before_a_start_is_sent() {
        let stand_in = StandIn::start().await;
        stand_in.quote_minor_units_per_second(2);
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("too dear");

        let Failure::Blocked(why) = &failure else {
            panic!("the start is stopped here: {failure}");
        };
        assert!(why.contains("this run may spend"), "{why}");
        assert_eq!(
            stand_in.count("/api/voice/sessions"),
            0,
            "no start was sent"
        );
    }

    /// Red 6: a service that holds less than the whole authorised duration at the quoted rate fails
    /// the leg on the hold, though the call runs and settles.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_hold_below_the_authorised_duration_at_the_quoted_rate_fails_the_leg() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.hold_only(30);
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("a short hold");

        assert_eq!(
            failure,
            Failure::Call(Assertion::HoldCeiling {
                held: "30".to_owned(),
                expected: 60
            })
        );
    }

    /// Red 7: terms read from the environment create no call from the case until a phone makes it:
    /// the leg stops at a named control, though every term is valid, the account file holds the
    /// token the stand-in accepts and the origin is the stand-in on this machine, which would have
    /// created and held a call. Nothing is asked of the service and nothing is held.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn terms_read_from_the_environment_create_no_call_until_a_phone_makes_it() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        let directory = tempfile::tempdir().expect("a directory");
        let variables = environment(directory.path(), stand_in.origin());
        write_private(
            Path::new(&variables[ACCOUNT_FILE_VARIABLE]),
            voice_support::HOST_TOKEN,
        );
        let terms = terms_from(&variables).expect("terms every variable of which is valid");

        let failure = leg(&terms, &stand_in)
            .await
            .expect_err("no call is created");

        assert_eq!(failure, Failure::Control(Control::CreationNeedsAPhone));
        assert!(
            stand_in.seen().is_empty(),
            "nothing was asked of the service"
        );
        assert_eq!(
            stand_in.count("/api/voice/sessions"),
            0,
            "no call was created"
        );
        assert_eq!(
            stand_in.balance(),
            Some(1_000),
            "nothing was held or settled"
        );
    }

    /// Red 8: the file the balance after the call is written to is named, and does not exist, before
    /// any request; the variable form of that balance is not read.
    #[test]
    fn the_file_for_the_balance_after_the_call_is_required_and_must_not_exist() {
        let directory = tempfile::tempdir().expect("a directory");
        let mut variables = environment(directory.path(), "http://127.0.0.1:8787");

        variables.remove(BALANCE_AFTER_FILE_VARIABLE);
        variables.insert("KR_LIVE_VOICE_BALANCE_AFTER", "980".to_owned());
        assert_eq!(
            terms_from(&variables).expect_err("no file is named"),
            Control::NotGiven(BALANCE_AFTER_FILE_VARIABLE)
        );

        let existing = directory.path().join("existing");
        write_private(&existing, "980");
        variables.insert(BALANCE_AFTER_FILE_VARIABLE, existing.display().to_string());
        assert_eq!(
            terms_from(&variables).expect_err("a result is there already"),
            Control::BalanceAfterFileExists
        );

        let link = directory.path().join("link");
        std::os::unix::fs::symlink(directory.path().join("nowhere"), &link)
            .expect("a link to nothing");
        variables.insert(BALANCE_AFTER_FILE_VARIABLE, link.display().to_string());
        assert_eq!(
            terms_from(&variables).expect_err("a link is a path that exists"),
            Control::BalanceAfterFileExists
        );
    }

    /// Red 9: the terms' own rendering never holds the account's token.
    #[test]
    fn the_terms_do_not_render_the_accounts_token() {
        let directory = tempfile::tempdir().expect("a directory");
        let terms = terms_from(&environment(directory.path(), "http://127.0.0.1:8787"))
            .expect("terms every variable of which is valid");

        let rendered = format!("{terms:?}");

        assert!(rendered.contains("LiveTerms"), "{rendered}");
        assert!(!rendered.contains("an-access-token"), "{rendered}");
    }

    /// Red 10: a service that publishes no quote the host can read fails at a control, before any
    /// start, here because the account's token is not one it accepts.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_service_that_gives_no_quote_fails_at_a_control_before_a_start() {
        let stand_in = StandIn::start().await;
        let mut terms = terms_for(&stand_in);
        terms.token = "a-token-nobody-issued".to_owned();

        let failure = leg(&terms, &stand_in).await.expect_err("no quote");

        assert!(
            matches!(failure, Failure::Control(Control::NoQuote { .. })),
            "{failure}"
        );
        assert_eq!(
            stand_in.count("/api/voice/sessions"),
            0,
            "no start was sent"
        );
    }

    /// Red 11: a price that moves under the approved version between the quote and the start, to
    /// more than the person allows, stops the start on this machine. The service is not asked to
    /// create anything and holds nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_price_that_rises_above_the_ceiling_before_the_start_stops_it_on_this_machine() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.move_the_rate_after_rate_reads(1, "2026-09", 2);
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("the price moved");

        let Failure::Blocked(why) = &failure else {
            panic!("the start is stopped here: {failure}");
        };
        assert!(why.contains("this run may spend"), "{why}");
        assert_eq!(stand_in.count("/api/voice/sessions"), 0, "no creation");
        assert_eq!(stand_in.held(), None, "nothing is held");
        assert_eq!(stand_in.balance(), Some(1_000));
    }

    /// Red 12: a price that moves under the approved version to one the person's ceiling would
    /// still cover is not the price that was read, and stops the start all the same.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_price_that_moves_within_the_ceiling_before_the_start_stops_it_on_this_machine() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.move_the_rate_after_rate_reads(1, "2026-09", 2);
        let mut terms = terms_for(&stand_in);
        terms.max_units = 200;

        let failure = leg(&terms, &stand_in).await.expect_err("the price moved");

        let Failure::Blocked(why) = &failure else {
            panic!("the start is stopped here: {failure}");
        };
        assert!(why.contains("the price moved under version"), "{why}");
        assert_eq!(stand_in.count("/api/voice/sessions"), 0, "no creation");
        assert_eq!(stand_in.held(), None, "nothing is held");
    }

    /// Red 13: a rate table that is replaced between the quote and the start, at the same price,
    /// stops the start on this machine.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_rate_table_replaced_before_the_start_stops_it_on_this_machine() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.move_the_rate_after_rate_reads(1, "2026-10", 1);
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("the table moved");

        let Failure::Blocked(why) = &failure else {
            panic!("the start is stopped here: {failure}");
        };
        assert!(why.contains("the rate table moved"), "{why}");
        assert_eq!(stand_in.count("/api/voice/sessions"), 0, "no creation");
        assert_eq!(stand_in.held(), None, "nothing is held");
    }

    /// Red 14: the stand-in's creation compares the version a request names with the rate it quotes
    /// before it holds anything, as the service does: another version is answered with the quote as
    /// it is and nothing is held, and the version it quotes is created and held.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_stand_ins_creation_refuses_another_rate_version_before_it_holds_anything() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        let create = |version: &'static str| {
            let origin = stand_in.origin().to_owned();
            async move {
                post(
                    &origin,
                    "/api/voice/sessions",
                    &serde_json::json!({
                        "offerSdp": "v=0\r\n",
                        "durationSeconds": 60,
                        "expectedRateVersion": version,
                    })
                    .to_string(),
                )
                .await
            }
        };

        let stale = create("2026-08").await;
        assert!(stale.starts_with("HTTP/1.1 409"), "{stale}");
        assert!(stale.contains("rate_changed"), "{stale}");
        assert!(stale.contains("2026-09"), "the quote as it is: {stale}");
        assert_eq!(stand_in.held(), None, "a refused creation holds nothing");

        let current = create("2026-09").await;
        assert!(current.starts_with("HTTP/1.1 200"), "{current}");
        assert_eq!(stand_in.held(), Some(60), "a creation holds the ceiling");
    }

    /// A complete creation body, as the service's reader needs it: naming `version` and, when
    /// given, accepting `figures`. The stand-in is looser than the service on the host, the offer,
    /// the duration, the reasoning budget and the device, so these cases cover the accepted rate
    /// and the version only.
    fn creation(version: &str, figures: Option<serde_json::Value>) -> serde_json::Value {
        let mut body = serde_json::json!({
            "offerSdp": "v=0\r\n",
            "hostId": "host",
            "durationSeconds": 60,
            "expectedRateVersion": version,
        });
        if let Some(figures) = figures {
            body["acceptedRate"] = figures;
        }
        body
    }

    /// Figures that read, with one member replaced, or removed when `value` is `None`.
    fn figures_with(member: &str, value: Option<serde_json::Value>) -> serde_json::Value {
        let mut figures = serde_json::json!({
            "minorUnitsPerSecond": "1", "minimumSeconds": 15, "currency": "usd"
        });
        match value {
            Some(value) => figures[member] = value,
            None => {
                figures.as_object_mut().expect("an object").remove(member);
            }
        }
        figures
    }

    /// The JSON body of a whole HTTP answer.
    fn body_of(answer: &str) -> serde_json::Value {
        serde_json::from_str(answer.split_once("\r\n\r\n").expect("a body").1).expect("a JSON body")
    }

    /// S1: the stand-in's reader refuses a malformed creation as the service does (400, before the
    /// version is compared and before anything is held): an unknown member, a missing or empty
    /// version, and every malformed accepted rate; the figures at their bounds are read.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_stand_ins_reader_refuses_a_malformed_creation_before_it_holds_anything() {
        use serde_json::json;
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        let mut refused: Vec<(String, serde_json::Value)> = Vec::new();
        let mut unknown = creation("2026-09", None);
        unknown["surprise"] = json!(1);
        refused.push(("an unknown member".to_owned(), unknown));
        let mut missing = creation("2026-09", None);
        missing
            .as_object_mut()
            .expect("an object")
            .remove("expectedRateVersion");
        refused.push(("a missing version".to_owned(), missing));
        refused.push(("an empty version".to_owned(), creation("", None)));
        for (label, value) in [
            ("null", json!(null)),
            ("a string", json!("usd")),
            ("a number", json!(1)),
            ("a list", json!([])),
            ("true", json!(true)),
        ] {
            refused.push((
                format!("{label} as the accepted rate"),
                creation("2026-09", Some(value)),
            ));
        }
        for member in ["minorUnitsPerSecond", "minimumSeconds", "currency"] {
            refused.push((
                format!("no {member}"),
                creation("2026-09", Some(figures_with(member, None))),
            ));
        }
        let mut extra = figures_with("currency", Some(json!("usd")));
        extra["surprise"] = json!(1);
        refused.push((
            "an extra member of the accepted rate".to_owned(),
            creation("2026-09", Some(extra)),
        ));
        for (member, values) in [
            (
                "minorUnitsPerSecond",
                vec![
                    json!(""),
                    json!("01"),
                    json!("-1"),
                    json!("1.5"),
                    json!("1e3"),
                    json!(" 1"),
                    json!(1),
                    json!("9007199254740992"),
                ],
            ),
            (
                "minimumSeconds",
                vec![json!(-1), json!(1.5), json!(1801), json!("15"), json!(null)],
            ),
            (
                "currency",
                vec![json!(""), json!("us"), json!("usdx"), json!(1), json!(null)],
            ),
        ] {
            for value in values {
                refused.push((
                    format!("{member} {value}"),
                    creation("2026-09", Some(figures_with(member, Some(value)))),
                ));
            }
        }
        // The reader comes before the version: a stale version does not turn a malformed request
        // into a rate change.
        refused.push((
            "a stale version and a malformed accepted rate".to_owned(),
            creation("2026-08", Some(json!(null))),
        ));

        for (label, body) in &refused {
            let answer = post(stand_in.origin(), "/api/voice/sessions", &body.to_string()).await;
            assert!(answer.starts_with("HTTP/1.1 400"), "{label}: {answer}");
            assert!(
                answer.contains("INVALID_REQUEST") && answer.contains("invalid_request"),
                "{label}: {answer}"
            );
        }
        assert_eq!(stand_in.held(), None, "a refused creation holds nothing");
        assert_eq!(stand_in.balance(), Some(1_000));

        // Figures at the bounds are read, and then compared: they are not the quote's.
        for figures in [
            figures_with("minorUnitsPerSecond", Some(json!("0"))),
            figures_with("minorUnitsPerSecond", Some(json!("9007199254740991"))),
            figures_with("minimumSeconds", Some(json!(0))),
            figures_with("minimumSeconds", Some(json!(1800))),
            figures_with("currency", Some(json!("USD"))),
        ] {
            let answer = post(
                stand_in.origin(),
                "/api/voice/sessions",
                &creation("2026-09", Some(figures.clone())).to_string(),
            )
            .await;
            assert!(answer.starts_with("HTTP/1.1 409"), "{figures}: {answer}");
        }
        assert_eq!(stand_in.held(), None);
    }

    /// S2: the stand-in's creation compares the accepted figures with the quote after the version,
    /// as the service does: a price, a minimum or a currency that differs is a 409 carrying the
    /// quote as it is, before anything is held; a stale version is answered as a stale version even
    /// when the figures differ too; figures equal to the quote start the call, at a price other
    /// than 1.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_stand_ins_creation_refuses_other_figures_before_it_holds_anything() {
        use serde_json::json;
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.quote_minor_units_per_second(2);
        stand_in.quote_minimum_seconds(30);
        let quote = json!({
            "version": "2026-09", "minorUnitsPerSecond": "2", "minimumSeconds": 30, "currency": "usd"
        });
        let create = |figures: serde_json::Value| {
            let origin = stand_in.origin().to_owned();
            async move {
                post(
                    &origin,
                    "/api/voice/sessions",
                    &creation("2026-09", Some(figures)).to_string(),
                )
                .await
            }
        };

        for (label, figures) in [
            (
                "a lower price",
                json!({"minorUnitsPerSecond": "1", "minimumSeconds": 30, "currency": "usd"}),
            ),
            (
                "a higher price",
                json!({"minorUnitsPerSecond": "3", "minimumSeconds": 30, "currency": "usd"}),
            ),
            (
                "another minimum",
                json!({"minorUnitsPerSecond": "2", "minimumSeconds": 15, "currency": "usd"}),
            ),
            (
                "another currency",
                json!({"minorUnitsPerSecond": "2", "minimumSeconds": 30, "currency": "eur"}),
            ),
            (
                "another spelling",
                json!({"minorUnitsPerSecond": "2", "minimumSeconds": 30, "currency": "USD"}),
            ),
        ] {
            let answer = create(figures).await;
            assert!(answer.starts_with("HTTP/1.1 409"), "{label}: {answer}");
            let error = &body_of(&answer)["error"];
            assert_eq!(error["reason"], "rate_changed", "{label}");
            assert_eq!(error["rate"], quote, "{label}: the quote as it is");
            assert!(
                error["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("figures"),
                "{label}: {error}"
            );
            assert_eq!(
                stand_in.held(),
                None,
                "{label}: a refused creation holds nothing"
            );
            assert_eq!(stand_in.balance(), Some(1_000), "{label}");
        }

        let stale = post(
            stand_in.origin(),
            "/api/voice/sessions",
            &creation(
                "2026-08",
                Some(json!({"minorUnitsPerSecond": "1", "minimumSeconds": 15, "currency": "eur"})),
            )
            .to_string(),
        )
        .await;
        assert!(stale.starts_with("HTTP/1.1 409"), "{stale}");
        assert!(
            !body_of(&stale)["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("figures"),
            "the version is compared first: {stale}"
        );

        let current =
            create(json!({"minorUnitsPerSecond": "2", "minimumSeconds": 30, "currency": "usd"}))
                .await;
        assert!(current.starts_with("HTTP/1.1 200"), "{current}");
        assert_eq!(body_of(&current)["data"]["hold"]["ceiling"], "120");
        assert_eq!(body_of(&current)["data"]["rate"], quote);
        assert_eq!(
            stand_in.held(),
            Some(120),
            "the hold is the duration at the accepted price"
        );
    }

    /// The text of a creation under the stand-in's default quote (a price of 1, a minimum of 15
    /// seconds, `usd`) that accepts the figures with `minimum` and `currency` written as given, so
    /// that a number is spelled as a caller spells it and not as a value renders it. `currency` is
    /// the JSON of the string, with its quotes.
    fn creation_text(minimum: &str, currency: &str) -> String {
        format!(
            r#"{{"offerSdp":"v=0\r\n","hostId":"host","durationSeconds":60,"expectedRateVersion":"2026-09","acceptedRate":{{"minorUnitsPerSecond":"1","minimumSeconds":{minimum},"currency":{currency}}}}}"#
        )
    }

    /// S6: the stand-in reads a minimum as the service does: any JSON number with a whole value from
    /// 0 to 1800, however it is written (`15`, `15.0`, `15e0`, `1.5e1`). One that equals the quote's
    /// starts the call; one that does not is a 409; a number that is not whole or is out of range is
    /// a 400, and nothing is held for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_stand_in_reads_a_minimum_that_is_a_whole_number_however_it_is_written() {
        for spelling in ["15", "15.0", "15e0", "1.5e1", "150e-1", "15E0", "15.000"] {
            let stand_in = StandIn::start().await;
            stand_in.keep_a_ledger(1_000, 20);

            let answer = post(
                stand_in.origin(),
                "/api/voice/sessions",
                &creation_text(spelling, r#""usd""#),
            )
            .await;

            assert!(
                answer.starts_with("HTTP/1.1 200"),
                "{spelling} is the quote's 15 seconds: {answer}"
            );
            assert_eq!(stand_in.held(), Some(60), "{spelling}");
        }

        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        for spelling in ["0", "0.0", "14.0", "1800", "1800.0", "1.8e3", "18e2"] {
            let answer = post(
                stand_in.origin(),
                "/api/voice/sessions",
                &creation_text(spelling, r#""usd""#),
            )
            .await;
            assert!(
                answer.starts_with("HTTP/1.1 409"),
                "{spelling} is a whole minimum other than the quote's: {answer}"
            );
        }
        for spelling in [
            "15.5", "0.5", "1800.5", "1801", "1801.0", "1.801e3", "-1", "-1.0", "1e4", "1e-1",
        ] {
            let answer = post(
                stand_in.origin(),
                "/api/voice/sessions",
                &creation_text(spelling, r#""usd""#),
            )
            .await;
            assert!(
                answer.starts_with("HTTP/1.1 400"),
                "{spelling} is not a whole number from 0 to 1800: {answer}"
            );
        }
        assert_eq!(stand_in.held(), None, "a refused creation holds nothing");
        assert_eq!(stand_in.balance(), Some(1_000));
    }

    /// S7: the stand-in counts a currency's length in UTF-16 code units, as the service does. A
    /// currency of three units is read and then compared (409), whatever its scalar values; one of
    /// two or four units is malformed (400). The escapes are JSON's: `\ud800\udc00` is one scalar
    /// value of two units.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_stand_in_counts_a_currency_in_utf16_code_units_as_the_service_does() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        for (currency, answer_is) in [
            (r#""\ud800\udc00a""#, "HTTP/1.1 409"),
            (r#""a\ud800\udc00""#, "HTTP/1.1 409"),
            (r#""\u00e9a\u20ac""#, "HTTP/1.1 409"),
            (r#""usd""#, "HTTP/1.1 200"),
            (r#""a\ud800\udc00b""#, "HTTP/1.1 400"),
            (r#""\ud83d\ude00\ud83d\ude00""#, "HTTP/1.1 400"),
            (r#""\ud800\udc00""#, "HTTP/1.1 400"),
            (r#""\u00e9a""#, "HTTP/1.1 400"),
        ] {
            let answer = post(
                stand_in.origin(),
                "/api/voice/sessions",
                &creation_text("15", currency),
            )
            .await;
            assert!(
                answer.starts_with(answer_is),
                "{currency} should be answered {answer_is}: {answer}"
            );
            if answer_is.ends_with("409") {
                assert_eq!(body_of(&answer)["error"]["reason"], "rate_changed");
            }
        }
    }

    /// S3: the stand-in accepts a creation without an accepted rate, on the version alone, as the
    /// service does for a client that does not send one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_stand_in_starts_a_creation_that_accepts_no_figures_on_the_version_alone() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);

        let answer = post(
            stand_in.origin(),
            "/api/voice/sessions",
            &creation("2026-09", None).to_string(),
        )
        .await;

        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert_eq!(stand_in.held(), Some(60));
    }

    /// S4: a stand-in that acts as a service which predates the accepted rate refuses a creation
    /// that carries it as a malformed one and holds nothing, and accepts one that does not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_service_that_predates_the_accepted_rate_refuses_the_member_and_holds_nothing() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.act_as_a_broker_without_accepted_rate();

        let with = post(
            stand_in.origin(),
            "/api/voice/sessions",
            &creation(
                "2026-09",
                Some(figures_with("currency", Some(serde_json::json!("usd")))),
            )
            .to_string(),
        )
        .await;
        assert!(with.starts_with("HTTP/1.1 400"), "{with}");
        assert!(with.contains("invalid_request"), "{with}");
        assert_eq!(stand_in.held(), None);

        let without = post(
            stand_in.origin(),
            "/api/voice/sessions",
            &creation("2026-09", None).to_string(),
        )
        .await;
        assert!(without.starts_with("HTTP/1.1 200"), "{without}");
        assert_eq!(stand_in.held(), Some(60));
    }

    /// S5: the stand-in reads its rate once for a creation: a price that the configuration takes
    /// right after the compare does not enlarge the hold, and a call settles at the price and the
    /// minimum it was created under, not at what is quoted when it closes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_stand_in_holds_and_settles_a_call_at_the_rate_it_compared() {
        use serde_json::json;
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 0);
        stand_in.move_the_price_after_the_compare(5);

        let held = post(
            stand_in.origin(),
            "/api/voice/sessions",
            &creation(
                "2026-09",
                Some(figures_with("currency", Some(json!("usd")))),
            )
            .to_string(),
        )
        .await;

        assert!(held.starts_with("HTTP/1.1 200"), "{held}");
        assert_eq!(
            stand_in.held(),
            Some(60),
            "60 seconds at the price that was compared"
        );
        assert_eq!(body_of(&held)["data"]["hold"]["ceiling"], "60");
        let after = post(stand_in.origin(), "/api/voice/metadata", "{}").await;
        assert_eq!(
            body_of(&after)["data"]["rate"]["minorUnitsPerSecond"],
            "5",
            "the configuration did take the new price"
        );

        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 0);
        stand_in.quote_minor_units_per_second(2);
        stand_in.quote_minimum_seconds(30);
        let created = post(
            stand_in.origin(),
            "/api/voice/sessions",
            &creation(
                "2026-09",
                Some(json!({"minorUnitsPerSecond": "2", "minimumSeconds": 30, "currency": "usd"})),
            )
            .to_string(),
        )
        .await;
        assert!(created.starts_with("HTTP/1.1 200"), "{created}");
        assert_eq!(stand_in.held(), Some(120));
        stand_in.quote_minor_units_per_second(3);
        stand_in.quote_minimum_seconds(40);

        let closed = post(stand_in.origin(), "/api/voice/sessions/call-1/close", "{}").await;

        assert!(closed.starts_with("HTTP/1.1 200"), "{closed}");
        assert_eq!(
            stand_in.balance(),
            Some(940),
            "no seconds were metered, so the call is charged its minimum of 30 seconds at 2"
        );
    }

    /// A leg whose creation waits at the stand-in until `change` has run: the start reaches the
    /// service, `change` moves what the service quotes while that request waits, and then the
    /// creation is let go.
    async fn leg_moved_while_the_creation_waits(
        terms: &LiveTerms,
        stand_in: &StandIn,
        change: impl FnOnce(&StandIn),
    ) -> Result<Evidence, Failure> {
        stand_in.hold_creations();
        let (result, ()) = tokio::join!(leg(terms, stand_in), async {
            stand_in.until_requests("/api/voice/sessions", 1).await;
            change(stand_in);
            stand_in.release_creations();
        });
        result
    }

    /// F1: a price that moves under the accepted version while the start waits at the service is
    /// refused by the service for the figures the start carries: the leg ends as a moved rate that
    /// says the new price, and nothing is held, closed or answered by a provider.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_price_that_moves_while_the_creation_waits_is_refused_by_the_service_before_it_holds()
    {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        let answers = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&answers);
        stand_in.answer_offers_with(move |_offer| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { "v=0\r\n".to_owned() }
        });
        let terms = terms_for(&stand_in);

        let failure = leg_moved_while_the_creation_waits(&terms, &stand_in, |service| {
            service.quote_minor_units_per_second(2);
        })
        .await
        .expect_err("the price moved");

        let Failure::RateMoved { rate } = &failure else {
            panic!("the service refuses the start for the moved rate: {failure}");
        };
        assert_eq!(rate.minor_units_per_second.get(), 2);
        assert_eq!(rate.version, "2026-09");
        assert_eq!(stand_in.held(), None, "nothing is held");
        assert_eq!(stand_in.balance(), Some(1_000));
        assert_eq!(stand_in.count("/api/voice/sessions"), 1);
        assert_eq!(stand_in.count("/api/voice/sessions/call-1/close"), 0);
        assert_eq!(
            answers.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no provider answer"
        );
    }

    /// F2: a minimum, or a currency, that moves while the start waits ends the leg the same way,
    /// though neither enlarges the hold: the call would run under figures nobody accepted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_minimum_or_a_currency_that_moves_while_the_creation_waits_is_refused_by_the_service()
    {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        let terms = terms_for(&stand_in);
        let failure = leg_moved_while_the_creation_waits(&terms, &stand_in, |service| {
            service.quote_minimum_seconds(60);
        })
        .await
        .expect_err("the minimum moved");
        let Failure::RateMoved { rate } = &failure else {
            panic!("the service refuses the start for the moved minimum: {failure}");
        };
        assert_eq!(rate.minimum_seconds, 60);
        assert_eq!(stand_in.held(), None, "nothing is held");

        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        let terms = terms_for(&stand_in);
        let failure = leg_moved_while_the_creation_waits(&terms, &stand_in, |service| {
            service.quote_currency("eur");
        })
        .await
        .expect_err("the currency moved");
        let Failure::RateMoved { rate } = &failure else {
            panic!("the service refuses the start for the moved currency: {failure}");
        };
        assert_eq!(rate.currency, "eur");
        assert_eq!(stand_in.held(), None, "nothing is held");
        assert_eq!(stand_in.balance(), Some(1_000));
    }

    /// F3: the creation of a leg within its terms carries the figures the run accepted, beside the
    /// version, as the quote spelled them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_carries_the_figures_the_run_accepted() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        let terms = terms_for(&stand_in);

        leg(&terms, &stand_in)
            .await
            .unwrap_or_else(|failure| panic!("{failure}"));

        let creation = stand_in
            .seen()
            .into_iter()
            .find(|request| request.path == "/api/voice/sessions")
            .expect("a creation");
        assert_eq!(creation.body["expectedRateVersion"], "2026-09");
        assert_eq!(
            creation.body["acceptedRate"],
            serde_json::json!({
                "minorUnitsPerSecond": "1", "minimumSeconds": 15, "currency": "usd"
            })
        );
    }

    /// F4: a service that predates the accepted rate refuses the start as malformed: the leg ends
    /// on that refusal, nothing is held, and the start is not sent again without the figures.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_service_that_predates_the_accepted_rate_ends_the_leg_on_its_refusal_and_is_not_asked_again()
     {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.act_as_a_broker_without_accepted_rate();
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("a refused start");

        assert_eq!(failure, Failure::Refused("invalid_request".to_owned()));
        assert_eq!(stand_in.held(), None, "nothing is held");
        assert_eq!(stand_in.balance(), Some(1_000));
        assert_eq!(
            stand_in.count("/api/voice/sessions"),
            1,
            "the start is not repeated"
        );
    }

    /// G1: a minimum that moves between the quote and the start stops the start on this machine.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_minimum_that_moves_before_the_start_stops_it_on_this_machine() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.move_the_minimum_after_rate_reads(1, 30);
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("the minimum moved");

        let Failure::Blocked(why) = &failure else {
            panic!("the start is stopped here: {failure}");
        };
        assert!(why.contains("the minimum moved"), "{why}");
        assert_eq!(stand_in.count("/api/voice/sessions"), 0, "no creation");
        assert_eq!(stand_in.held(), None, "nothing is held");
    }

    /// G2: a currency that moves between the quote and the start stops the start on this machine.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_currency_that_moves_before_the_start_stops_it_on_this_machine() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.move_the_currency_after_rate_reads(1, "eur");
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in)
            .await
            .expect_err("the currency moved");

        let Failure::Blocked(why) = &failure else {
            panic!("the start is stopped here: {failure}");
        };
        assert!(why.contains("the currency moved"), "{why}");
        assert_eq!(stand_in.count("/api/voice/sessions"), 0, "no creation");
        assert_eq!(stand_in.held(), None, "nothing is held");
    }

    /// Red 15: a close the service refuses fails the leg on the close, at once: the call may still be
    /// open and metering, and no balance is read for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_close_the_service_refuses_fails_the_leg_on_the_close() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.refuse_the_hosts_closes();
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("a refused close");

        assert_eq!(failure, Failure::Call(Assertion::CloseNotConfirmed));
        assert_eq!(
            stand_in.count("/api/voice/sessions/call-1/close"),
            1,
            "the close was sent"
        );
        assert_eq!(stand_in.balance(), Some(1_000), "nothing settled");
    }

    /// Red 16: a close the service does not answer in time fails the leg on the close, as a refused
    /// one does. The stand-in holds the close until the leg has returned, which it does on the host's
    /// own bound for a close, so no pace of this machine can make the service answer first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_close_the_service_does_not_answer_in_time_fails_the_leg_on_the_close() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.hold_closes();
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in)
            .await
            .expect_err("an unanswered close");
        stand_in.release_closes();

        assert_eq!(failure, Failure::Call(Assertion::CloseNotConfirmed));
        assert_eq!(
            stand_in.count("/api/voice/sessions/call-1/close"),
            1,
            "the close was sent"
        );
    }

    /// Red 17: a close answered with metering that is not final fails the leg on that, though the
    /// balance is within the bounds and agrees with the closure: the stand-in answers a provisional
    /// close of 0 seconds metered, which the provider bills at its minimum of 15 seconds, and the
    /// balance fell by those 15. Without a final figure the exact charge is not shown.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_close_answered_with_metering_that_is_not_final_fails_the_leg_on_it() {
        let stand_in = StandIn::start().await;
        let terms = terms_for(&stand_in);

        let failure = live_leg(&terms, |_| async { Ok(985) })
            .await
            .expect_err("metering that is not final");

        assert_eq!(
            failure,
            Failure::Call(Assertion::Settled(Settled::NotFinal { usage_seconds: 0 }))
        );
    }

    /// Red 18: a service that settles the whole hold whatever was metered fails the leg on the exact
    /// charge. The charge of 60 is within the bounds, so only the equality stops it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_service_that_settles_the_whole_hold_fails_the_leg_on_the_exact_charge() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        stand_in.settle_the_whole_hold();
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in)
            .await
            .expect_err("an off-rate charge");

        assert_eq!(
            failure,
            Failure::Call(Assertion::Settled(Settled::OffTheRate {
                charged: 60,
                expected: 20
            }))
        );
    }

    /// Red 19: a balance that rose, and one that fell by more than the hold, each fail the leg on
    /// the balance.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_balance_that_rose_or_fell_by_more_than_the_hold_fails_the_leg() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        let terms = terms_for(&stand_in);

        let rose = live_leg(&terms, |_| async { Ok(1_001) })
            .await
            .expect_err("a rise");
        assert_eq!(
            rose,
            Failure::Call(Assertion::Settled(Settled::Rose {
                before: 1_000,
                after: 1_001
            }))
        );

        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);
        let terms = terms_for(&stand_in);
        let too_much = live_leg(&terms, |_| async { Ok(939) })
            .await
            .expect_err("more than the hold");
        assert_eq!(
            too_much,
            Failure::Call(Assertion::Settled(Settled::AboveCeiling {
                charged: 61,
                ceiling: 60
            }))
        );
    }

    /// Red 20: a start whose answer is lost on the way back is an unknown outcome, said so: the
    /// service may have created and held a call.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_whose_answer_is_lost_is_reported_as_an_unknown_outcome() {
        let stand_in = StandIn::start().await;
        stand_in.lose_creation_answers(true);
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in)
            .await
            .expect_err("an unknown outcome");

        assert!(matches!(failure, Failure::Unknown(_)), "{failure}");
        assert!(failure.to_string().contains("not known"), "{failure}");
        assert_eq!(
            stand_in.count("/api/voice/sessions"),
            1,
            "the creation reached the service"
        );
    }

    /// Red 21: an error of the host or the connection is reported with its code, and not as an
    /// answer of the service; the service's own typed refusal stays a refusal.
    #[test]
    fn a_client_error_is_reported_by_its_code_and_not_as_a_refusal_of_the_service() {
        let failure = start_failure(&ClientError::ConnectionEnded);

        let Failure::Client { code, .. } = &failure else {
            panic!("a client error is not a refusal of the service: {failure}");
        };
        assert_eq!(*code, ErrorCode::ResourceUnavailable);
        assert!(!matches!(failure, Failure::Refused(_)));
    }

    /// A service that is asked nothing a start may depend on: every call is an error.
    #[derive(Debug)]
    struct Unasked;

    impl VoiceProviderService for Unasked {
        fn terms(&self) -> ServiceFuture<'_, VoiceProviderTerms> {
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn account_bound(&self) -> bool {
            true
        }

        fn begin<'a>(&'a self, _: &'a VoiceSessionRequest) -> ServiceFuture<'a, StartAttempt> {
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn abandon<'a>(&'a self, _: StartAttempt) -> ServiceFuture<'a, ()> {
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn dispatch<'a>(
            &'a self,
            _: StartAttempt,
            _: &'a VoiceSessionRequest,
        ) -> ServiceFuture<'a, VoiceStart> {
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn close<'a>(&'a self, _: &'a str) -> ServiceFuture<'a, VoiceClosure> {
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn call_is_open<'a>(&'a self, _: &'a str) -> ServiceFuture<'a, bool> {
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn provider(&self) -> String {
            "unasked".to_owned()
        }
    }

    /// A service that quotes the terms' own rate and counts the starts it is asked for. Every start
    /// it is asked for fails, so a start that reaches it is seen and holds nothing.
    #[derive(Debug, Default)]
    struct Counting {
        starts: std::sync::atomic::AtomicUsize,
    }

    impl Counting {
        fn starts(&self) -> usize {
            self.starts.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl VoiceProviderService for Counting {
        fn terms(&self) -> ServiceFuture<'_, VoiceProviderTerms> {
            Box::pin(async {
                Ok(VoiceProviderTerms::Managed(
                    serde_json::from_value(serde_json::json!({
                        "enabled": true,
                        "model": "gpt-live-1",
                        "disclosure": [],
                        "admissionNote": "",
                        "delegationNote": "",
                        "alternatives": [],
                        "rate": {
                            "version": "2026-09",
                            "minorUnitsPerSecond": "1",
                            "minimumSeconds": 15,
                            "currency": "usd"
                        },
                        "maximumSessionSeconds": 1800,
                        "minimumRequestSeconds": 60,
                        "heartbeatSeconds": 20,
                        "contextBytes": 500
                    }))
                    .expect("metadata that reads"),
                ))
            })
        }

        fn account_bound(&self) -> bool {
            true
        }

        fn begin<'a>(&'a self, _: &'a VoiceSessionRequest) -> ServiceFuture<'a, StartAttempt> {
            Box::pin(async { Ok(StartAttempt::none()) })
        }

        fn abandon<'a>(&'a self, _: StartAttempt) -> ServiceFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn dispatch<'a>(
            &'a self,
            _: StartAttempt,
            _: &'a VoiceSessionRequest,
        ) -> ServiceFuture<'a, VoiceStart> {
            self.starts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn close<'a>(&'a self, _: &'a str) -> ServiceFuture<'a, VoiceClosure> {
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn call_is_open<'a>(&'a self, _: &'a str) -> ServiceFuture<'a, bool> {
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn provider(&self) -> String {
            "counting".to_owned()
        }
    }

    /// A start request for `seconds` that names `version` as the rate it expects.
    fn start_request(seconds: u32, version: &str) -> VoiceSessionRequest {
        VoiceSessionRequest {
            offer_sdp: "v=0\r\n".to_owned(),
            host_id: "host".to_owned(),
            duration_seconds: seconds,
            reasoning_budget_minor: None,
            device_id: None,
            action_id: ActionId::new(kr_ipc::new_uuid()),
            expected_rate_version: Some(version.to_owned()),
            accepted_rate: None,
            send_by: None,
        }
    }

    /// Red 22: a start made before any rate was read through the guard is stopped on this machine,
    /// and the service behind it is not asked to start anything.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_before_any_rate_was_read_is_stopped_on_this_machine() {
        let stand_in = StandIn::start().await;
        let observing = Observing::new(Arc::new(Unasked), &terms_for(&stand_in));
        let request = start_request(60, "2026-09");

        let answer = observing.dispatch(StartAttempt::none(), &request).await;

        assert!(
            matches!(answer, Ok(VoiceStart::Refused(_))),
            "a refusal is an answer: {answer:?}"
        );
        let seen = observing.seen();
        assert_eq!(seen.blocked.len(), 1);
        assert!(
            seen.blocked[0].contains("no rate was read"),
            "{}",
            seen.blocked[0]
        );
        assert!(seen.requested.is_empty(), "no start was sent on");
    }

    /// G3: a start that carries a reasoning budget is stopped on this machine. The guard counts the
    /// call's seconds at the quoted price against the most the run may spend, and a reasoning budget
    /// is held beside that hold, so a start at the limit with any budget would hold more than the run
    /// allows. A start with no budget, or a budget of nothing, is sent on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_with_a_reasoning_budget_is_stopped_on_this_machine() {
        let stand_in = StandIn::start().await;
        // The run's limits hold for the whole run, which allows one start, so each start that is sent
        // on below is a run of its own. The run may spend 60 units and 60 seconds at 1 a second is 60:
        // the start is at the limit.
        for budget in [None, Some(0)] {
            let service = Arc::new(Counting::default());
            let observing = Observing::new(
                Arc::clone(&service) as Arc<dyn VoiceProviderService>,
                &terms_for(&stand_in),
            );
            // The guard's own read of the terms: the service quotes 1 a second under version 2026-09.
            observing.terms().await.expect("the service's terms");
            let mut request = start_request(60, "2026-09");
            request.reasoning_budget_minor = budget;
            let _ = observing.dispatch(StartAttempt::none(), &request).await;
            assert_eq!(
                service.starts(),
                1,
                "a start with the budget {budget:?} is sent on"
            );
            assert!(observing.seen().blocked.is_empty());
        }

        let service = Arc::new(Counting::default());
        let observing = Observing::new(
            Arc::clone(&service) as Arc<dyn VoiceProviderService>,
            &terms_for(&stand_in),
        );
        observing.terms().await.expect("the service's terms");
        for budget in [1, 500, u64::MAX] {
            let mut request = start_request(60, "2026-09");
            request.reasoning_budget_minor = Some(budget);

            let answer = observing.dispatch(StartAttempt::none(), &request).await;

            assert!(
                matches!(answer, Ok(VoiceStart::Refused(_))),
                "a refusal is an answer: {answer:?}"
            );
        }
        let seen = observing.seen();
        assert_eq!(seen.blocked.len(), 3);
        assert!(
            seen.blocked
                .iter()
                .all(|why| why.contains("reasoning budget")),
            "{:?}",
            seen.blocked
        );
        assert_eq!(service.starts(), 0, "no start with a budget was sent on");
        assert!(seen.requested.is_empty(), "no start was taken for the run");
    }

    /// Red 23: the start guard's own bounds. A start for fewer seconds than the service accepts, for
    /// more than the run allows, or naming a rate version the run did not approve is stopped before
    /// the quote is looked at; a start within all three is not stopped by them. The bounds are the
    /// guard's own: a bad duration or version also stops earlier, in the terms' controls and in the
    /// quote's, so only a start made to the guard directly reaches them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_outside_the_runs_seconds_or_rate_version_is_stopped_by_the_guard_itself() {
        let stand_in = StandIn::start().await;
        let observing = Observing::new(Arc::new(Unasked), &terms_for(&stand_in));

        assert_eq!(
            observing.stops(&start_request(60, "2026-09")),
            None,
            "the terms' own start is not stopped by its bounds"
        );
        let short = observing
            .stops(&start_request(59, "2026-09"))
            .unwrap_or_default();
        assert!(
            short.contains("fewer than the service accepts"),
            "{short:?}"
        );
        let long = observing
            .stops(&start_request(61, "2026-09"))
            .unwrap_or_default();
        assert!(long.contains("more than this run may ask for"), "{long:?}");
        let other = observing
            .stops(&start_request(60, "2026-10"))
            .unwrap_or_default();
        assert!(
            other.contains("rate version this run did not approve"),
            "{other:?}"
        );
    }

    /// A service that quotes the rate it was told to and counts the starts that reach it, each of
    /// which it answers with an error: a start the guard let through is a start counted here.
    struct Priced {
        quote: Mutex<(String, u64)>,
        starts: std::sync::atomic::AtomicUsize,
    }

    impl Priced {
        fn quoting(version: &str, minor_units_per_second: u64) -> Arc<Self> {
            Arc::new(Self {
                quote: Mutex::new((version.to_owned(), minor_units_per_second)),
                starts: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        fn starts(&self) -> usize {
            self.starts.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl std::fmt::Debug for Priced {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.debug_struct("Priced").finish_non_exhaustive()
        }
    }

    impl VoiceProviderService for Priced {
        fn terms(&self) -> ServiceFuture<'_, VoiceProviderTerms> {
            let (version, per_second) = self.quote.lock().expect("the quote").clone();
            Box::pin(async move {
                // The answer is not ready at once, so a case can have two starts in the guard's
                // read of the rate together.
                tokio::task::yield_now().await;
                let metadata = serde_json::from_value(serde_json::json!({
                    "enabled": true,
                    "model": "gpt-live-1",
                    "disclosure": [],
                    "admissionNote": "",
                    "delegationNote": "",
                    "alternatives": [],
                    "rate": {
                        "version": version,
                        "minorUnitsPerSecond": per_second.to_string(),
                        "minimumSeconds": 15,
                        "currency": "USD"
                    },
                    "maximumSessionSeconds": 600,
                    "minimumRequestSeconds": 60,
                    "heartbeatSeconds": 15,
                    "contextBytes": 1024
                }))
                .expect("metadata the client reads");
                Ok(VoiceProviderTerms::Managed(metadata))
            })
        }

        fn account_bound(&self) -> bool {
            true
        }

        fn begin<'a>(&'a self, _: &'a VoiceSessionRequest) -> ServiceFuture<'a, StartAttempt> {
            Box::pin(async { Ok(StartAttempt::none()) })
        }

        fn abandon<'a>(&'a self, _: StartAttempt) -> ServiceFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn dispatch<'a>(
            &'a self,
            _: StartAttempt,
            _: &'a VoiceSessionRequest,
        ) -> ServiceFuture<'a, VoiceStart> {
            self.starts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn close<'a>(&'a self, _: &'a str) -> ServiceFuture<'a, VoiceClosure> {
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn call_is_open<'a>(&'a self, _: &'a str) -> ServiceFuture<'a, bool> {
            Box::pin(async { Err(ClientError::ConnectionEnded) })
        }

        fn provider(&self) -> String {
            "priced".to_owned()
        }
    }

    /// The limits of a run against a service nobody started: 60 seconds, version `2026-09`, and 60
    /// minor units at the most.
    fn limits() -> LiveTerms {
        LiveTerms {
            origin: "http://127.0.0.1:1".to_owned(),
            token: String::new(),
            seconds: 60,
            rate_version: "2026-09".to_owned(),
            max_units: 60,
            balance_before: 1_000,
            balance_after_file: PathBuf::from("balance-after"),
            from_environment: false,
        }
    }

    /// Red 26: the units limit is the guard's own. A start that no control of the case looked at is
    /// stopped when its seconds at the price now quoted cost more than the run allows, and the
    /// service behind the guard is not asked; at a price the run allows, the same start is sent on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_costing_more_than_the_runs_limit_is_stopped_by_the_guard_itself() {
        let dear = Priced::quoting("2026-09", 2);
        let observing = Observing::new(
            Arc::clone(&dear) as Arc<dyn VoiceProviderService>,
            &limits(),
        );
        observing.terms().await.expect("the rate is read");

        let answer = observing
            .dispatch(StartAttempt::none(), &start_request(60, "2026-09"))
            .await;

        assert!(
            matches!(answer, Ok(VoiceStart::Refused(_))),
            "a refusal is an answer: {answer:?}"
        );
        let blocked = observing.seen().blocked.clone();
        assert_eq!(blocked.len(), 1, "{blocked:?}");
        assert!(blocked[0].contains("this run may spend"), "{blocked:?}");
        assert_eq!(dear.starts(), 0, "the service was not asked to start");

        let fair = Priced::quoting("2026-09", 1);
        let observing = Observing::new(
            Arc::clone(&fair) as Arc<dyn VoiceProviderService>,
            &limits(),
        );
        observing.terms().await.expect("the rate is read");
        let answer = observing
            .dispatch(StartAttempt::none(), &start_request(60, "2026-09"))
            .await;
        assert!(answer.is_err(), "the start was sent on: {answer:?}");
        assert_eq!(fair.starts(), 1);
        assert!(observing.seen().blocked.is_empty());
    }

    /// Red 27: a start that asks for a reasoning budget is stopped by the guard. The budget is a
    /// second reservation that this run neither counts nor shows, so the guard refuses any above
    /// zero; no budget and a budget of zero are sent on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_with_a_reasoning_budget_is_stopped_by_the_guard_itself() {
        let service = Priced::quoting("2026-09", 1);
        let observing = Observing::new(
            Arc::clone(&service) as Arc<dyn VoiceProviderService>,
            &limits(),
        );
        observing.terms().await.expect("the rate is read");

        let mut asks = start_request(60, "2026-09");
        asks.reasoning_budget_minor = Some(1);
        let answer = observing.dispatch(StartAttempt::none(), &asks).await;

        assert!(
            matches!(answer, Ok(VoiceStart::Refused(_))),
            "a refusal is an answer: {answer:?}"
        );
        let blocked = observing.seen().blocked.clone();
        assert_eq!(blocked.len(), 1, "{blocked:?}");
        assert!(blocked[0].contains("reasoning budget"), "{blocked:?}");
        assert_eq!(service.starts(), 0, "the service was not asked to start");

        // A start that is sent on is the run's only one, so each budget has a guard of its own.
        for budget in [None, Some(0)] {
            let each = Observing::new(
                Arc::clone(&service) as Arc<dyn VoiceProviderService>,
                &limits(),
            );
            each.terms().await.expect("the rate is read");
            let mut asks = start_request(60, "2026-09");
            asks.reasoning_budget_minor = budget;
            let answer = each.dispatch(StartAttempt::none(), &asks).await;
            assert!(answer.is_err(), "{budget:?} is sent on: {answer:?}");
            assert!(each.seen().blocked.is_empty());
        }
        assert_eq!(service.starts(), 2);
        assert_eq!(observing.seen().blocked.len(), 1);
    }

    /// Red 28: the version the run approved is the guard's own. A start that names the approved
    /// version, under a service that now quotes another one, is stopped and not asked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_under_a_rate_version_the_run_did_not_approve_is_stopped_by_the_guard_itself() {
        let service = Priced::quoting("2026-10", 1);
        let observing = Observing::new(
            Arc::clone(&service) as Arc<dyn VoiceProviderService>,
            &limits(),
        );
        observing.terms().await.expect("the rate is read");

        let answer = observing
            .dispatch(StartAttempt::none(), &start_request(60, "2026-09"))
            .await;

        assert!(
            matches!(answer, Ok(VoiceStart::Refused(_))),
            "a refusal is an answer: {answer:?}"
        );
        let blocked = observing.seen().blocked.clone();
        assert_eq!(blocked.len(), 1, "{blocked:?}");
        assert!(
            blocked[0].contains("this run approved version"),
            "{blocked:?}"
        );
        assert_eq!(service.starts(), 0, "the service was not asked to start");
    }

    /// Red 36: the run's limits hold for the whole run, not for each start. After a start was sent
    /// on, the guard stops every later one with the run's own words, whatever its seconds and version,
    /// and the service behind it is asked once. Two starts that are in the guard's read of the rate
    /// together are one start sent on and one stopped, not two sent on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_second_start_in_one_run_is_stopped_by_the_guard_itself() {
        let service = Priced::quoting("2026-09", 1);
        let observing = Observing::new(
            Arc::clone(&service) as Arc<dyn VoiceProviderService>,
            &limits(),
        );
        observing.terms().await.expect("the rate is read");
        let first = observing
            .dispatch(StartAttempt::none(), &start_request(60, "2026-09"))
            .await;
        assert!(first.is_err(), "the first start is sent on: {first:?}");

        let again = observing
            .dispatch(StartAttempt::none(), &start_request(60, "2026-09"))
            .await;

        assert!(
            matches!(again, Ok(VoiceStart::Refused(_))),
            "a refusal is an answer: {again:?}"
        );
        let blocked = observing.seen().blocked.clone();
        assert_eq!(blocked.len(), 1, "{blocked:?}");
        assert!(blocked[0].contains("already sent on"), "{blocked:?}");
        assert_eq!(service.starts(), 1, "the service was asked once");
        assert_eq!(observing.seen().requested, vec![60]);

        let service = Priced::quoting("2026-09", 1);
        let observing = Observing::new(
            Arc::clone(&service) as Arc<dyn VoiceProviderService>,
            &limits(),
        );
        observing.terms().await.expect("the rate is read");
        let asks = start_request(60, "2026-09");
        let (one, other) = tokio::join!(
            observing.dispatch(StartAttempt::none(), &asks),
            observing.dispatch(StartAttempt::none(), &asks),
        );
        assert_eq!(
            [one.is_err(), other.is_err()]
                .iter()
                .filter(|sent| **sent)
                .count(),
            1,
            "one start is sent on and one is stopped: {one:?} and {other:?}"
        );
        assert_eq!(service.starts(), 1, "the service was asked once");
        assert_eq!(observing.seen().blocked.len(), 1);
    }

    /// The figures a start asks the service to hold the call to: the price, the billing minimum and
    /// the currency.
    type Figures = (u64, u32, String);

    fn figures_of(rate: &AcceptedRate) -> Figures {
        (
            rate.minor_units_per_second,
            rate.minimum_seconds,
            rate.currency.clone(),
        )
    }

    /// A [`Priced`] service whose next read of the terms is held until a case lets it go. The held
    /// read answers with what the service quoted when it was asked, whatever it quotes by the time
    /// it is let go. It also keeps the figures that each start it is asked for carries.
    #[derive(Debug)]
    struct Holding {
        service: Arc<Priced>,
        /// Set by a case: the next read of the terms is held.
        holds_the_next_read: std::sync::atomic::AtomicBool,
        /// Told when a read is held.
        entered: tokio::sync::Notify,
        /// Told by a case, to let the held read go.
        release: tokio::sync::Notify,
        sent: Mutex<Vec<Option<Figures>>>,
    }

    impl Holding {
        fn over(service: Arc<Priced>) -> Arc<Self> {
            Arc::new(Self {
                service,
                holds_the_next_read: std::sync::atomic::AtomicBool::new(false),
                entered: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
                sent: Mutex::new(Vec::new()),
            })
        }

        /// The figures of each start the service was asked for.
        fn sent(&self) -> Vec<Option<Figures>> {
            self.sent.lock().expect("the starts sent").clone()
        }
    }

    impl VoiceProviderService for Holding {
        fn terms(&self) -> ServiceFuture<'_, VoiceProviderTerms> {
            // The answer is taken when the read is asked for, and the hold only delays its delivery.
            let asked = self.service.terms();
            let held = self
                .holds_the_next_read
                .swap(false, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                if held {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                asked.await
            })
        }

        fn account_bound(&self) -> bool {
            self.service.account_bound()
        }

        fn begin<'a>(
            &'a self,
            request: &'a VoiceSessionRequest,
        ) -> ServiceFuture<'a, StartAttempt> {
            self.service.begin(request)
        }

        fn abandon<'a>(&'a self, attempt: StartAttempt) -> ServiceFuture<'a, ()> {
            self.service.abandon(attempt)
        }

        fn dispatch<'a>(
            &'a self,
            attempt: StartAttempt,
            request: &'a VoiceSessionRequest,
        ) -> ServiceFuture<'a, VoiceStart> {
            self.sent
                .lock()
                .expect("the starts sent")
                .push(request.accepted_rate.as_ref().map(figures_of));
            self.service.dispatch(attempt, request)
        }

        fn close<'a>(&'a self, call_id: &'a str) -> ServiceFuture<'a, VoiceClosure> {
            self.service.close(call_id)
        }

        fn call_is_open<'a>(&'a self, call_id: &'a str) -> ServiceFuture<'a, bool> {
            self.service.call_is_open(call_id)
        }

        fn provider(&self) -> String {
            self.service.provider()
        }
    }

    /// A read of the terms that replaces the stored quote while a start waits for its own read of
    /// the rate does not change the figures the start carries. The start is sent on with the figures
    /// of the quote the guard checked it against, or it is refused: a 60 second start that goes out
    /// under the replacement's price could hold more than the run's limit of units.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_read_that_replaces_the_quote_while_a_start_waits_does_not_change_its_figures() {
        let service = Priced::quoting("2026-09", 1);
        let holding = Holding::over(Arc::clone(&service));
        let observing = Observing::new(
            Arc::clone(&holding) as Arc<dyn VoiceProviderService>,
            &limits(),
        );
        // The quote the guard holds the start to: 60 seconds at 1 a second are the run's 60 units.
        observing.terms().await.expect("the rate is read");
        let checked = observing
            .quote()
            .expect("the rate is one that can be shown")
            .accepted_rate();
        let checked = figures_of(&checked);
        holding
            .holds_the_next_read
            .store(true, std::sync::atomic::Ordering::SeqCst);

        // The guard's own read of the rate is held. While it waits, another read of the terms finds
        // the service at 2 a second and replaces the stored quote; then the held read is let go with
        // the answer it was given, which still agrees with the quote the guard started from.
        let asks = start_request(60, "2026-09");
        let (answer, ()) = tokio::join!(observing.dispatch(StartAttempt::none(), &asks), async {
            holding.entered.notified().await;
            *service.quote.lock().expect("the quote") = ("2026-09".to_owned(), 2);
            observing.terms().await.expect("the replacing read");
            holding.release.notify_one();
        });

        let stored = observing.quote().expect("the replacing read is stored");
        assert_eq!(
            figures_of(&stored.accepted_rate()),
            (2, 15, "USD".to_owned()),
            "the read made while the start waited is the stored one"
        );
        match holding.sent().as_slice() {
            [] => assert!(
                matches!(answer, Ok(VoiceStart::Refused(_))),
                "a start that was not sent on is refused: {answer:?}"
            ),
            [figures] => assert_eq!(
                figures.as_ref(),
                Some(&checked),
                "the start carries the figures of the quote the guard checked, not the replacement's"
            ),
            more => panic!("the run's one start was sent on {} times", more.len()),
        }
    }

    /// Red 29: the folder of the file for the balance after the call must be there, and the file
    /// must be a thing that can be looked at: a missing folder is refused at once, with its own
    /// control, and not after the whole wait; so is a path below a file, and a file in a folder that
    /// cannot be searched, whose absence is not known.
    #[test]
    fn the_folder_of_the_balance_after_file_must_be_there_and_searchable() {
        let directory = tempfile::tempdir().expect("a directory");
        let mut variables = environment(directory.path(), "http://127.0.0.1:8787");

        variables.insert(
            BALANCE_AFTER_FILE_VARIABLE,
            directory
                .path()
                .join("missing")
                .join("after")
                .display()
                .to_string(),
        );
        assert_eq!(
            terms_from(&variables).expect_err("no folder"),
            Control::BalanceAfterFolderMissing
        );

        let plain = directory.path().join("plain");
        write_private(&plain, "980");
        variables.insert(
            BALANCE_AFTER_FILE_VARIABLE,
            plain.join("after").display().to_string(),
        );
        assert_eq!(
            terms_from(&variables).expect_err("a file is no folder"),
            Control::BalanceAfterFolderMissing
        );

        let locked = directory.path().join("locked");
        std::fs::create_dir(&locked).expect("a folder");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("a folder nobody may search");
        // A user who can search it anyway (the owner of the machine's files) shows nothing here.
        let searchable = std::fs::read_dir(&locked).is_ok();
        variables.insert(
            BALANCE_AFTER_FILE_VARIABLE,
            locked.join("after").display().to_string(),
        );
        let unchecked = terms_from(&variables);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))
            .expect("the folder is put back");
        if !searchable {
            assert_eq!(
                unchecked.expect_err("absence is not known"),
                Control::BalanceAfterFileUnchecked
            );
        }

        variables.insert(
            BALANCE_AFTER_FILE_VARIABLE,
            directory.path().join("after").display().to_string(),
        );
        terms_from(&variables).expect("a folder that is there takes the file");
    }

    /// Red 30: a balance written before the call was stopped is not the balance after it, and a
    /// balance written after the stop is read.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_balance_written_before_the_stop_is_not_the_balance_after_the_call() {
        let directory = tempfile::tempdir().expect("a directory");
        let file = directory.path().join("after");
        write_private(&file, "980");

        let before = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(
            balance_read_after_the_call(file.clone(), before).await,
            Err(Assertion::BalanceAfterBeforeTheStop)
        );
        let after = SystemTime::now() - Duration::from_secs(60);
        assert_eq!(balance_read_after_the_call(file, after).await, Ok(980));
    }

    /// Red 31: every failure after which the call may still be open and metered says to check the
    /// account, the stop that ended in an error and the close that was not confirmed as well as an
    /// outcome that is not known.
    #[test]
    fn a_call_that_may_still_be_open_says_to_check_the_account() {
        for failure in [
            Failure::Unknown("lost".to_owned()),
            Failure::StopFailed("refused".to_owned()),
            Failure::Call(Assertion::CloseNotConfirmed),
        ] {
            assert!(
                failure
                    .to_string()
                    .contains("check the account before anything else"),
                "{failure}"
            );
        }
    }

    /// Red 32: the stand-in refuses a creation that names no rate version, or an empty one, as the
    /// service does, as an invalid request and not as a changed rate, and holds nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_stand_ins_creation_without_a_rate_version_is_invalid_and_holds_nothing() {
        let stand_in = StandIn::start().await;
        stand_in.keep_a_ledger(1_000, 20);

        for body in [
            serde_json::json!({"offerSdp": "v=0\r\n", "durationSeconds": 60}),
            serde_json::json!({
                "offerSdp": "v=0\r\n",
                "durationSeconds": 60,
                "expectedRateVersion": ""
            }),
        ] {
            let answer = post(stand_in.origin(), "/api/voice/sessions", &body.to_string()).await;

            assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
            assert!(answer.contains("INVALID_REQUEST"), "{answer}");
            assert!(!answer.contains("rate_changed"), "{answer}");
            assert_eq!(stand_in.held(), None, "a refused creation holds nothing");
        }
    }

    /// The host judge's verdict on `report`, read as a native-failure run on Android that was run
    /// with `flags`: its exit status and what it printed.
    fn host_judged(report: &serde_json::Value, flags: &[&str]) -> (Option<i32>, String) {
        let directory = tempfile::tempdir().expect("a directory");
        let file = directory.path().join("report.json");
        write_private(&file, &report.to_string());
        let output = std::process::Command::new("python3")
            .arg("-I")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../scripts/lib/voice-call-host-judge.py"),
            )
            .arg(&file)
            .args(["native-failure", "android"])
            .args(flags)
            .output()
            .expect("python3 runs the host judge");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (output.status.code(), said)
    }

    /// Red 33: a run that was guarded passes the host judge only on a report that holds the guard's
    /// verdict, and that verdict is `ok`. A report with no guard object, or a null one, is no
    /// evidence that the guard stood in front of the service, so the judge refuses it on the guard's
    /// own check; a plain run's report passes without one, and a report that holds the guard's
    /// verdict is judged on it whether or not the run was said to be guarded.
    #[test]
    fn a_guarded_run_without_the_guards_verdict_in_its_report_fails_the_host_judge() {
        let report = serde_json::json!({
            "creations": 1,
            "host_closes": 1,
            "control_tokens": ["Bearer t"],
            "control_commands": ["instructions", "close"],
            "token": "t",
        });
        let with = |guard: serde_json::Value| {
            let mut report = report.clone();
            report["guard"] = guard;
            report
        };
        let check = "the guarded call was held and settled as the quote said";
        let ok = serde_json::json!({"verdict": "ok", "requested": [60], "blocked": []});
        let bad = serde_json::json!({
            "verdict": "the guard stopped a start: a stand-in reason",
            "requested": [],
            "blocked": ["a stand-in reason"],
        });

        let (status, said) = host_judged(&with(ok.clone()), &["--guarded"]);
        assert_eq!(status, Some(0), "{said}");
        assert!(said.contains(&format!("{check} ok=1")), "{said}");

        for (what, guarded) in [
            ("no guard object", report.clone()),
            ("a null guard", with(serde_json::Value::Null)),
            (
                "a guard that is not an object",
                with(serde_json::json!("ok")),
            ),
            ("a verdict that is not ok", with(bad.clone())),
        ] {
            let (status, said) = host_judged(&guarded, &["--guarded"]);
            assert_eq!(status, Some(2), "{what}: {said}");
            assert!(said.contains(&format!("{check} ok=0")), "{what}: {said}");
        }

        let (status, said) = host_judged(&report, &[]);
        assert_eq!(status, Some(0), "a plain run needs no guard: {said}");
        assert!(!said.contains(check), "{said}");
        let (status, said) = host_judged(&with(ok), &[]);
        assert_eq!(status, Some(0), "{said}");
        assert!(said.contains(&format!("{check} ok=1")), "{said}");
        let (status, said) = host_judged(&with(bad), &[]);
        assert_eq!(status, Some(2), "{said}");
        assert!(said.contains(&format!("{check} ok=0")), "{said}");
    }

    /// A guard over a service nobody started, holding the quote of the stand-in's rate, for a case
    /// that is told what the guard saw.
    fn guard_that_saw(stand_in: &StandIn) -> Guarded {
        let terms = terms_for(stand_in);
        Guarded {
            observing: Arc::new(Observing::new(Arc::new(Unasked), &terms)),
            terms,
            quote: Quote {
                version: "2026-09".to_owned(),
                minor_units_per_second: 1,
                request_minimum_seconds: 60,
                billing_minimum_seconds: 15,
                currency: "usd".to_owned(),
            },
        }
    }

    /// The call a creation at the stand-in answers with, as the broker reads it.
    async fn running_call(stand_in: &StandIn) -> VoiceSession {
        let answer = post(
            stand_in.origin(),
            "/api/voice/sessions",
            &serde_json::json!({
                "offerSdp": "v=0\r\n",
                "durationSeconds": 60,
                "expectedRateVersion": "2026-09"
            })
            .to_string(),
        )
        .await;
        let body = answer
            .split_once("\r\n\r\n")
            .expect("an answer with a body")
            .1;
        let data =
            serde_json::from_str::<serde_json::Value>(body).expect("a JSON answer")["data"].clone();
        serde_json::from_value(data).expect("a call the broker reads")
    }

    /// The verdict of the guard's report.
    fn verdict_of(guarded: &Guarded, stand_in: &StandIn) -> String {
        guarded.report(stand_in)["verdict"]
            .as_str()
            .expect("a verdict in words")
            .to_owned()
    }

    /// Red 34: a start that was sent on and has no answer, or whose answer says that the provider may
    /// hold a call, may have made one that is open and metered: the guarded run's verdict says to
    /// check the account, and not that the call did not run, and it comes before the words of a start
    /// that the guard stopped. A start that no one sent on, and one the service refused, made none.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_sent_on_that_has_no_answer_may_have_made_a_call_and_says_so() {
        let stand_in = StandIn::start().await;
        let warning = "check the account before anything else";

        let guarded = guard_that_saw(&stand_in);
        guarded.observing.seen().requested.push(60);
        let said = verdict_of(&guarded, &stand_in);
        assert!(said.contains(warning), "{said}");
        assert!(!said.contains("did not run"), "{said}");
        assert!(!said.contains("NoCall"), "{said}");

        guarded
            .observing
            .seen()
            .blocked
            .push("a later start".to_owned());
        let said = verdict_of(&guarded, &stand_in);
        assert!(
            said.contains(warning),
            "a stopped start comes after it: {said}"
        );

        let guarded = guard_that_saw(&stand_in);
        {
            let mut seen = guarded.observing.seen();
            seen.requested.push(60);
            seen.starts.push(VoiceStart::CreationUnknown {
                attempt_id: None,
                message: "the answer was lost".to_owned(),
            });
        }
        let said = verdict_of(&guarded, &stand_in);
        assert!(said.contains(warning), "{said}");
        assert!(said.contains("the answer was lost"), "{said}");

        let guarded = guard_that_saw(&stand_in);
        let said = verdict_of(&guarded, &stand_in);
        assert!(!said.contains(warning), "no start was sent on: {said}");
        guarded.observing.seen().blocked.push("a reason".to_owned());
        let said = verdict_of(&guarded, &stand_in);
        assert!(
            said.contains("the guard stopped a start: a reason"),
            "{said}"
        );
        assert!(!said.contains(warning), "{said}");
    }

    /// Red 35: a call that was started and has no recorded answer to its close may still be open and
    /// metered: the guarded run's verdict is the close that was not confirmed, with its warning, and
    /// not that the call did not run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_started_call_with_no_recorded_close_may_still_be_open_and_says_so() {
        let stand_in = StandIn::start().await;
        let guarded = guard_that_saw(&stand_in);
        let call = running_call(&stand_in).await;
        {
            let mut seen = guarded.observing.seen();
            seen.requested.push(60);
            seen.starts.push(VoiceStart::Started(Box::new(call)));
        }

        let said = verdict_of(&guarded, &stand_in);

        assert!(
            said.contains("check the account before anything else"),
            "{said}"
        );
        assert!(!said.contains("did not run"), "{said}");
        let seen = guarded.observing.seen();
        assert!(matches!(
            evidence_of(&seen, &guarded.quote, SystemTime::now()),
            Err(Failure::Call(Assertion::CloseNotConfirmed))
        ));
    }

    /// Red 37: the guard's service is built the way the daemon's is, on the host's own clock: a
    /// start's send limit is set on the controller's clock, so a broker that reads another clock
    /// reads another time, and sends a creation after the limit. A start whose limit the host's
    /// clock has passed is not sent, though a clock of its own that started later reads less.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_guards_service_reads_a_starts_send_limit_on_the_hosts_own_clock() {
        let stand_in = StandIn::start().await;
        let continuous = kr_transport::clock::ManualClock::new();
        let owner = DeviceKeys::generate().expect("owner keys");
        let host = Host::start_with_document_clocks(
            &owner,
            &document_naming(stand_in.origin()),
            Clocks {
                continuous: Arc::new(continuous.clone()),
                ..Clocks::system()
            },
        )
        .await;
        let guarded = guard_the_host(&host, &stand_in).await;
        // The limit lies half an hour after the host's clock read zero, and the host's clock has
        // read an hour since. A clock that started a moment ago reads well before that limit.
        let limit = kr_transport::clock::ContinuousClock::now(&continuous)
            .checked_add(Duration::from_secs(30 * 60))
            .expect("a limit");
        continuous.advance(Duration::from_secs(60 * 60));
        let mut request = start_request(60, "2026-09");
        request.send_by = Some(limit);

        let answer = guarded
            .observing
            .dispatch(StartAttempt::none(), &request)
            .await;
        host.stop().await;

        assert!(
            answer.is_err(),
            "a start past its limit is not sent: {answer:?}"
        );
        assert_eq!(stand_in.held(), None, "nothing was created");
    }

    /// Red 24: an origin that is not on this machine fails the leg at the named local control, before
    /// the host starts: the call this case makes carries an offer that no connection stands behind.
    /// `voice.example` is a reserved name that cannot resolve, so no run of this red, mutated or not,
    /// reaches a provider.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_origin_off_this_machine_fails_the_leg_at_a_control_before_the_host_starts() {
        let stand_in = StandIn::start().await;
        let mut terms = terms_for(&stand_in);
        terms.origin = "https://voice.example".to_owned();

        let failure = leg(&terms, &stand_in)
            .await
            .expect_err("an origin the offer cannot be given to");

        assert_eq!(
            failure,
            Failure::Control(Control::OfferNeedsAPhone {
                origin: "https://voice.example".to_owned()
            })
        );
        assert!(
            stand_in.seen().is_empty(),
            "nothing was asked of the stand-in"
        );
    }

    /// Red 25: a start whose connection ended after the request was sent is an unknown outcome, said
    /// so, whatever shape the error took: the service may have created and held a call. Red 20 reaches
    /// the same result through the service's typed answer; this is the client error with that code.
    #[test]
    fn a_start_whose_connection_ended_after_it_was_sent_is_reported_as_an_unknown_outcome() {
        let failure = start_failure(&ClientError::SubmissionUncertain {
            action_id: ActionId::new(kr_ipc::new_uuid()),
        });

        assert!(matches!(failure, Failure::Unknown(_)), "{failure}");
        assert!(failure.to_string().contains("not known"), "{failure}");
    }

    /// An account's file that others can read is refused, and the token of one only its owner
    /// reads is the file's text without its newline.
    #[test]
    fn an_account_file_others_can_read_is_refused_and_a_private_one_gives_its_token() {
        let directory = tempfile::tempdir().expect("a directory");
        let file = directory.path().join("account");
        write_private(&file, "an-access-token\n");

        assert_eq!(token_in(&file), Ok("an-access-token".to_owned()));

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640))
            .expect("the mode is set");
        assert_eq!(token_in(&file), Err(Control::AccountFileNotPrivate));

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
            .expect("the mode is set");
        write_private(&file, "\n");
        assert_eq!(token_in(&file), Err(Control::AccountFileEmpty));

        assert_eq!(
            token_in(&directory.path().join("absent")),
            Err(Control::AccountFileMissing)
        );
    }

    /// Only an origin that the host's transport reads, and that names this machine's loopback
    /// interface, is taken as this machine's. The control is a second line: it does not show that
    /// what answers there is a stand-in.
    #[test]
    fn only_an_origin_on_this_machine_takes_the_synthetic_offer() {
        for origin in [
            "http://127.0.0.1:8787",
            "http://localhost:3000",
            "http://[::1]:8080",
        ] {
            assert!(on_this_machine(origin), "{origin}");
        }
        for origin in [
            "https://voice.example",
            "https://127.0.0.1.example",
            "http://127.0.0.1@elsewhere.example",
            "http://127.0.0.1:1@voice.example",
            "http://localhost:3000/",
        ] {
            assert!(!on_this_machine(origin), "{origin}");
        }
    }
}
