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
//! The case that names a live service (`a_phone_runs_a_live_call_through_the_managed_voice_service`)
//! is the one case here that can spend an account's money, and it does so only when a person sets
//! the variables that name the service, the account and the limits (see that case). It checks its
//! limits before it creates anything, and a stand-in run of the same code shows each check and each
//! assertion refusing what it must. No other test here makes a live provider call.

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
use std::time::{Duration, Instant};

use kr_client::services::ServiceFuture;
use kr_client::services::voice::{
    ManagedVoiceService, VoiceClosure, VoiceMetadata, VoiceRefusal, VoiceRefusalReason,
    VoiceSession, VoiceSessionRequest, VoiceStart,
};
use kr_controller::managed_transport::{ManagedTransport, VOICE_DEADLINES};
use kr_controller::service::Clocks;
use kr_controller::voice::VoiceModule;
use kr_crypto::keys::DeviceKeys;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::ids::{EnvironmentId, SessionId};
use kr_protocol::invitation::InviteGrantKind;
use kr_protocol::method::Method;
use kr_protocol::pairing::{NetworkHint, QrPayload};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_protocol::service::GatewayOrigin;
use kr_protocol::voice::{
    VoiceGrantParams, VoicePrepareParams, VoicePrepareResult, VoiceStartOutcome, VoiceStartParams,
    VoiceStopParams,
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
/// marked as the provider's. No test here makes a live provider call or holds a provider key.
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

    write_private(
        &directory.join("ready.json"),
        &serde_json::json!({
            "origin": stand_in.origin(),
            "token": TOKEN,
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
    let report = serde_json::json!({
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
/// The balance after the call, when it is known by then. A running process cannot be handed a
/// variable it was not started with, so the balance read after the call may instead be written to
/// the file this variable names, which the case waits for.
const BALANCE_AFTER_VARIABLE: &str = "KR_LIVE_VOICE_BALANCE_AFTER";
const BALANCE_AFTER_FILE_VARIABLE: &str = "KR_LIVE_VOICE_BALANCE_AFTER_FILE";

/// How long the case waits for the file that holds the balance after the call.
const BALANCE_WAIT: Duration = Duration::from_secs(300);

/// The least a call may be authorised for: the service refuses a request for fewer seconds.
const LIVE_MINIMUM_SECONDS: u32 = 60;

/// What a live run may spend and under which terms. Every value is named by the person who starts
/// the run: there is no default and no shipped setting.
#[derive(Clone, Debug)]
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
}

/// A limit that was not kept, or a term that was not given, found before anything is created. It is
/// local: no request has been made when one of these is returned, so none of them says anything of
/// what the service would have answered.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Control {
    /// A variable that names a term is not set, or is empty.
    NotGiven(&'static str),
    /// A variable that names a number does not hold one.
    NotANumber(&'static str),
    /// The account's file is not a regular file that only its owner can read and write.
    AccountFileNotPrivate,
    /// The account's file holds no token.
    AccountFileEmpty,
    /// The authorised seconds are fewer than the service accepts.
    SecondsBelowMinimum { seconds: u32 },
    /// The call would be made with a synthetic offer, which only a stand-in on this machine takes.
    OfferNeedsAPhone { origin: String },
    /// The host read no quote from the service.
    NoQuote { why: String },
    /// The service quotes a version of the rate that is not the one the person approved.
    RateVersion { quoted: String, approved: String },
    /// The whole authorised duration at the quoted rate is more than the person allows.
    UnitsAboveCeiling { units: Option<u64>, ceiling: u64 },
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
    /// The balance after the call was not given.
    NoBalanceAfter,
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
    /// The start answered something other than a running call, or the call could not be stopped.
    Start(String),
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
            Self::Start(why) => write!(formatter, "the call did not run: {why}"),
            Self::Call(assertion) => write!(formatter, "the call did not show: {assertion:?}"),
        }
    }
}

/// A variable the run needs, or the control that says it is missing.
fn given(name: &'static str) -> Result<String, Control> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or(Control::NotGiven(name))
}

/// A variable the run needs, as a number.
fn given_number<T: std::str::FromStr>(name: &'static str) -> Result<T, Control> {
    given(name)?.parse().map_err(|_| Control::NotANumber(name))
}

/// The access token an account's file holds. The file is the only place the token is named: it is
/// never an argument, a variable or a line of output, and the case refuses a file that others can
/// read.
fn token_in(file: &Path) -> Result<String, Control> {
    let metadata = std::fs::metadata(file).map_err(|_| Control::AccountFileNotPrivate)?;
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

/// Whether `origin` names this machine's own loopback interface.
fn on_this_machine(origin: &str) -> bool {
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
}

impl LiveTerms {
    /// The terms a person gave, or the first one that is missing or unusable.
    fn from_env() -> Result<Self, Control> {
        Ok(Self {
            seconds: given_number(SECONDS_VARIABLE)?,
            origin: given(ORIGIN_VARIABLE)?,
            token: token_in(Path::new(&given(ACCOUNT_FILE_VARIABLE)?))?,
            rate_version: given(RATE_VERSION_VARIABLE)?,
            max_units: given_number(MAX_UNITS_VARIABLE)?,
            balance_before: given_number(BALANCE_BEFORE_VARIABLE)?,
        })
    }

    /// The controls that need nothing from the service.
    fn local_controls(&self) -> Result<(), Control> {
        if self.seconds < LIVE_MINIMUM_SECONDS {
            return Err(Control::SecondsBelowMinimum {
                seconds: self.seconds,
            });
        }
        // This revision makes the call itself, with an offer that is not a real connection's, so it
        // reaches nothing but a stand-in on this machine. A phone's own offer is what a provider
        // answers.
        if !on_this_machine(&self.origin) {
            return Err(Control::OfferNeedsAPhone {
                origin: self.origin.clone(),
            });
        }
        Ok(())
    }

    /// The controls that need the quote, from the host's own read of it. Nothing has been created.
    fn quote_controls(&self, prepared: &VoicePrepareResult) -> Result<Quote, Control> {
        let Some(terms) = prepared.managed.0.as_ref() else {
            return Err(Control::NoQuote {
                why: prepared.managed_unavailable.0.clone().unwrap_or_default(),
            });
        };
        let rate = &terms.rate;
        if rate.version != self.rate_version {
            return Err(Control::RateVersion {
                quoted: rate.version.clone(),
                approved: self.rate_version.clone(),
            });
        }
        let per_second = rate.minor_units_per_second.get();
        let units = u64::from(self.seconds).checked_mul(per_second);
        if units.is_none_or(|units| units > self.max_units) {
            return Err(Control::UnitsAboveCeiling {
                units,
                ceiling: self.max_units,
            });
        }
        Ok(Quote {
            version: rate.version.clone(),
            minor_units_per_second: per_second,
            request_minimum_seconds: terms.minimum_request_seconds,
            billing_minimum_seconds: rate.minimum_seconds,
        })
    }
}

/// What the live case's host saw its managed service do: the managed service the daemon builds from
/// its configuration document, which this stands in front of so that the answers of a start and a
/// close can be read. It sends a start on only when the start asks for what the run allows.
struct Observing {
    /// The service the daemon itself would have built.
    inner: Arc<dyn ManagedVoiceService>,
    /// The most seconds a start may ask for.
    most_seconds: u32,
    /// The version of the rate a start must name.
    rate_version: String,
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
    fn new(inner: Arc<dyn ManagedVoiceService>, terms: &LiveTerms) -> Self {
        Self {
            inner,
            most_seconds: terms.seconds,
            rate_version: terms.rate_version.clone(),
            seen: Mutex::new(Observed::default()),
        }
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
        None
    }
}

impl ManagedVoiceService for Observing {
    fn metadata(&self) -> ServiceFuture<'_, Option<VoiceMetadata>> {
        self.inner.metadata()
    }

    fn start<'a>(&'a self, request: &'a VoiceSessionRequest) -> ServiceFuture<'a, VoiceStart> {
        Box::pin(async move {
            if let Some(why) = self.stops(request) {
                self.seen().blocked.push(why.clone());
                return Ok(VoiceStart::Refused(Box::new(VoiceRefusal {
                    reason: VoiceRefusalReason::InvalidRequest,
                    message: why,
                    alternatives: Vec::new(),
                    attempt_id: None,
                    call_id: None,
                })));
            }
            self.seen().requested.push(request.duration_seconds);
            let answer = self.inner.start(request).await?;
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
    /// What the close was answered with, when the host closed the call.
    closure: Option<VoiceClosure>,
}

impl std::fmt::Debug for Evidence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Evidence")
            .field("quote", &self.quote)
            .field("requested_seconds", &self.requested_seconds)
            .field("ceiling", &self.ceiling)
            .field(
                "metered_seconds",
                &self.closure.as_ref().map(|closure| closure.usage_seconds),
            )
            .finish_non_exhaustive()
    }
}

/// Makes the call through the host, from the controls to the stop, and returns what the service
/// was seen to do. Nothing is asserted about the settled balance here.
async fn make_the_call(
    host: &Host,
    owner: &DeviceKeys,
    clocks: &Clocks,
    terms: &LiveTerms,
) -> Result<Evidence, Failure> {
    // The host's own sign-in at the service: the token the account's file holds. It is not the host
    // owner's own browser sign-in, which this case does not show.
    let account = host.controller().host_account();
    account
        .keep_for_test(voice_support::grant_for_token(&terms.token))
        .await;
    // The service the daemon builds from its document, the same way it builds it.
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
        Arc::clone(&clocks.continuous),
    )
    .map_err(|error| Failure::Start(format!("no service could be built: {error}")))?;
    let observing = Arc::new(Observing::new(inner, terms));
    host.controller()
        .voice()
        .attach_provider(Some(Arc::clone(&observing) as Arc<dyn ManagedVoiceService>));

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

    // The quote is the host's own read of the service, which creates nothing. Every control that
    // needs it is made here, before a start is sent.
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
    let quote = terms.quote_controls(&prepared).map_err(Failure::Control)?;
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
        .map_err(|error| Failure::Refused(format!("{error:?}")))?
        .to_typed::<kr_protocol::voice::VoiceStartResult>()
        .map_err(|error| Failure::Start(format!("an unreadable start result: {error:?}")))?
        .outcome;
    let call = match outcome {
        VoiceStartOutcome::Started { session } => session,
        VoiceStartOutcome::Unavailable { reason, .. } => return Err(Failure::Refused(reason)),
        other => return Err(Failure::Start(format!("{other:?}"))),
    };
    mutate_voice(
        &session,
        environment_id,
        Method::VoiceStop,
        &VoiceStopParams {
            voice_session_id: call.voice_session_id,
        },
    )
    .await
    .map_err(|error| Failure::Start(format!("the call did not stop: {error:?}")))?;

    let seen = observing.seen();
    let (Some(VoiceStart::Started(answer)), Some(requested_seconds)) =
        (seen.starts.last(), seen.requested.last())
    else {
        return Err(Failure::Call(Assertion::NoCall));
    };
    Ok(assert_the_answer(answer, *requested_seconds, &quote)?.with(
        quote.clone(),
        *requested_seconds,
        seen.closures.last().cloned(),
    ))
}

/// The hold of a call's answer, once it is shown to be what the quote says it must be.
struct Held(u64);

impl Held {
    fn with(self, quote: Quote, requested_seconds: u32, closure: Option<VoiceClosure>) -> Evidence {
        Evidence {
            quote,
            requested_seconds,
            ceiling: self.0,
            closure,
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
/// the quoted rate and at most the hold, and, once the service finalised the call's metering,
/// exactly the larger of the metered seconds and that minimum at the quoted rate, capped at the
/// hold. A call stopped at 15 seconds is charged no more than 15 units only if the minimum is 15.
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
    if let Some(closure) = evidence
        .closure
        .as_ref()
        .filter(|closure| !closure.usage_provisional)
    {
        let billed = closure
            .usage_seconds
            .max(u64::from(evidence.quote.billing_minimum_seconds));
        let expected = (billed * rate).min(evidence.ceiling);
        if charged != expected {
            return Err(Settled::OffTheRate { charged, expected });
        }
    }
    Ok(())
}

/// One live leg: the controls, the call through the host, and the assertions of the call and of the
/// balance that `balance_after` reads once the call is over.
async fn live_leg<After, Read>(terms: &LiveTerms, balance_after: After) -> Result<Evidence, Failure>
where
    After: FnOnce() -> Read,
    Read: Future<Output = Option<u64>>,
{
    terms.local_controls().map_err(Failure::Control)?;
    let owner = DeviceKeys::generate().expect("owner keys");
    let clocks = Clocks::system();
    let host =
        Host::start_with_document_clocks(&owner, &document_naming(&terms.origin), clocks.clone())
            .await;
    let call = make_the_call(&host, &owner, &clocks, terms).await;
    host.stop().await;
    let evidence = call?;
    let after = balance_after()
        .await
        .ok_or(Failure::Call(Assertion::NoBalanceAfter))?;
    assert_the_settlement(terms, &evidence, after)
        .map_err(|settled| Failure::Call(Assertion::Settled(settled)))?;
    Ok(evidence)
}

/// The balance after the call, which the person reads once it is over: from the variable if it was
/// known when the case started, or from the file the variable names, which the case waits for.
async fn balance_read_after_the_call() -> Option<u64> {
    if let Ok(after) = given_number::<u64>(BALANCE_AFTER_VARIABLE) {
        return Some(after);
    }
    let file = PathBuf::from(given(BALANCE_AFTER_FILE_VARIABLE).ok()?);
    if !appears(&file, BALANCE_WAIT).await {
        return None;
    }
    std::fs::read_to_string(file).ok()?.trim().parse().ok()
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
/// (`KR_LIVE_VOICE_BALANCE_BEFORE`); the balance after the call is read from
/// `KR_LIVE_VOICE_BALANCE_AFTER`, or from the file `KR_LIVE_VOICE_BALANCE_AFTER_FILE` names. No
/// stand-in is started: the host's own sign-in is the token the file holds, which is not the
/// owner's own browser sign-in, and which this case does not show.
///
/// Every control that needs nothing from the service is checked first, and the quote the host reads
/// (it creates nothing) is checked next: its rate version is the approved one, and the whole
/// authorised duration at its rate is within the most allowed. Only then is a call started. The
/// start is sent on only if it asks for seconds within the run's limits and names the approved rate
/// version. The assertions are that the service holds exactly the authorised seconds at the quoted
/// rate before it answers, that the answer names the quote's rate version, and that the balance
/// fell by at least the provider's minimum at the quoted rate and at most the hold, and, once the
/// service says the metering is final, by exactly the larger of the seconds metered and that
/// minimum, at the quoted rate, capped at the hold. A refusal of the start fails the case: it says
/// what the service decided, and nothing about the cost of a call.
///
/// In this revision the host's paired device makes the call in this process, with an offer that is
/// no connection's, so the case refuses any origin but one on this machine: a provider answers only
/// a phone's own offer. It does not show a delegation by the model, a real phone, or a shipped
/// default origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "names a managed voice service and an account by variables, and is run by hand"]
async fn a_phone_runs_a_live_call_through_the_managed_voice_service() {
    let terms = LiveTerms::from_env()
        .map_err(Failure::Control)
        .unwrap_or_else(|failure| panic!("{failure}"));
    let evidence = live_leg(&terms, balance_read_after_the_call)
        .await
        .unwrap_or_else(|failure| panic!("{failure}"));
    eprintln!(
        "live call: {} s asked for, hold {} units, closure {}",
        evidence.requested_seconds,
        evidence.ceiling,
        evidence
            .closure
            .as_ref()
            .map_or("none".to_owned(), |closure| format!(
                "{} s metered, {}",
                closure.usage_seconds,
                if closure.usage_provisional {
                    "provisional"
                } else {
                    "final"
                }
            ))
    );
}

#[cfg(test)]
mod tests {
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
        }
    }

    /// A leg whose balance after the call is the stand-in's ledger, or the balance before where
    /// the stand-in keeps none and so settles nothing.
    async fn leg(terms: &LiveTerms, stand_in: &StandIn) -> Result<Evidence, Failure> {
        live_leg(terms, || async {
            Some(stand_in.balance().unwrap_or(terms.balance_before))
        })
        .await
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
            }
        );
        assert_eq!(evidence.requested_seconds, 60);
        assert_eq!(evidence.ceiling, 60);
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

    /// Red 4: a quote under another rate version than the one approved fails at the control, after
    /// the quote was read and before a start was sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_quote_under_another_rate_version_fails_at_a_control_before_a_start() {
        let stand_in = StandIn::start().await;
        stand_in.quote_rate_version("2026-10");
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("another version");

        assert_eq!(
            failure,
            Failure::Control(Control::RateVersion {
                quoted: "2026-10".to_owned(),
                approved: "2026-09".to_owned()
            })
        );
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

    /// Red 5: a quote whose whole authorised duration costs more than the person allows fails at the
    /// control, after the quote was read and before a start was sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_quote_that_costs_more_than_allowed_fails_at_a_control_before_a_start() {
        let stand_in = StandIn::start().await;
        stand_in.quote_minor_units_per_second(2);
        let terms = terms_for(&stand_in);

        let failure = leg(&terms, &stand_in).await.expect_err("too dear");

        assert_eq!(
            failure,
            Failure::Control(Control::UnitsAboveCeiling {
                units: Some(120),
                ceiling: 60
            })
        );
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
    }

    /// Only an origin on this machine takes the synthetic offer this revision makes.
    #[test]
    fn only_an_origin_on_this_machine_takes_the_synthetic_offer() {
        for origin in [
            "http://127.0.0.1:8787",
            "http://localhost:3000/",
            "http://[::1]:80",
        ] {
            assert!(on_this_machine(origin), "{origin}");
        }
        for origin in [
            "https://voice.example",
            "https://127.0.0.1.example",
            "http://127.0.0.1@elsewhere.example",
        ] {
            assert!(!on_this_machine(origin), "{origin}");
        }
    }
}
