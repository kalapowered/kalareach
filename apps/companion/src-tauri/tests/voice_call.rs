//! A phone's voice call, from the page's start to the end of the call.
//!
//! The daemon is kr-controller's in-process host, with its test support included by path, and the
//! device is this crate's own backend on the mock runtime, paired with it through the commands the
//! page calls. The voice service is a stand-in on the loopback interface that answers as the
//! service's contract states: its routes for the host, and the control socket for the phone, on
//! one port, as the origin the host names to the phone is one origin for both. Native code is
//! scripted, because a call's media cannot run in a Rust test; the device legs prove the real one.
//! No test here makes a live provider call.
//!
//! | What | What proves it |
//! | --- | --- |
//! | A call runs from the start to the hang-up, through the host and the service | `a_call_runs_from_the_pages_start_to_its_hang_up` |
//! | The call is given the host's default context as its opening context and nothing more | `the_call_is_given_the_hosts_default_context_as_its_opening_context_and_nothing_more` |
//! | A call whose opening context the service refuses goes on, and its state says so | `a_call_whose_opening_context_the_service_refuses_goes_on_and_says_so` |
//! | A service that refuses a later part of the opening context: the call says it was given part of it | `a_service_that_refuses_a_later_part_of_the_opening_context_says_the_call_was_given_part_of_it` |
//! | A call that ends while it is given the host's context says so | `a_call_that_ends_while_it_is_given_the_hosts_context_says_so` |
//! | A host's refusal in the middle of a call is a problem of its own, beside the one the call already had | `a_host_that_is_lost_is_told_to_the_model_and_a_refusal_is_not_its_return` |
//! | No account token for the voice scope starts nothing | `a_device_with_no_voice_token_starts_nothing` |
//! | An expired token is refreshed before a start, and the control presents the new one | `an_expired_token_is_refreshed_before_the_start_and_the_control_presents_the_new_one` |
//! | A token of another account ends the call in words, and a warning stands before the next start | `a_token_of_another_account_ends_the_call_and_a_warning_stands_before_the_next` |
//! | A control whose authentication fails, after the host started the call, closes it everywhere | `a_control_that_is_not_authorised_closes_the_call_the_host_started` |
//! | The notification's stop and a failed connection end the call with no page | `the_notifications_stop_ends_the_call_with_no_page`, `a_failed_connection_ends_the_call_with_no_page` |
//! | News that was lost is checked against what native code holds | `news_that_was_lost_is_checked_against_what_native_code_holds` |
//! | A sign of life that native code refuses as ended ends the call | `a_sign_of_life_native_code_refuses_as_ended_ends_the_call` |
//! | A delegation is answered to the model that nothing was done, once | `a_delegation_is_answered_to_the_model_that_nothing_was_done_once` |
//! | A mute silences the microphone here and is told to the service | `muting_the_microphone_silences_it_here_and_tells_the_service` |
//! | A mute from the phone's own controls is told to the service in order | `a_mute_from_the_phones_own_controls_is_told_to_the_service_in_order` |
//! | The first audio played out is the call's figure, for the first and no later one | `the_first_audio_played_out_is_the_calls_figure_and_only_the_first` |
//! | What the system does to capture in a call is told, and ends nothing | `the_systems_changes_to_capture_are_told_and_do_not_end_the_call` |
//! | A voice call is not a shell session: hanging up leaves the session a worker runs live | `hanging_up_a_call_leaves_the_terminal_session_it_was_made_over_running` |
//! | A voice service that is down in the call or at the hang-up leaves mute, silence, the media's stop and the grant's revocation with this device and the host | `a_service_that_goes_down_in_the_call_leaves_mute_and_silence_with_native_code`, `a_service_that_is_down_at_the_hang_up_still_stops_the_media_and_revokes_the_grant` |
//! | A voice service that is down at the start starts no call, and one that is gone before the control attaches is told to the person while mute, silence and the hang-up stay with this device and the host | `a_voice_service_that_is_down_at_the_start_starts_no_call_and_the_next_start_runs`, `a_service_that_is_gone_before_the_control_attaches_is_told_and_leaves_the_call_with_this_device` |
//! | A host that names another voice service gets no token | `a_host_that_names_another_voice_service_gets_no_token` |
//! | The native session ending revokes the call's grant in the host's store before the service finalises the call | `ending_the_native_session_revokes_the_voice_grant_before_the_service_finalises_the_call` |
//! | A stop that never returns does not hold the host's revocation | `a_stop_native_code_never_returns_does_not_hold_the_revocation` |
//! | The host's revocation does not wait for native code's stop | `the_hosts_revocation_does_not_wait_for_native_code_to_stop_the_media` |
//! | A stop that names the call during its setup reaches its owner | `a_stop_that_names_the_call_during_its_setup_ends_that_call` |
//! | A stop that names another call ends nothing that is held | `a_stop_that_names_another_call_ends_nothing_that_is_held` |
//! | A start whose answer was lost continues under the answer a repeat brings | `a_start_whose_answer_is_lost_continues_under_the_answer_a_repeat_brings` |
//! | A start the host never answers is unknown, stays owed, and a stop during the repeats revokes what they find | `a_start_the_host_never_answers_is_unknown_and_stays_owed`, `a_stop_during_the_repeats_stops_the_media_and_revokes_what_the_repeats_find` |
//! | A host that is forgotten, a host that is changed and a device the host revokes each end the call | `forgetting_the_host_ends_the_call_and_owes_the_revocation`, `choosing_another_host_ends_the_call`, `a_device_the_host_revokes_loses_the_call_it_holds` |
//! | A device revocation whose record cannot be marked still ends the calls the device held, and completes once the record can be written | `a_device_revocation_whose_record_cannot_be_marked_still_ends_the_calls_it_held` |
//! | A call the host cannot be told about is closed at the service over its own route | `a_call_the_host_cannot_be_told_about_is_closed_at_the_service_over_its_own_route` |
//! | An owner that fails ends the call it held, in full | `an_owner_that_fails_ends_the_call_it_held_in_full` |
//! | A file of what a call left owed that the system refuses to read at first is read again when the host is reached, and is not written over before; a start over it is refused | `a_record_the_system_refused_to_read_is_read_again_when_the_host_is_reached`, `a_start_over_a_record_the_system_refused_to_read_is_refused_and_the_record_is_not_written_over` |
//! | A named stop that finds the host revoked the grant settles the entry a file held that was unread until the unlock | `a_named_stop_after_the_unlock_settles_the_entry_the_file_held` |
//! | A call stands on an entry in the kept file from the moment the host names it, so a process that ends during it leaves its revocation owed; the start the host has not answered stands on one too, and a refused start is owed nothing while native code stops | `a_call_that_stands_open_is_owed_to_the_phone_that_starts_after_the_process_ended`, `a_start_the_host_has_not_answered_is_owed_to_the_phone_that_starts_after_the_process_ended`, `a_start_the_host_refuses_is_not_owed_while_the_media_stops`, `a_call_started_while_the_record_cannot_be_read_stands_in_it_once_it_can` |
//! | A host that holds no such call settles what was owed to it, and a refusal that does not say so leaves it owed | `a_host_that_holds_no_such_call_settles_what_was_owed_to_it`, `a_refusal_that_is_not_the_typed_reason_stays_owed_until_the_host_revokes`, `a_supervisor_whose_stop_the_host_refuses_owes_the_refusal`, `a_named_stop_settles_the_entry_owed_to_the_host_that_revoked_and_no_other` |
//! | A page that is loaded again finds the call and can end it | `a_page_that_is_loaded_again_finds_the_call_and_ends_it` |
//! | Native code that stops answering the signs of life ends the call | `native_code_that_stops_answering_ends_the_call` |
//! | A sign-out during the call ends it | `signing_out_during_a_call_ends_it` |
//! | A lost host is told to the model, and a refusal to vouch for the call is not its return | `a_host_that_is_lost_is_told_to_the_model_and_a_refusal_is_not_its_return` |

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;
#[path = "../../../../crates/kr-controller/tests/voice_support/mod.rs"]
mod voice_support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use companion_platform::call::{CallEvent, CallPlatform as _, CaptureState, FailureKind, Mute};
use companion_tauri::account::carrier::{Boxed, Carrier, Ending, Plan, Unavailable};
use companion_tauri::account::{Account, AccountSlot};
use companion_tauri::voice::{Calls, Kept, Service, Timings, managed_brokers};
use kr_client::services::ServiceFuture;
use kr_client::services::account::{
    AccountIdentity, AccountService, AccountToken, AccountUsage, AuthorisationGrant, Client,
    Exchanged, IssuedGrant, PendingAuthorisation, RefreshToken, Refreshed, SignedInAccount,
    StoredGrant,
};
use kr_client::services::voice::{
    VoiceClosure, VoiceProviderService, VoiceProviderTerms, VoiceSessionRequest, VoiceStart,
};
use kr_client::services::voice_control::ControlConnector;
use kr_client::services::{HttpDeadlines, HttpService, managed_response_limits};
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::MemoryStore;
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::Nullable;
use kr_protocol::voice::{
    VoiceAction, VoiceActionPlan, VoiceConfirmationRequest, VoiceDelegateParams,
    VoiceDelegateResult, VoiceDelegationId, VoiceDelegationOutcome,
};
use kr_protocol::voice_host::{VoiceControlArm, VoiceControlParams, VoiceNote};
use net_support::Host;
use serde_json::json;
use support::call::{OFFER, ScriptedCalls};
use support::{
    Companion, LinkControl, NoOwner, Phone, ScriptedCeremony, StubIntake, WATCHDOG, govern, pair,
    pair_under, parts,
};
use tauri::Manager as _;
use tokio::sync::watch;
use voice_support::StandIn;

/// The calls of a phone whose ceremony confirms nothing: what these cases do is not about a
/// confirmation.
fn calls_on_phone(
    platform: Arc<dyn companion_platform::call::CallPlatform>,
    service: Service,
    timings: Timings,
    kept: Kept,
) -> Calls {
    Calls::on_phone(platform, Arc::new(NoOwner), service, timings, kept)
}

/// The access token the phone's account holds first.
const PHONE_TOKEN: &str = "phone-access-token-1";
/// The one a refresh gives it.
const PHONE_TOKEN_REFRESHED: &str = "phone-access-token-2";

/// An account service the phone refreshes through: it issues the second token for the first.
#[derive(Debug, Default)]
struct PhoneService {
    refreshes: AtomicUsize,
}

fn phone_grant(access: &str, expires_in_seconds: u64) -> IssuedGrant {
    IssuedGrant {
        client: Client::Mobile,
        access_token: AccountToken::new(access).expect("a token"),
        expires_in_seconds,
        refresh_token: RefreshToken::new(format!("refresh-for-{access}")).expect("a token"),
        scopes: ["openid", "profile", "email", "offline_access", "voice"]
            .map(str::to_owned)
            .to_vec(),
        subject: "account-1".to_owned(),
    }
}

impl AccountService for PhoneService {
    fn exchange<'a>(&'a self, _grant: &'a AuthorisationGrant) -> ServiceFuture<'a, Exchanged> {
        Box::pin(async { Ok(Exchanged::Issued(phone_grant(PHONE_TOKEN, 3600))) })
    }

    fn refresh<'a>(&'a self, _stored: &'a StoredGrant) -> ServiceFuture<'a, Refreshed> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(Refreshed::Rotated(phone_grant(PHONE_TOKEN_REFRESHED, 3600))) })
    }

    fn revoke<'a>(&'a self, _refresh: &'a RefreshToken, _client: Client) -> ServiceFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn identity<'a>(&'a self, _access: &'a AccountToken) -> ServiceFuture<'a, AccountIdentity> {
        Box::pin(async {
            Ok(AccountIdentity {
                subject: "account-1".to_owned(),
                email: Some("sam@example.com".to_owned()),
                name: None,
            })
        })
    }

    fn usage<'a>(&'a self, _access: &'a AccountToken) -> ServiceFuture<'a, AccountUsage> {
        Box::pin(async { Ok(AccountUsage::default()) })
    }
}

/// A phone that carries no sign-in: the call is what is under test, not the ceremony.
struct NoCarrier;

impl Carrier for NoCarrier {
    fn plan(&self) -> Boxed<'_, Result<Plan, Unavailable>> {
        Box::pin(async { Err(Unavailable::NoReturningBrowser) })
    }

    fn carry<'a>(
        &'a self,
        _plan: &'a Plan,
        _url: String,
        _pending: &'a mut PendingAuthorisation,
        _cancel: watch::Receiver<bool>,
    ) -> Boxed<'a, Ending> {
        Box::pin(async { Ending::Cancelled })
    }
}

/// Timings a test shortens: signs of life often, and a host that is asked for little.
fn quick() -> Timings {
    Timings {
        tick: Duration::from_millis(100),
        host_within: Duration::from_secs(20),
        ..Timings::default()
    }
}

/// The time now, in milliseconds since the epoch.
fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_millis(),
    )
    .expect("a moment that fits")
}

/// A moment in milliseconds as the page is given it, whether it arrives as a number or a string.
fn milliseconds(value: &serde_json::Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        .unwrap_or_else(|| panic!("not a moment: {value}"))
}

/// The document an operator writes to name the voice service.
fn document_naming(origin: &str) -> ConfigurationDocument {
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    document.voice.broker_origin = Nullable::some(origin.to_owned());
    document
}

/// The voice service at `origin`, reached the way the application reaches it.
fn service_at(origin: &str) -> Service {
    service_with(origin, HttpDeadlines::default())
}

/// The voice service at `origin`, with the deadlines its HTTP exchanges are given.
fn service_with(origin: &str, deadlines: HttpDeadlines) -> Service {
    Service::new(
        origin.to_owned(),
        Arc::new(
            HttpService::with(
                kr_protocol::service::GatewayOrigin::new(origin).expect("an origin"),
                deadlines,
                managed_response_limits(),
            )
            .expect("a transport"),
        ),
        ControlConnector::platform().expect("a connector"),
    )
}

/// Says, when it is dropped, that a case's read in the window has finished, so that a case that
/// fails during the read never leaves the writer waiting.
struct ReadFinished<'a>(&'a Calls);

impl Drop for ReadFinished<'_> {
    fn drop(&mut self) {
        self.0.the_read_has_finished();
    }
}

/// Everything one test holds.
struct Scene {
    /// The daemon, until a test stops it.
    host: Option<Host>,
    stand_in: StandIn,
    platform: Arc<ScriptedCalls>,
    phone: Phone,
    tokens: Arc<SignedInAccount>,
    service: Arc<PhoneService>,
    session: String,
    /// The workers of the sessions the host really runs, when the scene was made over some.
    workers: Vec<net_support::worker::Worker>,
    /// What the phone's connections to the host carried, and the test's hold on them.
    link: Arc<LinkControl>,
    /// The person's side of the ceremony: what they do when asked, and what they were asked.
    ceremony: Arc<ScriptedCeremony>,
    /// OpenAI as the host reaches it, when the host's voice provider is its owner's own key.
    openai: Option<OpenAi>,
    /// Held while the daemon runs, so that the provider keeps reaching OpenAI by the stand-in.
    _placed: Option<kr_controller::voice::own_key_hooks::Placed>,
}

/// The stand-in for OpenAI that a host on its owner's own key reaches.
type OpenAi = kr_client::services::own_voice::stand_in::StandIn;

/// The key the host holds for its own-key calls.
const OWN_KEY: &str = "kr-test-voice-key-held-01234567890";

impl Scene {
    fn host(&self) -> &Host {
        self.host.as_ref().expect("the host is running")
    }

    /// What the host says of a session the workers run, read at its local socket.
    async fn state_of(
        &self,
        session_id: kr_protocol::ids::SessionId,
    ) -> kr_protocol::session::SessionState {
        let mut client = self.host().client().await;
        let read: kr_protocol::session::SessionReadResult = client
            .request(
                kr_protocol::method::Method::SessionRead,
                &kr_protocol::session::SessionReadParams { session_id },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the session reads")
            .to_typed()
            .expect("decodes");
        read.session.state
    }

    /// Stops the daemon, once, and the workers it ran over.
    async fn stop_host(&mut self) {
        if let Some(host) = self.host.take() {
            host.stop().await;
        }
        for worker in self.workers.drain(..) {
            worker.stop().await;
        }
    }

    fn call(
        &self,
        command: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, serde_json::Value> {
        self.phone.companion.call(command, body)
    }

    fn state(&self) -> serde_json::Value {
        self.call("voice_call_state", json!({}))
            .expect("the call's state")
    }

    /// Waits until the call's state satisfies `until`, and returns it.
    async fn state_where(
        &self,
        what: &str,
        until: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let state = self.state();
                if until(&state) {
                    return state;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the call never showed {what}: {}", self.state()))
    }

    /// Opens a window at the next end the call shows, for [`Self::read_in_the_window`].
    fn open_a_window_at_the_next_end(&self) {
        self.phone
            .companion
            .app
            .state::<Calls>()
            .open_a_window_at_the_next_end();
    }

    /// Reads the call's state once, in the window that [`Self::open_a_window_at_the_next_end`]
    /// opened: when the first hold of the view that shows the end has been released, wherever in
    /// the call's supervision that hold is. The view is free, and the writer waits for this read to
    /// finish. Where the end and what it owes are written in one hold, the read finds both; where
    /// the end is written in a hold of its own and what it owes in a later one, the read finds the
    /// end without its entry, whatever the processor does meanwhile. The case fails if the writer
    /// stopped waiting before the read had finished.
    async fn read_in_the_window(&self) -> serde_json::Value {
        let calls = self.phone.companion.app.state::<Calls>();
        tokio::time::timeout(WATCHDOG, calls.until_an_end_is_being_recorded())
            .await
            .expect("an end was shown");
        let state = {
            let _finished = ReadFinished(&calls);
            self.state()
        };
        assert!(
            !calls.the_writer_gave_up(),
            "the writer stopped waiting before the read in the window had finished"
        );
        state
    }

    /// The state read in the window, which must show the end `cause` with the one entry of `kind`
    /// that the end owes.
    async fn end_with_what_it_owes(&self, cause: &str, kind: &str) -> serde_json::Value {
        let state = self.read_in_the_window().await;
        assert!(
            state["ended"].is_object(),
            "the window shows no end: {state}"
        );
        let entries = state["owed"].as_array().map_or(0, |owed| {
            owed.iter().filter(|each| each["kind"] == kind).count()
        });
        assert_eq!(
            entries, 1,
            "the end is shown with {entries} entries of {kind} owed: {state}"
        );
        assert_eq!(state["ended"]["cause"], cause, "{state}");
        state
    }

    /// Asks for a start on the host owner's own key the way the page does: no rate is named.
    fn own_start_request(&self, prepared: &serde_json::Value) -> serde_json::Value {
        json!({
            "subject": {},
            "params": {
                "provider": "own_key",
                "session_ids": [self.session],
                "duration_seconds": 1800,
                "reasoning_budget_minor": null,
                "prepared": prepared["prepared"],
                "expected_rate_version": null,
            },
        })
    }

    /// Asks for a start the way the page does, after reading what a call would be.
    fn start_request(&self, prepared: &serde_json::Value) -> serde_json::Value {
        json!({
            "subject": {},
            "params": {
                "provider": "managed",
                "session_ids": [self.session],
                "duration_seconds": 600,
                "reasoning_budget_minor": null,
                "prepared": prepared["prepared"],
                "expected_rate_version": prepared["provider"]["managed"]["terms"]["rate"]["version"],
            },
        })
    }

    async fn prepared(&self) -> serde_json::Value {
        self.call(
            "voice_prepare",
            json!({ "params": { "session_ids": [self.session], "selected": [] } }),
        )
        .expect("the host says what a call would be")
    }

    /// Starts a call and returns the host's answer to the page.
    async fn start(&self) -> serde_json::Value {
        let prepared = self.prepared().await;
        self.call("voice_start", self.start_request(&prepared))
            .expect("a call starts")
    }
}

/// What the phone is paired to do, and what voice is allowed to do, when a case needs more than the
/// default: the rights the host's grant to the phone carries, and the actions of the allowance
/// (null takes the default scope).
struct Standing {
    rights: Vec<ActionRight>,
    voice_actions: serde_json::Value,
    /// OpenAI as the host reaches it, for a host whose voice provider is its owner's own key and
    /// which holds one.
    own_key: Option<OpenAi>,
}

impl Default for Standing {
    fn default() -> Self {
        Self {
            rights: vec![ActionRight::SessionView, ActionRight::AgentPrompt],
            voice_actions: serde_json::Value::Null,
            own_key: None,
        }
    }
}

/// A host that brokers calls through the stand-in, a phone paired with it that may start one, and
/// native code that does what it is told.
async fn scene_with(
    timings: Timings,
    signed_in: Option<IssuedGrant>,
    account_origin: Option<&str>,
) -> Scene {
    scene_over(timings, signed_in, account_origin, HttpDeadlines::default()).await
}

/// As [`scene_with`], with the deadlines the phone's HTTP exchanges with the voice service are
/// given.
async fn scene_over(
    timings: Timings,
    signed_in: Option<IssuedGrant>,
    account_origin: Option<&str>,
    deadlines: HttpDeadlines,
) -> Scene {
    scene_built(timings, signed_in, account_origin, deadlines, 0).await
}

/// As [`scene_over`], with the host running `sessions` real sessions, each served by a worker, the
/// first of which the call is made over. With none, the call names a session the host does not run.
async fn scene_built(
    timings: Timings,
    signed_in: Option<IssuedGrant>,
    account_origin: Option<&str>,
    deadlines: HttpDeadlines,
    sessions: u64,
) -> Scene {
    scene_replacing(
        timings,
        signed_in,
        account_origin,
        deadlines,
        sessions,
        Standing::default(),
        |service| service,
    )
    .await
}

/// A voice broker of a fork's own, in the managed broker's place: it records the calls it is asked
/// to close and is the managed client for the rest.
#[derive(Debug)]
struct ForkBroker {
    managed: Arc<dyn VoiceProviderService>,
    closed: Arc<Mutex<Vec<String>>>,
}

impl VoiceProviderService for ForkBroker {
    fn terms(&self) -> ServiceFuture<'_, VoiceProviderTerms> {
        self.managed.terms()
    }

    fn account_bound(&self) -> bool {
        self.managed.account_bound()
    }

    fn begin<'a>(
        &'a self,
        request: &'a VoiceSessionRequest,
    ) -> ServiceFuture<'a, kr_client::services::StartAttempt> {
        self.managed.begin(request)
    }

    fn abandon<'a>(&'a self, attempt: kr_client::services::StartAttempt) -> ServiceFuture<'a, ()> {
        self.managed.abandon(attempt)
    }

    fn dispatch<'a>(
        &'a self,
        attempt: kr_client::services::StartAttempt,
        request: &'a VoiceSessionRequest,
    ) -> ServiceFuture<'a, VoiceStart> {
        self.managed.dispatch(attempt, request)
    }

    fn close<'a>(&'a self, call_id: &'a str) -> ServiceFuture<'a, VoiceClosure> {
        self.closed
            .lock()
            .expect("the record")
            .push(call_id.to_owned());
        self.managed.close(call_id)
    }

    fn call_is_open<'a>(&'a self, call_id: &'a str) -> ServiceFuture<'a, bool> {
        self.managed.call_is_open(call_id)
    }

    fn provider(&self) -> String {
        self.managed.provider()
    }
}

/// As [`scene_built`], with the voice service the phone is given made from the managed one by
/// `replacing`.
async fn scene_replacing(
    timings: Timings,
    signed_in: Option<IssuedGrant>,
    account_origin: Option<&str>,
    deadlines: HttpDeadlines,
    sessions: u64,
    standing: Standing,
    replacing: impl FnOnce(Service) -> Service,
) -> Scene {
    let stand_in = StandIn::start().await;
    let mut placed = None;
    let (host, owner, workers) = if let Some(openai) = &standing.own_key {
        let owner = DeviceKeys::generate().expect("owner keys");
        let (host, hooks) = Host::start_with_own_voice(&owner, Arc::new(openai.clone())).await;
        placed = Some(hooks);
        // The sessions a host runs are adopted when it starts again over a tree that holds their
        // workers, as for every host a case gives real sessions.
        let (host, workers) = if sessions == 0 {
            (host, Vec::new())
        } else {
            let stopped = host.shut_down().await;
            let mut workers = Vec::new();
            for display in 1..=sessions {
                workers.push(
                    net_support::worker::Worker::start_reserved(stopped.tree(), display).await,
                );
            }
            let settings = stopped.settings().clone();
            let host = stopped.start(settings).await;
            let adopted = net_support::worker::Adopted {
                host,
                owner: owner.clone(),
                workers,
            };
            for worker in &adopted.workers {
                adopted.until_adopted(worker).await;
            }
            (adopted.host, adopted.workers)
        };
        let held = host
            .client()
            .await
            .mutate(
                HostMethod::VoiceCredentialSet,
                kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
                kr_protocol::envelope::ActionTarget::environment(host.environment_id),
                &kr_protocol::voice_credential::VoiceCredentialSetParams {
                    kind: kr_protocol::voice_credential::VoiceCredentialKind::OpenaiLive,
                    key: kr_protocol::delivery::SecretText::new(OWN_KEY).expect("a key"),
                },
            )
            .await;
        assert!(
            matches!(held, Ok(Ok(_))),
            "the host holds the owner's key: {held:?}"
        );
        (host, owner, workers)
    } else if sessions == 0 {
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
    stand_in.accept_control_token(PHONE_TOKEN);
    stand_in.accept_control_token(PHONE_TOKEN_REFRESHED);

    let service = Arc::new(PhoneService::default());
    let tokens = Arc::new(SignedInAccount::new(
        Arc::clone(&service) as Arc<dyn AccountService>,
        Arc::new(MemoryStore::new()),
        Client::Mobile,
    ));
    if let Some(grant) = signed_in {
        tokens
            .keep(grant, "a-nonce", || Some(()))
            .await
            .answer
            .expect("the phone signs in");
    }
    let origin = kr_protocol::service::GatewayOrigin::new(stand_in.origin()).expect("an origin");
    let deletion = companion_tauri::account::deletion::never_deleting(&origin, &tokens);
    let account = Arc::new(Account::new(
        Arc::clone(&tokens),
        Arc::clone(&service) as Arc<dyn AccountService>,
        origin,
        Arc::new(NoCarrier),
        Arc::new(|_| {}),
        deletion,
        Arc::new(companion_tauri::machines::Undescribed),
    ));
    let platform = ScriptedCalls::new();
    let data = tempfile::tempdir().expect("a directory");
    let ceremony = ScriptedCeremony::new();
    let calls = Calls::on_phone(
        Arc::clone(&platform) as Arc<dyn companion_platform::call::CallPlatform>,
        Arc::clone(&ceremony) as Arc<dyn kr_client::pairing::owner::Ceremony>,
        replacing(service_with(
            account_origin.unwrap_or_else(|| stand_in.origin()),
            deadlines,
        )),
        timings,
        Kept::at(data.path()),
    );

    let secrets: Arc<dyn kr_crypto::store::SecretStore> = Arc::new(MemoryStore::new());
    let room: Arc<dyn kr_client::pairing::candidate::CandidateRoom> = Arc::new(host.room.clone());
    let paste = StubIntake::holding("", false);
    let link = LinkControl::new();
    let mut governed = parts(Arc::clone(&secrets), Arc::clone(&room));
    govern(&mut governed, &link);
    let companion = Companion::start_with_voice(
        data.path(),
        governed,
        Arc::new(NoOwner),
        Arc::clone(&paste) as Arc<dyn companion_tauri::pairing::IntakePlatform>,
        calls,
        AccountSlot::ready(account),
    );
    let phone = Phone {
        companion,
        paste,
        secrets,
        room,
        data,
    };
    // Paired with the history of the session from its start: what a call is told of a session is
    // decided against the history the pairing reaches, and none reaches nothing.
    let mut proposed = net_support::proposal(&standing.rights);
    proposed.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    pair_under(&phone, &host, &owner, proposed).await;
    let session = workers.first().map_or_else(
        || kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()).to_string(),
        |worker| worker.session_id.to_string(),
    );
    let scene = Scene {
        host: Some(host),
        stand_in,
        platform,
        phone,
        tokens,
        service,
        session,
        workers,
        link,
        ceremony,
        openai: standing.own_key.clone(),
        _placed: placed,
    };
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let state = scene
                .call("connection_state", json!({}))
                .expect("the connection's state");
            if state["connected"] == true {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the phone reaches the host it paired with");
    scene
        .call(
            "voice_allow",
            json!({ "subject": {}, "params": {
                "session_ids": [scene.session],
                "actions": standing.voice_actions,
                "environment_id": scene.host().environment_id.to_string(),
            } }),
        )
        .expect("the person allows voice");
    scene
}

async fn scene() -> Scene {
    scene_with(quick(), Some(phone_grant(PHONE_TOKEN, 3600)), None).await
}

/// The frames the control route read from the device, as the commands they carried.
fn frames_of(scene: &Scene) -> Vec<serde_json::Value> {
    scene
        .stand_in
        .control()
        .report()
        .frames
        .iter()
        .filter_map(|frame| serde_json::from_str(frame).ok())
        .collect()
}

fn commands_sent(scene: &Scene) -> Vec<String> {
    frames_of(scene)
        .iter()
        .filter_map(|frame| frame["command"].as_str().map(str::to_owned))
        .collect()
}

/// A call runs from the start to the hang-up: the device opens its call and makes its offer, the
/// host creates the call at the service with that offer, the device applies the answer, permits
/// the call for the voice session and the moment the host named, and opens its control with its
/// own account's token. The page is given the host's descriptor without the provider's answer.
/// The model is told once that this version cannot act on the host. Hanging up stops the media,
/// has the host revoke the grant, and has the service finalise the call, and the page does not
/// wait for the service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_runs_from_the_pages_start_to_its_hang_up() {
    let mut scene = scene().await;

    let started = scene.start().await;
    let session = &started["value"]["outcome"]["started"]["session"];
    let voice_session_id = session["voice_session_id"]
        .as_str()
        .expect("a voice session");
    assert_eq!(session["call_id"], "call-1");
    assert_eq!(
        session["answer_sdp"], "",
        "the provider's answer, which holds the call's ICE credentials, is native code's and not the page's"
    );
    let steps: Vec<String> = scene
        .platform
        .commands()
        .into_iter()
        .filter(|command| command != "alive")
        .collect();
    assert_eq!(
        steps[..4],
        ["open", "offer", "accept", "permit"],
        "{steps:?}"
    );
    assert_eq!(
        scene.platform.answer().as_deref(),
        Some("v=0\r\na=answered-by-the-stand-in\r\n"),
        "native code applied the answer the service gave the host"
    );
    let permitted = scene.platform.permitted_for().expect("it was permitted");
    assert_eq!(permitted.0, voice_session_id);
    let creation = scene
        .stand_in
        .seen()
        .into_iter()
        .find(|request| request.path == "/api/voice/sessions")
        .expect("the host started the call at the service");
    assert_eq!(creation.body["offerSdp"], OFFER);

    // The control is the phone's, opened with the phone's own token.
    scene
        .stand_in
        .control()
        .until("the control attached", |report| !report.upgrades.is_empty())
        .await;
    assert_eq!(
        scene.stand_in.control().report().upgrades[0]
            .authorization
            .as_deref(),
        Some(format!("Bearer {PHONE_TOKEN}").as_str())
    );
    scene
        .stand_in
        .control()
        .until("the model was told what this version does", |report| {
            report
                .sent
                .iter()
                .any(|sent| sent.command == "instructions")
        })
        .await;
    let running = scene
        .state_where("a running call", |state| {
            state["running"] == true && state["control"] == "connected"
        })
        .await;
    assert_eq!(running["capture"], "capturing");
    assert_eq!(running["session"]["voice_session_id"], voice_session_id);
    assert_eq!(running["session"]["answer_sdp"], "");

    let closure = scene
        .call("voice_stop", json!({ "voiceSessionId": voice_session_id }))
        .expect("the call ends");
    assert_eq!(closure["closed_locally"], true);
    assert_eq!(closure["fence"]["kind"], "not_owed");
    assert_eq!(closure["host_failure"], serde_json::Value::Null);
    assert!(
        scene.platform.count("stop") >= 1,
        "native code was told to stop"
    );
    assert_eq!(
        scene.stand_in.count("/api/voice/sessions/call-1/close"),
        1,
        "the host told the service the call ended"
    );

    // The service is finalised after the page has its answer, by the control.
    let ended = scene
        .state_where("the closure at the service", |state| {
            state["ended"]["broker"] == "closed"
        })
        .await;
    assert_eq!(ended["running"], false);
    assert_eq!(ended["ended"]["cause"], "requested");
    assert_eq!(ended["ended"]["host"]["kind"], "revoked");
    assert!(commands_sent(&scene).contains(&"close".to_owned()));
    scene.stop_host().await;
}

/// KR-REQ-15.20: the call is given the host's default context as its opening context, exactly the
/// selection the host makes of the session and nothing more of it. What the session's agents said
/// and the decisions waiting on a person are in it, a secret in either is replaced, and the voice
/// service's control receives no other `thinking` request. The service here is the local stand-in,
/// which reads each request as the managed service does; no provider is reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_call_is_given_the_hosts_default_context_as_its_opening_context_and_nothing_more() {
    const SECRET: &str = concat!("gh", "p_", "Zr8Qm3Kd9Lw2Xv7Nb5Tc1Hs");
    let mut scene = scene_built(
        quick(),
        Some(phone_grant(PHONE_TOKEN, 3600)),
        None,
        HttpDeadlines::default(),
        1,
    )
    .await;
    let worker = &scene.workers[0];
    let agent = worker.register_agent(Arc::new(net_support::worker::Upstream::default()));
    let at = kr_ipc::now_ms().get();
    for (i, text) in [
        "the release notes are drafted".to_owned(),
        format!("deploy with {SECRET}"),
    ]
    .iter()
    .enumerate()
    {
        worker
            .service
            .broker()
            .observe(
                agent,
                kr_worker::broker::HistoryKind::Notification,
                text,
                kr_protocol::scalars::TimestampMs::new(at + i as u64),
            )
            .expect("the agent has said something");
    }
    worker.ask("r1");

    let started = scene.start().await;
    let voice_session_id = started["value"]["outcome"]["started"]["session"]["voice_session_id"]
        .as_str()
        .expect("a voice session")
        .to_owned();
    scene
        .state_where("a running call", |state| {
            state["running"] == true && state["control"] == "connected"
        })
        .await;

    // What the host selects for the call, read the way the page reads it.
    let read: kr_protocol::voice::VoiceContextResult = serde_json::from_value(
        scene
            .call(
                "voice_context",
                json!({ "params": {
                    "voice_session_id": voice_session_id,
                    "session_id": scene.session,
                    "selected": [],
                    "delegation_id": null,
                } }),
            )
            .expect("the host selects the context"),
    )
    .expect("the selection decodes");
    let expected = kr_client::services::voice_pacing::call_start_appends(&read.selection);
    assert!(!expected.is_empty());

    scene
        .stand_in
        .control()
        .until("the opening context was sent", |report| {
            thinking(report).len() >= expected.len()
        })
        .await;
    let given = thinking(&scene.stand_in.control().report());
    assert_eq!(given, expected, "exactly the host's selection, and no more");
    let all = given.join("\n");
    assert!(all.contains("the release notes are drafted"), "{all}");
    assert!(all.contains("Publish the release (r1)?"), "{all}");
    assert!(
        !all.contains(SECRET) && all.contains("[redacted]"),
        "a secret is replaced before it leaves the host: {all}"
    );

    assert!(
        problems_of(&scene.state()).is_empty(),
        "a call given its context has nothing to say of it: {}",
        scene.state()
    );

    scene
        .call("voice_stop", json!({ "voiceSessionId": voice_session_id }))
        .expect("the call ends");
    assert_eq!(
        thinking(&scene.stand_in.control().report()),
        expected,
        "nothing else was given to the call as it ended"
    );
    scene.stop_host().await;
}

/// What a call made over a session the host does not run is warned of: the host gave it no
/// context. The scenes that look for another warning, or for none, are not about it.
const NO_CONTEXT_FROM_THE_HOST: &str =
    "This call was not given all of the host's context for its session: the host did not give it.";

/// What a call's record says it met: the kind and the words of each problem, in the order it met
/// them.
fn problems_of(state: &serde_json::Value) -> Vec<(String, String)> {
    state["problems"]
        .as_array()
        .unwrap_or_else(|| panic!("the record carries its problems: {state}"))
        .iter()
        .map(|each| {
            (
                each["kind"].as_str().expect("a kind").to_owned(),
                each["words"].as_str().expect("words").to_owned(),
            )
        })
        .collect()
}

/// The words of the problems of `kind` a call's record carries.
fn problem_words(state: &serde_json::Value, kind: &str) -> Vec<String> {
    problems_of(state)
        .into_iter()
        .filter(|(each, _)| each == kind)
        .map(|(_, words)| words)
        .collect()
}

/// A call's record as the page reads it, for a state that native code kept typed.
fn as_read(state: &companion_tauri::voice::VoiceCallState) -> serde_json::Value {
    serde_json::to_value(state).expect("the record encodes")
}

/// Whether a call has no problem but the one every call over a session the host does not run has.
fn no_problem_but_the_missing_context(state: &serde_json::Value) -> bool {
    problems_of(state)
        .iter()
        .all(|(kind, words)| kind == "opening_context" && words == NO_CONTEXT_FROM_THE_HOST)
}

/// The `thinking` requests the voice service's control took, in the order it took them.
fn thinking(report: &voice_support::control_route::Report) -> Vec<String> {
    report
        .sent
        .iter()
        .filter(|sent| sent.command == "thinking")
        .filter_map(|sent| sent.content.clone())
        .collect()
}

/// KR-REQ-15.20: a call whose opening context the voice service does not take goes on without it,
/// and the call's state carries the warning that it was not given the host's context, which the
/// page shows a person once the call has ended. The service here is the local stand-in, which
/// refuses every request while its provider is down; no provider is reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_whose_opening_context_the_service_refuses_goes_on_and_says_so() {
    let mut scene = scene_built(
        quick(),
        Some(phone_grant(PHONE_TOKEN, 3600)),
        None,
        HttpDeadlines::default(),
        1,
    )
    .await;
    scene.stand_in.control().provider_down(true);

    let started = scene.start().await;
    assert!(started["value"]["outcome"]["started"].is_object());
    let refused = "the voice service did not take any of it";
    let warned = scene
        .state_where(
            "the problem that the service did not take the context",
            |state| {
                problem_words(state, "opening_context")
                    .iter()
                    .any(|words| words.contains(refused))
            },
        )
        .await;
    assert_eq!(warned["running"], true, "the call went on: {warned}");
    assert_eq!(warned["control"], "connected", "{warned}");
    assert!(
        thinking(&scene.stand_in.control().report()).is_empty(),
        "the service took none of it"
    );

    scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the call ends");
    // The page reads the problem once the call has ended: it stands then.
    scene
        .state_where("the ended call's problem", |state| {
            state["running"] == false
                && problem_words(state, "opening_context")
                    .iter()
                    .any(|words| words.contains(refused))
        })
        .await;
    scene.stop_host().await;
}

/// A scene over a session the host really runs, whose agent has said `messages`, so that the
/// context the host selects for a call over it is long enough to go in several parts.
async fn scene_with_a_history(messages: &[String]) -> Scene {
    let scene = scene_built(
        quick(),
        Some(phone_grant(PHONE_TOKEN, 3600)),
        None,
        HttpDeadlines::default(),
        1,
    )
    .await;
    let worker = &scene.workers[0];
    let agent = worker.register_agent(Arc::new(net_support::worker::Upstream::default()));
    let at = kr_ipc::now_ms().get();
    for (i, text) in messages.iter().enumerate() {
        worker
            .service
            .broker()
            .observe(
                agent,
                kr_worker::broker::HistoryKind::Notification,
                text,
                kr_protocol::scalars::TimestampMs::new(at + i as u64),
            )
            .expect("the agent has said something");
    }
    scene
}

/// Three messages of about three hundred bytes each: with what else the host selects, more than
/// one part of at most five hundred bytes.
fn long_messages() -> Vec<String> {
    (1..=3)
        .map(|i| {
            format!(
                "note {i}: {}",
                "the release is drafted and checked ".repeat(9)
            )
        })
        .collect()
}

/// KR-REQ-15.20: a voice service that takes the first part of the opening context and refuses a
/// later one leaves the call going with what it took, and the call's state says that the call was
/// given part of the context, and how much, while the call runs and after it. The service here is
/// the local stand-in, which refuses the parts after the first as it does while its provider is
/// down; no provider is reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_refuses_a_later_part_of_the_opening_context_says_the_call_was_given_part_of_it()
 {
    let mut scene = scene_with_a_history(&long_messages()).await;
    scene.stand_in.control().refuse_thinking_after(Some(1));

    let started = scene.start().await;
    let voice_session_id = started["value"]["outcome"]["started"]["session"]["voice_session_id"]
        .as_str()
        .expect("a voice session")
        .to_owned();
    // What the host selects for the call, read the way the page reads it: how many parts it comes to.
    let read: kr_protocol::voice::VoiceContextResult = serde_json::from_value(
        scene
            .call(
                "voice_context",
                json!({ "params": {
                    "voice_session_id": voice_session_id,
                    "session_id": scene.session,
                    "selected": [],
                    "delegation_id": null,
                } }),
            )
            .expect("the host selects the context"),
    )
    .expect("the selection decodes");
    let parts = kr_client::services::voice_pacing::call_start_appends(&read.selection).len();
    assert!(parts >= 3, "the context goes in several parts: {parts}");

    let said = format!("took 1 of its {parts} parts and not the next");
    let warned = scene
        .state_where(
            "the problem that the call was given part of the context",
            |state| {
                problem_words(state, "opening_context")
                    .iter()
                    .any(|words| words.contains(&said))
            },
        )
        .await;
    assert_eq!(warned["running"], true, "the call went on: {warned}");
    assert_eq!(warned["control"], "connected", "{warned}");
    assert_eq!(
        thinking(&scene.stand_in.control().report()).len(),
        1,
        "the service took the first part and no other"
    );
    assert!(
        problem_words(&warned, "opening_context")[0].starts_with("This call was given part of"),
        "{warned}"
    );

    scene
        .call("voice_stop", json!({ "voiceSessionId": voice_session_id }))
        .expect("the call ends");
    scene
        .state_where("the ended call's problem", |state| {
            state["running"] == false
                && problem_words(state, "opening_context")
                    .iter()
                    .any(|words| words.contains(&said))
        })
        .await;
    scene.stop_host().await;
}

/// KR-REQ-15.20: a call that ends while it is being given the host's context says so: the problem
/// reaches the call's state before it is said to have ended, however the end came and whatever the
/// service was doing, and the call that never took a part of it does not claim to have. The service
/// here is the local stand-in, which reads each request and answers none of them while it is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_that_ends_while_it_is_given_the_hosts_context_says_so() {
    let mut scene = scene_with_a_history(&long_messages()).await;
    scene.stand_in.control().hold_requests(true);

    let started = scene.start().await;
    let voice_session_id = started["value"]["outcome"]["started"]["session"]["voice_session_id"]
        .as_str()
        .expect("a voice session")
        .to_owned();
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    assert!(
        problems_of(&scene.state()).is_empty(),
        "nothing is wrong while the context is still going: {}",
        scene.state()
    );

    scene
        .call("voice_stop", json!({ "voiceSessionId": voice_session_id }))
        .expect("the call ends");
    let ended = scene
        .state_where("the ended call's problem", |state| {
            state["running"] == false
                && problem_words(state, "opening_context")
                    .iter()
                    .any(|words| words.contains("ended while it was being given"))
        })
        .await;
    assert_eq!(ended["ended"]["cause"], "requested", "{ended}");
    assert!(
        thinking(&scene.stand_in.control().report()).is_empty(),
        "the service took none of it"
    );
    scene.stand_in.control().hold_requests(false);
    scene.stop_host().await;
}

/// A device with no account token for the voice scope could not control a call, and the service
/// closes a call nobody controls, so nothing is created or asked: no call is opened on the device
/// and the host is not asked to start one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_with_no_voice_token_starts_nothing() {
    let mut scene = scene_with(quick(), None, None).await;
    let prepared = scene.prepared().await;

    let refused = scene
        .call("voice_start", scene.start_request(&prepared))
        .expect_err("no account is signed in, so no call starts");

    assert_eq!(refused["code"], "PERMISSION_DENIED", "{refused}");
    assert!(
        scene.platform.commands().is_empty(),
        "native code was asked nothing: {:?}",
        scene.platform.commands()
    );
    assert_eq!(scene.stand_in.count("/api/voice/sessions"), 0);
    let state = scene.state();
    assert_eq!(state["running"], false);
    // A screen loaded again finds how the start ended, in the words its asker was given.
    assert_eq!(state["ended"]["cause"], "not_started", "{state}");
    assert_eq!(state["ended"]["words"], refused["message"], "{state}");
    scene.stop_host().await;
}

/// A token that has run out is replaced before the start, so a start never finds out at the
/// control that its token is old, and the control presents the one the refresh issued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_token_is_refreshed_before_the_start_and_the_control_presents_the_new_one() {
    let mut scene = scene_with(quick(), Some(phone_grant(PHONE_TOKEN, 1)), None).await;
    assert_eq!(scene.service.refreshes.load(Ordering::SeqCst), 0);

    let started = scene.start().await;

    assert!(started["value"]["outcome"]["started"].is_object());
    assert_eq!(scene.service.refreshes.load(Ordering::SeqCst), 1);
    scene
        .stand_in
        .control()
        .until("the control attached", |report| !report.upgrades.is_empty())
        .await;
    assert_eq!(
        scene.stand_in.control().report().upgrades[0]
            .authorization
            .as_deref(),
        Some(format!("Bearer {PHONE_TOKEN_REFRESHED}").as_str())
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A device whose account is not the one the call was started under finds the service has no such
/// call for it: the call is ended in full (the media, the host's grant, the service), the person
/// is told why in words, and a warning stands before the next start without blocking it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_of_another_account_ends_the_call_and_a_warning_stands_before_the_next() {
    let mut scene = scene().await;
    scene.stand_in.treat_as_another_account(PHONE_TOKEN);
    assert!(problems_of(&scene.state()).is_empty());

    let started = scene.start().await;
    assert!(started["value"]["outcome"]["started"].is_object());

    // The device is busy with a call until it has finished ending it: it says so by what it is
    // doing, and another start is refused until then.
    let ended = scene
        .state_where("a call that ended", |state| {
            state["ended"]["cause"] == "no_such_call" && state["setting_up"] == false
        })
        .await;
    assert_eq!(ended["running"], false);
    assert!(
        ended["ended"]["words"]
            .as_str()
            .is_some_and(|words| words.contains("no such call")),
        "{ended}"
    );
    assert_eq!(ended["ended"]["host"]["kind"], "revoked");
    assert!(scene.platform.count("stop") >= 1);
    assert_eq!(
        scene.stand_in.count("/api/voice/sessions/call-1/close"),
        1,
        "the host closed the call at the service"
    );
    assert!(
        problem_words(&scene.state(), "no_such_call")
            .iter()
            .any(|words| words.contains("no such call")),
        "the problem stands: {}",
        scene.state()
    );

    // It does not block a start: the account is now the call's, and the control attaches.
    scene.stand_in.accept_control_token(PHONE_TOKEN);
    let again = scene.start().await;
    assert!(again["value"]["outcome"]["started"].is_object());
    scene
        .state_where("a control that attached", |state| {
            state["running"] == true
                && state["control"] == "connected"
                && no_problem_but_the_missing_context(state)
        })
        .await;
    scene.stop_host().await;
}

/// The end of a call that the service has no record of is never read without the warning that
/// stands before the next start: a read made when the end is first shown, with the view free,
/// finds both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_end_a_service_without_the_call_causes_is_never_read_without_its_warning() {
    let mut scene = scene().await;
    scene.stand_in.treat_as_another_account(PHONE_TOKEN);
    let prepared = scene.prepared().await;
    scene.open_a_window_at_the_next_end();
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));

    let state = scene.read_in_the_window().await;

    assert_eq!(state["ended"]["cause"], "no_such_call", "{state}");
    assert!(
        problem_words(&state, "no_such_call")
            .iter()
            .any(|words| words.contains("no such call")),
        "the end is shown without its warning: {state}"
    );
    let _ = starting.await;
    scene.stop_host().await;
}

/// A control whose token the service does not accept, after the host created the call, closes the
/// call: the media stops, the host revokes the grant and closes the call at the service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_control_that_is_not_authorised_closes_the_call_the_host_started() {
    let mut scene = scene().await;
    // The service has never been told of the token the phone holds.
    scene.stand_in.forget_control_token(PHONE_TOKEN);

    let started = scene.start().await;
    assert!(started["value"]["outcome"]["started"].is_object());

    let ended = scene
        .state_where("an unauthorised control", |state| {
            state["ended"]["cause"] == "not_authorised"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked");
    assert!(scene.platform.count("stop") >= 1);
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    scene.stop_host().await;
}

/// The notification's stop is native code's own end of the call. No page is looking, and the call
/// is ended in full all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_notifications_stop_ends_the_call_with_no_page() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;

    scene.platform.tell(CallEvent::Ended);

    let ended = scene
        .state_where("the end", |state| state["ended"]["cause"] == "native_ended")
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked");
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    scene
        .state_where("the service's closure", |state| {
            state["ended"]["broker"] == "closed"
        })
        .await;
    scene.stop_host().await;
}

/// KR-REQ-15.14: ending the native session revokes the call's voice grant at once, in the host's own
/// store, whatever the voice service has done about the call. Native code ends the call by itself.
/// The service holds both ways the call is closed at it: the host's close over HTTP and the phone's
/// close over its control, and answers neither. The grant is revoked by the time the host's close
/// has reached the service, so nothing of the call has been finalised when the authority ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_the_native_session_revokes_the_voice_grant_before_the_service_finalises_the_call() {
    let mut scene = scene().await;
    let started = scene.start().await;
    let grant_id: kr_protocol::ids::GrantId = serde_json::from_value(
        started["value"]["outcome"]["started"]["session"]["grant_id"].clone(),
    )
    .expect("the grant the call runs under");
    let revoked_in_the_hosts_store = |scene: &Scene| {
        scene
            .host()
            .controller()
            .sharing()
            .grants()
            .record(grant_id)
            .expect("the store answers")
            .expect("the record is there")
            .revoked_at_ms
            .is_some()
    };
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;
    assert!(
        !revoked_in_the_hosts_store(&scene),
        "the call's grant stands while the call runs"
    );

    scene.stand_in.hold_closes();
    scene.stand_in.control().hold_closures(true);
    scene.platform.tell(CallEvent::Ended);

    // The host has told the service the call is over, with its own token, and the service holds
    // that close; the control's closure is held too, so nothing has been finalised. The grant is
    // revoked all the same.
    let hosts_token = format!("Bearer {}", voice_support::HOST_TOKEN);
    tokio::time::timeout(WATCHDOG, async {
        while !scene.stand_in.seen().iter().any(|request| {
            request.path == "/api/voice/sessions/call-1/close"
                && request.authorization.as_deref() == Some(hosts_token.as_str())
        }) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host told the service the call ended");
    assert!(
        revoked_in_the_hosts_store(&scene),
        "the grant is revoked in the host's store while the service has answered neither close"
    );

    scene.stand_in.control().hold_closures(false);
    scene.stand_in.release_closes();
    let ended = scene
        .state_where("the end", |state| state["ended"]["cause"] == "native_ended")
        .await;
    assert_eq!(ended["running"], false);
    scene.stop_host().await;
}

/// A connection that fails ends the call the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_connection_ends_the_call_with_no_page() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;

    scene.platform.fail_the_connection();

    let ended = scene
        .state_where("the end", |state| {
            state["ended"]["cause"] == "native_failed"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked");
    assert!(scene.platform.count("stop") >= 1);
    assert_eq!(
        ended["ended"]["closed_locally"], true,
        "native code ended the call itself, so its media is stopped: {ended}"
    );
    scene.stop_host().await;
}

/// KR-REQ-15.35: news that was lost can be the end of the call. The device reconciles its state
/// with native code's: it asks what native code holds, and ends the call when it holds none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn news_that_was_lost_is_checked_against_what_native_code_holds() {
    // No sign of life is due for an hour, so only the check of lost news can end this call.
    let timings = Timings {
        tick: Duration::from_secs(3600),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.start().await;
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;

    // The call ends and its end is never heard: a number is skipped.
    let signs_before = scene.platform.count("alive");
    scene.platform.end_without_saying_so();
    scene.platform.lose_some_news();

    let ended = scene
        .state_where("the end", |state| state["ended"]["cause"] == "native_gone")
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked");
    assert!(
        scene.platform.count("held") >= 1,
        "native code was asked what it holds"
    );
    assert_eq!(
        scene.platform.count("alive"),
        signs_before,
        "no sign of life ended it"
    );
    scene.stop_host().await;
}

/// A sign of life that native code answers as a call that has ended ends the call, whether or not
/// its news said so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_of_life_native_code_refuses_as_ended_ends_the_call() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;

    scene.platform.refuse_signs_as(FailureKind::Ended);

    let ended = scene
        .state_where("the end", |state| state["ended"]["cause"] == "native_gone")
        .await;
    assert!(scene.platform.count("alive") >= 1);
    assert_eq!(ended["ended"]["host"]["kind"], "revoked");
    scene.stop_host().await;
}

/// The provider announces a delegation, and this version acts on nothing a person says: the model
/// is told once that nothing was done, whatever the control says again, and the page is given a
/// row that says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delegation_is_answered_to_the_model_that_nothing_was_done_once() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    scene.stand_in.control().announce("d-1", 1200);
    let row = scene
        .state_where("a delegation answered", |state| {
            state["delegations"][0]["told"] == true
        })
        .await;
    assert_eq!(row["delegations"][0]["delegation_id"], "d-1");
    assert_eq!(row["delegations"][0]["state"], "not_done");
    assert_eq!(row["delegations"][0]["offset_ms"], 1200);

    // The control opened again lists the delegation among those announced: it is not answered twice.
    scene.stand_in.control().drop_sockets();
    scene
        .stand_in
        .control()
        .until("a second socket", |report| report.upgrades.len() >= 2)
        .await;
    scene
        .stand_in
        .control()
        .until("the socket attached again", |report| report.open >= 1)
        .await;
    // The news of the second socket is read in order, so once a delegation announced on it is
    // answered the device has read what the socket listed at its attachment, d-1 among it.
    scene.stand_in.control().announce("d-2", 2400);
    scene
        .state_where("the second delegation answered", |state| {
            state["delegations"][1]["told"] == true
        })
        .await;
    let answered = |delegation: &str| {
        scene
            .stand_in
            .control()
            .report()
            .sent
            .iter()
            .filter(|sent| sent.delegation.as_deref() == Some(delegation))
            .count()
    };
    assert_eq!(answered("d-1"), 1, "the model was told once");
    assert_eq!(answered("d-2"), 1);
    assert_eq!(
        scene.state()["delegations"].as_array().map(Vec::len),
        Some(2)
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// KR-REQ-15.17: the provider's acknowledgement of an append proves that the model received it, and
/// nothing that was done or played. The model is told that nothing was done about a delegation, the
/// service admits that commentary as the provider does, and an acknowledgement of a request this
/// device never made claims that an action was performed: no row of the call changes, and nothing
/// shows that audio played.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_providers_acknowledgement_of_what_the_model_was_told_does_not_make_a_request_done() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    scene.stand_in.control().announce("d-1", 1200);
    // The service writes the provider's acknowledgement of what the model was told of d-1 as soon
    // as it has read it, so what the device is sent next comes after the acknowledgement.
    scene
        .stand_in
        .control()
        .until("what the model was told of d-1", |report| {
            report
                .sent
                .iter()
                .any(|sent| sent.delegation.as_deref() == Some("d-1"))
        })
        .await;
    scene.stand_in.control().say(&json!({
        "type": "context_admitted",
        "id": "ctx-unsolicited",
        "note": "The action was performed.",
        "startMs": null,
        "endMs": null,
    }));
    // News is read in the order it was sent: once a second delegation is a row, both
    // acknowledgements have been read.
    scene.stand_in.control().announce("d-2", 2400);
    scene
        .state_where("the second delegation listed", |state| {
            row_of(state, "d-2").is_some()
        })
        .await;

    let state = scene.state();
    for id in ["d-1", "d-2"] {
        let row = row_of(&state, id).expect("the row");
        assert_eq!(row["state"], "not_done", "{id}: {row}");
        assert!(row["cause"].is_null(), "{id}: {row}");
    }
    let told = told_of(&scene, "d-1");
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("Nothing was done"), "{told:?}");
    assert!(
        state.get("first_audio_ms").is_none(),
        "an acknowledgement is no playout: {state}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A delegation the voice service lists when the control attaches was announced before this device
/// was listening, and the service gives no offset for it: the row has none, rather than saying it
/// was asked at the start of the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delegation_listed_when_the_control_attaches_has_no_offset() {
    let mut scene = scene().await;
    scene.stand_in.control().list(vec!["d-0".to_owned()]);
    scene.start().await;

    let row = scene
        .state_where("the listed delegation answered", |state| {
            state["delegations"][0]["told"] == true
        })
        .await;

    assert_eq!(row["delegations"][0]["delegation_id"], "d-0");
    assert!(row["delegations"][0]["offset_ms"].is_null(), "{row}");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// KR-REQ-15.35: muting the microphone is native code's, and the service is told as advice to the
/// provider. Silencing the model's voice is native code's alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn muting_the_microphone_silences_it_here_and_tells_the_service() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    let muted = scene
        .call(
            "voice_set_muted",
            json!({ "what": "microphone", "muted": true }),
        )
        .expect("the microphone is muted");
    assert_eq!(muted["capture"], "muted_by_person");
    assert!(
        scene
            .platform
            .commands()
            .contains(&"mute:Microphone:true".to_owned())
    );
    scene
        .stand_in
        .control()
        .until("the service was told", |report| {
            report
                .frames
                .iter()
                .any(|frame| frame.contains(r#""command":"mute""#))
        })
        .await;

    let silenced = scene
        .call(
            "voice_set_muted",
            json!({ "what": "playback", "muted": true }),
        )
        .expect("the voice is silenced");
    assert_eq!(silenced["playing"], false);
    let tellings = commands_sent(&scene);
    assert_eq!(
        tellings
            .iter()
            .filter(|command| command.as_str() == "mute")
            .count(),
        1,
        "only the microphone's mute is advice to the provider: {tellings:?}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// KR-REQ-15.35: a mute made from one of the phone's own controls, the lock screen or the
/// notification, is told to the service as the page's is, in order: the service ends up told the
/// newest state whichever control changed it last, and is not told what it already holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mute_from_the_phones_own_controls_is_told_to_the_service_in_order() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let told = |scene: &Scene| -> Vec<String> {
        commands_sent(scene)
            .into_iter()
            .filter(|command| command == "mute" || command == "unmute")
            .collect()
    };

    scene.platform.mute_from_a_remote(true);
    scene
        .stand_in
        .control()
        .until("the service was told of the remote mute", |report| {
            report
                .frames
                .iter()
                .any(|frame| frame.contains(r#""command":"mute""#))
        })
        .await;
    scene
        .state_where("a muted microphone", |state| {
            state["capture"] == "muted_by_person"
        })
        .await;

    // The page unmutes, and then a remote mutes again: the service is told each change once.
    scene
        .call(
            "voice_set_muted",
            json!({ "what": "microphone", "muted": false }),
        )
        .expect("the microphone is unmuted");
    scene
        .stand_in
        .control()
        .until("the service was told of the unmute", |report| {
            report
                .frames
                .iter()
                .any(|frame| frame.contains(r#""command":"unmute""#))
        })
        .await;
    scene.platform.mute_from_a_remote(true);
    scene
        .stand_in
        .control()
        .until("the service was told of the second mute", |report| {
            report
                .frames
                .iter()
                .filter(|frame| frame.contains(r#""command":"mute""#))
                .count()
                == 2
        })
        .await;
    // Playback is native code's alone and a repeat of the same state tells nothing.
    scene
        .call(
            "voice_set_muted",
            json!({ "what": "playback", "muted": true }),
        )
        .expect("the voice is silenced");
    scene.platform.mute_from_a_remote(true);

    // A remote unmute after the page's mute: the service ends told unmuted.
    scene.platform.mute_from_a_remote(false);
    scene
        .stand_in
        .control()
        .until("the service was told of the last unmute", |report| {
            report
                .frames
                .iter()
                .filter(|frame| frame.contains(r#""command":"unmute""#))
                .count()
                == 2
        })
        .await;
    assert_eq!(
        told(&scene),
        ["mute", "unmute", "mute", "unmute"],
        "each change is told once, in order"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// KR-PERF-010: the first audio played out of the device is the call's figure, taken from the start
/// of the call to the device's receipt of the news, kept for the first and no later one, and not
/// drawn on the screen; a call that has played nothing has none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_audio_played_out_is_the_calls_figure_and_only_the_first() {
    // No sign of life is asked for during the case, so that only native code's news writes the
    // view and the later state it reads is the news that comes after the second playout.
    let timings = Timings {
        tick: Duration::from_secs(3600),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.start().await;
    let running = scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    assert!(
        running.get("first_audio_ms").is_none(),
        "a call that has played nothing has no figure: {running}"
    );

    scene.platform.tell(CallEvent::Playout);
    let first = scene
        .state_where("the figure", |state| state["first_audio_ms"].is_u64())
        .await;
    let figure = first["first_audio_ms"].as_u64().expect("a figure");

    // A later figure would be at least this much more, so a figure that moved cannot read as equal.
    tokio::time::sleep(Duration::from_millis(25)).await;
    scene.platform.tell(CallEvent::Playout);
    // Native code's news reaches the owner in the order it was told, so once a state that changes
    // the view is read, the second playout before it has been handled too.
    scene.platform.tell(CallEvent::Capture {
        state: CaptureState::Interrupted,
    });
    scene
        .state_where("the later news read", |state| {
            state["capture"] == "interrupted"
        })
        .await;
    assert_eq!(
        scene.state()["first_audio_ms"].as_u64(),
        Some(figure),
        "a later playout does not move the figure"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// KR-REQ-15.35 and KR-REQ-15.36: what the system does to capture in the middle of a call, a phone
/// call, a route change, a suspension of the application's audio or a microphone that is gone, is
/// native code's news. The signs of life are held off for the whole case, so the news is the only
/// way the screen can learn of it: the call tells each state as the system said it, nothing of it
/// ends the call, and capture coming back is told the same way, so a person reads what the
/// microphone is doing. This is the displayed half of the row; the refusal of an authority claim
/// has no caller yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_systems_changes_to_capture_are_told_and_do_not_end_the_call() {
    let timings = Timings {
        tick: Duration::from_secs(3600),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    for (state, word) in [
        (CaptureState::Interrupted, "interrupted"),
        (CaptureState::RouteChanging, "route_changing"),
        (CaptureState::SuspendedBySystem, "suspended_by_system"),
        (CaptureState::Unavailable, "unavailable"),
        (CaptureState::Capturing, "capturing"),
    ] {
        scene.platform.tell(CallEvent::Capture { state });
        let told = scene
            .state_where(word, |view| view["capture"] == word)
            .await;
        assert_eq!(
            told["running"], true,
            "{word} does not end the call: {told}"
        );
        assert_eq!(told["ended"], serde_json::Value::Null, "{told}");
    }
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The marker a capture proof puts in the news is no state of the call: the owner reads it and
/// neither shows nor ends anything for it, and the news behind it is handled in order. The proof
/// itself is native code's record, answered with the marker's number.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_barrier_in_the_news_changes_nothing_the_owner_shows() {
    let timings = Timings {
        tick: Duration::from_secs(3600),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let call = scene.platform.held_call().expect("a call is held");
    let before = scene
        .platform
        .capture_proof(&call, false)
        .await
        .expect("a proof");
    assert_eq!(before.barrier, None);
    assert_eq!((before.openings, before.breaks), (1, 0), "{before:?}");

    let proof = scene
        .platform
        .capture_proof(&call, true)
        .await
        .expect("a proof");
    assert_eq!(proof.call, call);
    assert_eq!(proof.barrier, Some(1));
    scene.platform.show_a_gap_in_progress();
    let broken = scene
        .platform
        .capture_proof(&call, true)
        .await
        .expect("a proof");
    assert_eq!(broken.barrier, Some(2));
    assert_eq!(broken.breaks, 1, "{broken:?}");

    // The owner handles the news in order, so once this state is read both markers before it were.
    scene.platform.tell(CallEvent::Capture {
        state: CaptureState::Interrupted,
    });
    let told = scene
        .state_where("the news after the markers", |view| {
            view["capture"] == "interrupted"
        })
        .await;
    assert_eq!(told["running"], true, "{told}");
    assert_eq!(told["ended"], serde_json::Value::Null, "{told}");
    let after = scene
        .platform
        .capture_proof(&call, false)
        .await
        .expect("a proof");
    assert_eq!(after.state, CaptureState::Interrupted);
    assert_eq!(
        after.breaks, 2,
        "an interruption after a gap is a second break: {after:?}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A call native code makes after another has ended starts with an empty record: the openings, the
/// breaks and the markers of the earlier call are not the later call's.
#[tokio::test]
async fn a_second_call_starts_with_an_empty_capture_record() {
    let platform = ScriptedCalls::new();
    let first = platform.open().await.expect("a call");
    assert!(
        platform
            .permit(&first.call, "voice-session-1", 1)
            .await
            .expect("a permit")
    );
    platform
        .mute(&first.call, Mute::Microphone, true)
        .await
        .expect("a mute");
    platform.show_a_gap_in_progress();
    let earlier = platform
        .capture_proof(&first.call, true)
        .await
        .expect("a proof");
    assert_eq!(
        (earlier.openings, earlier.breaks, earlier.barrier),
        (1, 2, Some(1))
    );
    platform.stop(&first.call).await.expect("a stop");

    let second = platform.open().await.expect("a second call");
    let later = platform
        .capture_proof(&second.call, true)
        .await
        .expect("a proof");

    assert_eq!(
        (later.openings, later.breaks, later.barrier),
        (0, 0, Some(1)),
        "{later:?}"
    );
    assert!(!later.opened);
}

/// KR-REQ-15.02: a voice call is not a shell session. The call is made over a session a worker
/// really runs, which the host reads for the call; hanging up ends the call and the host revokes
/// its grant, and the session is still live afterwards, as it was while the call ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hanging_up_a_call_leaves_the_terminal_session_it_was_made_over_running() {
    let mut scene = scene_built(
        quick(),
        Some(phone_grant(PHONE_TOKEN, 3600)),
        None,
        HttpDeadlines::default(),
        1,
    )
    .await;
    let session_id = scene.workers[0].session_id;
    let started = scene.start().await;
    assert_eq!(
        started["value"]["outcome"]["started"]["session"]["session_ids"],
        json!([session_id.to_string()]),
        "the call is made over the session the worker runs: {started}"
    );
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;
    assert_eq!(
        scene.state_of(session_id).await,
        kr_protocol::session::SessionState::Live
    );

    let closed = scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the hang-up is answered");
    assert_eq!(closed["closed_locally"], true, "{closed}");
    let ended = scene.state();
    assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");

    assert_eq!(
        scene.state_of(session_id).await,
        kr_protocol::session::SessionState::Live,
        "the session the call was made over is still live after the hang-up"
    );
    scene.stop_host().await;
}

/// KR-REQ-15.17: the voice service goes down in the middle of a call. The loss does not end the
/// call at once, and the microphone's mute and the voice's silence are native code's own: both
/// take effect with no service to tell, and the screen reads the control as unreachable rather
/// than the call as over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_goes_down_in_the_call_leaves_mute_and_silence_with_native_code() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    scene.stand_in.go_down();
    let lost = scene
        .state_where("a control that cannot be reached", |state| {
            state["control"] == "unreachable"
        })
        .await;
    assert_eq!(
        lost["running"], true,
        "the loss does not end the call: {lost}"
    );
    assert_eq!(lost["ended"], serde_json::Value::Null, "{lost}");

    let muted = scene
        .call(
            "voice_set_muted",
            json!({ "what": "microphone", "muted": true }),
        )
        .expect("the microphone is muted with no service to tell");
    assert_eq!(muted["capture"], "muted_by_person", "{muted}");
    assert!(
        scene
            .platform
            .commands()
            .contains(&"mute:Microphone:true".to_owned()),
        "native code was told to mute: {:?}",
        scene.platform.commands()
    );
    let silenced = scene
        .call(
            "voice_set_muted",
            json!({ "what": "playback", "muted": true }),
        )
        .expect("the voice is silenced with no service to tell");
    assert_eq!(silenced["playing"], false, "{silenced}");

    let after = scene.state();
    assert_eq!(after["running"], true, "{after}");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// KR-REQ-15.17: the voice service is down when the person hangs up. The hang-up is answered with
/// the media stopped and the host's grant revoked in its own store, and the host's answer says it
/// could not tell the service. What the service later confirms is reported by the cases that have
/// a service hold or refuse the close.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_is_down_at_the_hang_up_still_stops_the_media_and_revokes_the_grant() {
    let mut scene = scene().await;
    let started = scene.start().await;
    let grant_id: kr_protocol::ids::GrantId = serde_json::from_value(
        started["value"]["outcome"]["started"]["session"]["grant_id"].clone(),
    )
    .expect("the grant the call runs under");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    scene.stand_in.go_down();
    scene
        .state_where("a control that cannot be reached", |state| {
            state["control"] == "unreachable"
        })
        .await;
    // A call the voice service controls has no final status at the host: the stop that answers a
    // revoked grant with nothing confirmed asks the host nothing more.
    let controls_before = scene.link.sent(HostMethod::VoiceControl);
    let closed = scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the hang-up is answered");
    assert_eq!(closed["closed_locally"], true, "{closed}");
    assert_eq!(
        scene.link.sent(HostMethod::VoiceControl),
        controls_before,
        "no look for a final status is made for a call the voice service controls"
    );

    assert!(
        scene.platform.commands().contains(&"stop".to_owned()),
        "native code stopped the media: {:?}",
        scene.platform.commands()
    );
    let revoked = scene
        .host()
        .controller()
        .sharing()
        .grants()
        .record(grant_id)
        .expect("the store answers")
        .expect("the record is there")
        .revoked_at_ms
        .is_some();
    assert!(revoked, "the grant is revoked in the host's store");
    let state = scene.state();
    assert_eq!(state["running"], false, "{state}");
    assert_eq!(state["ended"]["host"]["kind"], "revoked", "{state}");
    assert_eq!(
        state["ended"]["host"]["broker_notified"], false,
        "the host could not tell the service: {state}"
    );
    scene.stop_host().await;
}

/// KR-REQ-15.17: the voice service is down when the person presses start. Its port is closed, so the
/// host's request to create the call was never carried out: the person is told in the host's
/// words, native code's media is stopped, nothing is owed and no call stands at the service, and
/// the device is free for a start once the service is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_service_that_is_down_at_the_start_starts_no_call_and_the_next_start_runs() {
    let mut scene = scene().await;
    let prepared = scene.prepared().await;
    scene.stand_in.refuse_connections().await;

    let answer = scene.call("voice_start", scene.start_request(&prepared));

    let state = scene.state();
    assert_eq!(state["running"], false, "{answer:?} {state}");
    assert_eq!(state["ended"]["cause"], "not_started", "{answer:?} {state}");
    assert!(
        state["ended"]["words"]
            .as_str()
            .is_some_and(|words| !words.is_empty()),
        "{state}"
    );
    assert!(state["session"].is_null(), "no call is named: {state}");
    assert!(
        state["owed"].as_array().is_some_and(Vec::is_empty),
        "nothing is owed: {state}"
    );
    assert!(
        scene.platform.commands().contains(&"stop".to_owned()),
        "native code stopped the media: {:?}",
        scene.platform.commands()
    );
    assert!(!scene.platform.holds_a_call(), "native code holds nothing");
    assert_eq!(scene.stand_in.count("/api/voice/sessions"), 0);

    scene.stand_in.come_up().await;
    let started = scene.start().await;
    assert!(
        started["value"]["outcome"]["started"]["session"]["voice_session_id"].is_string(),
        "{started}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// KR-REQ-15.17: the voice service is gone after the host made the call and before the control has
/// attached. The control says it is opening a socket, then that the service is unreachable, as
/// soon as an attempt fails and not when its window ends; the call goes on, the microphone's mute
/// and the voice's silence take effect with no service to tell, and the hang-up stops the media and
/// revokes the grant in the host's store without waiting for the service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_is_gone_before_the_control_attaches_is_told_and_leaves_the_call_with_this_device()
 {
    let mut scene = scene().await;
    scene.stand_in.hold_upgrades();
    let started = scene.start().await;
    let grant_id: kr_protocol::ids::GrantId = serde_json::from_value(
        started["value"]["outcome"]["started"]["session"]["grant_id"].clone(),
    )
    .expect("the grant the call runs under");
    scene.stand_in.until_upgrade_attempts(1).await;

    let opening = scene.state();
    assert_eq!(opening["control"], "connecting", "{opening}");
    assert_eq!(opening["running"], true, "{opening}");
    assert!(
        scene.stand_in.control().report().upgrades.is_empty(),
        "no socket has been served"
    );

    scene.stand_in.go_down();
    scene.stand_in.release_upgrades();
    let lost = scene
        .state_where("a control that cannot be reached", |state| {
            state["control"] == "unreachable"
        })
        .await;
    assert_eq!(
        lost["running"], true,
        "the loss does not end the call: {lost}"
    );
    assert_eq!(lost["ended"], serde_json::Value::Null, "{lost}");

    let muted = scene
        .call(
            "voice_set_muted",
            json!({ "what": "microphone", "muted": true }),
        )
        .expect("the microphone is muted with no service to tell");
    assert_eq!(muted["capture"], "muted_by_person", "{muted}");
    let silenced = scene
        .call(
            "voice_set_muted",
            json!({ "what": "playback", "muted": true }),
        )
        .expect("the voice is silenced with no service to tell");
    assert_eq!(silenced["playing"], false, "{silenced}");

    let closed = scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the hang-up is answered");
    assert_eq!(closed["closed_locally"], true, "{closed}");
    assert!(
        scene.platform.commands().contains(&"stop".to_owned()),
        "native code stopped the media: {:?}",
        scene.platform.commands()
    );
    let revoked = scene
        .host()
        .controller()
        .sharing()
        .grants()
        .record(grant_id)
        .expect("the store answers")
        .expect("the record is there")
        .revoked_at_ms
        .is_some();
    assert!(revoked, "the grant is revoked in the host's store");
    let ended = scene
        .state_where("the service's part settled", |state| {
            state["ended"]["broker"] != "pending"
        })
        .await;
    assert_eq!(ended["ended"]["broker"], "not_confirmed", "{ended}");
    assert_eq!(
        ended["ended"]["host"]["broker_notified"], false,
        "the host could not tell the service: {ended}"
    );
    scene.stop_host().await;
}

/// The host decides where a call's control is, and the account's token goes only where the
/// account is signed in. A host that names another service gets none: no socket is opened at the
/// service it named, the call is ended in full, and the person is told why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_names_another_voice_service_gets_no_token() {
    // The phone's account is signed in at a service that is not the one the host names.
    let mut scene = scene_with(
        quick(),
        Some(phone_grant(PHONE_TOKEN, 3600)),
        Some("http://127.0.0.1:9"),
    )
    .await;
    let prepared = scene.prepared().await;

    let refused = scene
        .call("voice_start", scene.start_request(&prepared))
        .expect_err("the call cannot be controlled at the service the host named");

    assert!(
        refused["message"]
            .as_str()
            .is_some_and(|words| words.contains("voice service other than")),
        "{refused}"
    );
    assert!(
        scene.stand_in.control().report().upgrades.is_empty()
            && scene.stand_in.upgrades_turned_away() == 0,
        "no socket was opened at the service the host named"
    );
    let ended = scene
        .state_where("the end", |state| {
            state["ended"]["cause"] == "foreign_service"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked");
    assert!(scene.platform.count("stop") >= 1);
    assert_eq!(
        scene.stand_in.count("/api/voice/sessions/call-1/close"),
        1,
        "the host closed the call it created"
    );
    scene.stop_host().await;
}

/// The host is asked to revoke while native code is still stopping the media: its revocation is not
/// held behind the stop, and the stop is not held behind the host. The service has been told the
/// call is over while native code has not returned, and the person's answer comes when both are
/// done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hosts_revocation_does_not_wait_for_native_code_to_stop_the_media() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;
    scene.platform.hold("stop");
    let _holding = scene.platform.release_when_done("stop");

    let stopping = scene
        .phone
        .companion
        .start_call("voice_stop", json!({ "voiceSessionId": null }));
    tokio::time::timeout(WATCHDOG, async {
        while scene.stand_in.count("/api/voice/sessions/call-1/close") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host revoked and told the service while native code was still stopping");
    assert!(
        !stopping.is_finished(),
        "native code has not returned from its stop"
    );

    scene.platform.release("stop");
    let closure = stopping
        .await
        .expect("the stop ran")
        .expect("the call ends");
    assert_eq!(closure["closed_locally"], true);
    assert_eq!(closure["fence"]["kind"], "not_owed");
    scene.stop_host().await;
}

/// Native code that does not return from a stop never holds the host's revocation: the host is
/// asked all the same, and the person is told that the media may not have stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_native_code_never_returns_does_not_hold_the_revocation() {
    let timings = Timings {
        local_within: Duration::from_millis(300),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.start().await;
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;
    scene.platform.never_return_from_a_stop();

    let closure = scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the call ends");

    assert_eq!(
        closure["closed_locally"], false,
        "native code did not return"
    );
    assert_eq!(
        closure["fence"]["kind"], "not_owed",
        "the host revoked the grant"
    );
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    scene.stop_host().await;
}

/// KR-REQ-15.35: a page that is loaded again, as on resume, holds nothing of the call it left and
/// finds it where it is kept: the state names the call, and a stop that names none ends the call
/// this device holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_that_is_loaded_again_finds_the_call_and_ends_it() {
    let mut scene = scene().await;
    let started = scene.start().await;
    let voice_session_id =
        started["value"]["outcome"]["started"]["session"]["voice_session_id"].clone();

    // A page that starts anew asks what the device holds.
    let found = scene.state();
    assert_eq!(found["running"], true);
    assert_eq!(found["session"]["voice_session_id"], voice_session_id);
    assert_eq!(found["session"]["answer_sdp"], "");

    let closure = scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the call ends");
    assert_eq!(closure["closed_locally"], true);
    assert_eq!(scene.state()["running"], false);
    scene.stop_host().await;
}

/// Native code that stops answering the owner's signs of life is not holding a call the owner can
/// still end: after a few signs unanswered the call is ended, with the host asked to revoke.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_code_that_stops_answering_ends_the_call() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;

    scene.platform.refuse_signs_as(FailureKind::Unavailable);

    let ended = scene
        .state_where("the end", |state| {
            state["ended"]["cause"] == "native_silent"
        })
        .await;
    assert!(scene.platform.count("alive") >= 3);
    assert_eq!(ended["ended"]["host"]["kind"], "revoked");
    scene.stop_host().await;
}

/// The account is signed out during the call: the call is not carried on under no account, and is
/// ended in full.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signing_out_during_a_call_ends_it() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;

    scene
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await
        .expect("the phone signs out")
        .expect("a check that always stands");

    let ended = scene
        .state_where("the end", |state| {
            state["ended"]["cause"] == "account_changed"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked");
    assert!(scene.platform.count("stop") >= 1);
    scene.stop_host().await;
}

/// The host connection is lost during the call. The call goes on, and the model is told by a fixed
/// sentence. When a connection to the host is made again, the host's refusal to say that the call
/// is still its own (this one names a session the host never held) is not taken for its return:
/// the screen is told so in words, still says the host is lost, and the model is told nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_is_lost_is_told_to_the_model_and_a_refusal_is_not_its_return() {
    let mut scene = scene().await;
    // The page is told the control is connected as the device queues the sentence for the model,
    // and the service takes its time over it: the sentence is waited for, not looked for.
    scene.stand_in.control().hold_requests(true);
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let instructions = |scene: &Scene| {
        scene
            .stand_in
            .control()
            .report()
            .sent
            .iter()
            .filter(|sent| sent.command == "instructions")
            .count()
    };
    scene.stand_in.control().hold_requests(false);
    scene
        .stand_in
        .control()
        .until("the sentence for what this version does", |report| {
            report
                .sent
                .iter()
                .any(|sent| sent.command == "instructions")
        })
        .await;
    assert_eq!(instructions(&scene), 1, "told once what this version does");
    // A call over a session the host does not run was not given its context: the call meets that
    // problem before the host is lost.
    let before = scene
        .state_where("the missing context", |state| {
            !problem_words(state, "opening_context").is_empty()
        })
        .await;
    let missing = problem_words(&before, "opening_context");

    // The connection to the host ends.
    scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("a connection")
        .session()
        .close();

    scene
        .stand_in
        .control()
        .until("the sentence for a lost host", |report| {
            report
                .sent
                .iter()
                .filter(|sent| sent.command == "instructions")
                .count()
                >= 2
        })
        .await;
    let refused = scene
        .state_where("the host's refusal beside the missing context", |state| {
            !problem_words(state, "host_path").is_empty()
                && !problem_words(state, "opening_context").is_empty()
        })
        .await;
    assert_eq!(refused["host"], "lost", "a refusal is not a return");
    // The host's refusal is another problem the call met, kept beside the missing context and not
    // in its place.
    assert_eq!(
        problem_words(&refused, "opening_context"),
        missing,
        "the earlier problem stays as it was: {refused}"
    );
    assert_eq!(refused["running"], true, "the call went on");
    assert_eq!(
        instructions(&scene),
        2,
        "the model was told once of the loss"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The host connection is lost during the call, and the first check of the host path finds the
/// connection refused at its admission: the call says why, in the host's words. The next check opens
/// a connection and its context read is lost: the call says what that check came to, that the host
/// could not be reached, and not that the connection was not opened.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_of_the_host_path_that_does_not_reach_the_host_says_so_in_place_of_an_earlier_one()
{
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;

    scene
        .link
        .refuse_the_connection(Some(kr_protocol::error::ErrorCode::PermissionDenied));
    scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("a connection")
        .session()
        .close();
    let refused = scene
        .state_where("the connection that was not opened", |state| {
            problem_words(state, "host_path").iter().any(|words| {
                words.contains("The connection to the host was not opened")
                    && words.contains("the host refused the connection")
            })
        })
        .await;
    assert_eq!(refused["host"], "lost");

    // The next check opens a connection, and the answer to its context read is lost.
    scene.link.refuse_the_connection(None);
    scene
        .link
        .lose_the_answer_to(Some(HostMethod::VoiceContext));
    let replaced = scene
        .state_where("what the later check came to", |state| {
            problem_words(state, "host_path")
                .iter()
                .any(|words| words.contains("could not be reached"))
        })
        .await;
    assert!(
        !problem_words(&replaced, "host_path")
            .iter()
            .any(|words| words.contains("was not opened")),
        "the earlier check's words do not stand: {replaced}"
    );
    assert_eq!(replaced["host"], "lost", "the host is not known to be back");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A page that names the call while it is still being set up reaches the call's owner: the call is
/// given up before native code is permitted, and the media never carries the person's voice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_names_the_call_during_its_setup_ends_that_call() {
    let mut scene = scene().await;
    let prepared = scene.prepared().await;
    scene.platform.hold("permit");
    let _holding = scene.platform.release_when_done("permit");
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    tokio::time::timeout(WATCHDOG, async {
        while scene.platform.count("permit") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("native code was asked to permit the call");

    // The host has created the call, and the screen can read which call it is.
    let setting_up = scene.state();
    let voice_session_id = setting_up["session"]["voice_session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the state names the call being set up: {setting_up}"))
        .to_owned();
    assert_eq!(setting_up["running"], false, "{setting_up}");

    let closure = scene
        .call("voice_stop", json!({ "voiceSessionId": voice_session_id }))
        .expect("the call is given up");

    assert_eq!(closure["closed_locally"], true);
    assert_eq!(
        closure["fence"]["kind"], "not_owed",
        "the host revoked: {closure}"
    );
    assert!(scene.platform.permitted_for().is_none(), "never permitted");
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    let refused = starting
        .await
        .expect("the start ran")
        .expect_err("a call given up is not a call started");
    assert_eq!(refused["code"], "RESOURCE_UNAVAILABLE", "{refused}");
    assert_eq!(scene.state()["running"], false);
    scene.platform.release("permit");
    scene.stop_host().await;
}

/// A stop that names a call this device does not hold is the host's to answer: it ends nothing of
/// the call that is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_names_another_call_ends_nothing_that_is_held() {
    let mut scene = scene().await;
    scene.start().await;
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;

    let other = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid()).to_string();
    let closure = scene
        .call("voice_stop", json!({ "voiceSessionId": other }))
        .expect("the host is asked about the call it was named");

    assert_eq!(closure["closed_locally"], false);
    // The host holds no call of this device by that name, and says so as that: not as a failure
    // to stop and not as a fence.
    assert_eq!(closure["not_held"], true, "{closure}");
    assert_eq!(
        closure["host_failure"],
        serde_json::Value::Null,
        "{closure}"
    );
    assert_eq!(scene.state()["running"], true, "the held call goes on");
    assert_eq!(scene.platform.count("stop"), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// Timings for a start whose answer is cut at once, so the device asks again.
/// A screen that is loaded again while the device is making a call, before the host has said
/// whether it made one, finds a device that is setting a call up, with no call to name. The screen
/// ends what the device is making without naming it: the media stops and the stop is answered at
/// once, while the host is still answering the start, and the call the host then turns out to have
/// made is ended in full.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_screen_loaded_again_while_a_call_is_being_made_finds_it_and_ends_it() {
    let timings = Timings {
        host_within: Duration::from_secs(3),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.platform.hold("open");
    let _holding = scene.platform.release_when_done("open");
    scene.stand_in.hold_creations();
    let prepared = scene.prepared().await;
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    tokio::time::timeout(WATCHDOG, async {
        while scene.platform.count("open") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("native code was asked to open the call");

    // The microphone question is still being asked: nothing runs, and there is no call to name.
    let asking = scene.state();
    assert_eq!(asking["setting_up"], true, "{asking}");
    assert_eq!(asking["running"], false, "{asking}");
    assert!(asking["session"].is_null(), "{asking}");

    scene.platform.release("open");
    tokio::time::timeout(WATCHDOG, async {
        while scene.stand_in.count("/api/voice/sessions") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host asked the service for the call");
    let waiting = scene.state();
    assert_eq!(waiting["setting_up"], true, "{waiting}");
    assert_eq!(
        waiting["ending"], false,
        "nothing is being ended yet: {waiting}"
    );
    assert!(
        waiting["session"].is_null(),
        "the host has not said whether it made a call: {waiting}"
    );

    let closure = tokio::time::timeout(
        WATCHDOG,
        scene
            .phone
            .companion
            .start_call("voice_stop", json!({ "voiceSessionId": null })),
    )
    .await
    .expect("the stop is answered while the host is still answering the start")
    .expect("the stop ran")
    .expect("the stop is answered");
    assert_eq!(closure["closed_locally"], true, "{closure}");
    assert!(scene.platform.count("stop") >= 1, "the media stopped");
    // The device is still busy with the call the host may have made, and says it is ending it: a
    // screen loaded now offers no start and no second end, and a second end is told why.
    let ending = scene.state();
    assert_eq!(ending["setting_up"], true, "{ending}");
    assert_eq!(ending["ending"], true, "{ending}");
    let again = scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect_err("there is nothing more to ask of a call that is being ended");
    assert!(
        again["message"]
            .as_str()
            .is_some_and(|words| words.contains("already ending")),
        "{again}"
    );

    // The host finishes the call it was making, and the call is ended in full.
    scene.stand_in.release_creations();
    starting
        .await
        .expect("the start ran")
        .expect_err("a call given up is not a call started");
    let ended = scene
        .state_where("the call the host made, ended", |state| {
            state["setting_up"] == false && state["ended"]["host"]["kind"] == "revoked"
        })
        .await;
    assert_eq!(ended["ended"]["cause"], "requested", "{ended}");
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    scene.stop_host().await;
}

/// The device's open fails after native code made the call, and the person's stop was already
/// waiting. The stop is told what became of the media: native code did not return from its stop, so
/// the media is not known to be stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_waiting_during_a_failed_open_is_told_whether_the_media_stopped() {
    let timings = Timings {
        local_within: Duration::from_millis(1500),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.platform.hold("open");
    let _holding = scene.platform.release_when_done("open");
    scene.platform.fail_the_open_after_making_the_call();
    scene.platform.never_return_from_a_stop();
    let prepared = scene.prepared().await;
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    tokio::time::timeout(WATCHDOG, async {
        while scene.platform.count("open") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("native code was asked to open the call");

    // The open fails; the owner stops what native code made, and that stop does not return.
    scene.platform.release("open");
    tokio::time::timeout(WATCHDOG, async {
        while scene.platform.count("stop") == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the owner stopped the call native code made");
    let closure = tokio::time::timeout(
        WATCHDOG,
        scene
            .phone
            .companion
            .start_call("voice_stop", json!({ "voiceSessionId": null })),
    )
    .await
    .expect("the stop is answered")
    .expect("the stop ran")
    .expect("the stop is answered");

    assert_eq!(
        closure["closed_locally"], false,
        "native code did not return from its stop: {closure}"
    );
    starting
        .await
        .expect("the start ran")
        .expect_err("a call that could not be opened is not a call started");
    // A screen loaded again finds how the start ended, and that the media is not known to be
    // stopped.
    let state = scene.state();
    assert_eq!(state["ended"]["cause"], "not_started", "{state}");
    assert_eq!(state["ended"]["closed_locally"], false, "{state}");
    scene.stop_host().await;
}

/// The device's open fails after native code made the call, and what native code holds cannot be
/// read, so the call it may hold cannot be stopped. A stop that waited is told the media is not
/// known to be stopped, as it is when native code does not return from its own stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_waiting_during_a_failed_open_whose_state_cannot_be_read_is_told_it_is_unconfirmed()
{
    let mut scene = scene().await;
    scene.platform.hold("open");
    let _holding = scene.platform.release_when_done("open");
    scene.platform.fail_the_open_after_making_the_call();
    scene.platform.fail_reads_of_what_is_held();
    let prepared = scene.prepared().await;
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    tokio::time::timeout(WATCHDOG, async {
        while scene.platform.count("open") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("native code was asked to open the call");
    let stopping = scene
        .phone
        .companion
        .start_call("voice_stop", json!({ "voiceSessionId": null }));
    let calls = scene.phone.companion.app.state::<Calls>();
    let queued = tokio::time::timeout(WATCHDOG, async {
        while !calls.command_waiting() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    scene.platform.release("open");
    assert!(queued.is_ok(), "the stop reached the queue");

    let closure = tokio::time::timeout(WATCHDOG, stopping)
        .await
        .expect("the stop is answered")
        .expect("the stop ran")
        .expect("the stop is answered");

    assert_eq!(
        closure["closed_locally"], false,
        "what native code holds could not be read: {closure}"
    );
    starting
        .await
        .expect("the start ran")
        .expect_err("a call that could not be opened is not a call started");
    scene.stop_host().await;
}

fn asking_again() -> Timings {
    Timings {
        start_within: Duration::ZERO,
        repeat_delays: [Duration::from_millis(20); 3],
        host_within: Duration::from_secs(3),
        ..quick()
    }
}

/// The host's answer to a start is not waited for, as when a connection ends between the host's
/// reading and its answer. The device asks again under the same action, the host answers from what
/// it kept, and the call goes on as the one that was started: one creation at the service, one
/// opening of the call here. The question is held at the writer until the host has answered the
/// start itself, so it is asked only of a host that has finished.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_whose_answer_is_lost_continues_under_the_answer_a_repeat_brings() {
    let timings = Timings {
        // No bound of time decides this case: the start's answer is lost by the test's own control,
        // and the held question is not to give up on the host while the case waits for it.
        start_within: Duration::from_secs(600),
        host_within: Duration::from_secs(600),
        ..asking_again()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    // The answer to the first start is lost, and no other answer is. The question that follows is
    // the second request of the method, and is held.
    scene
        .link
        .lose_only_the_answer_after(0, HostMethod::VoiceStart);
    scene.link.hold_request_after(1, HostMethod::VoiceStart);
    let prepared = scene.prepared().await;

    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    scene.link.until_request_held().await;
    scene
        .link
        .until_the_host_answers(1, HostMethod::VoiceStart)
        .await;
    assert_eq!(
        scene.link.sent(HostMethod::VoiceStart),
        1,
        "the question waits for the host's answer to the start"
    );
    scene.link.release_request();
    let started = starting
        .await
        .expect("the start ran")
        .expect("a call starts");

    assert!(
        started["value"]["outcome"]["started"].is_object(),
        "the call the host made is the call that runs: {started}"
    );
    scene
        .state_where("a running call", |state| {
            state["running"] == true && state["control"] == "connected"
        })
        .await;
    assert_eq!(scene.stand_in.count("/api/voice/sessions"), 1);
    assert_eq!(scene.platform.count("open"), 1);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The host never says whether it made the call. The person is told so, with the action the start
/// was sent under, the media is stopped, and the revocation the host may be owed stays on the
/// screen after the next call opens, until the moment the call would have closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_the_host_never_answers_is_unknown_and_stays_owed() {
    let timings = Timings {
        // No bound of time decides this case: the host's answers to the first start are lost by
        // the test's own control, its first question is held until the host has finished that
        // start, and the later start's own answer decides what follows.
        start_within: Duration::from_secs(600),
        host_within: Duration::from_secs(600),
        ..asking_again()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.link.lose_the_answer_to(Some(HostMethod::VoiceStart));
    scene.link.hold_request_after(1, HostMethod::VoiceStart);

    let asked_at = now_ms();
    let prepared = scene.prepared().await;
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    scene.link.until_request_held().await;
    scene
        .link
        .until_the_host_answers(1, HostMethod::VoiceStart)
        .await;
    scene.link.release_request();
    let started = starting
        .await
        .expect("the start ran")
        .expect("a call starts");

    assert!(
        started["value"].is_null(),
        "no call was reported: {started}"
    );
    let action_id = started["action_id"]
        .as_str()
        .expect("the start names its action")
        .to_owned();
    let state = scene.state();
    assert_eq!(state["running"], false);
    assert_eq!(state["ended"]["cause"], "start_unknown", "{state}");
    assert_eq!(state["ended"]["closed_locally"], true);
    assert_eq!(state["ended"]["host"]["kind"], "not_told");
    // The service may hold a call this device cannot name, so it is not "not needed".
    assert_eq!(state["ended"]["broker"], "unknown", "{state}");
    assert!(scene.platform.count("stop") >= 1, "the media is stopped");
    assert!(
        !scene.platform.holds_a_call(),
        "native code holds no media after a call that was never made"
    );
    assert!(
        scene
            .call(
                "voice_set_muted",
                json!({ "what": "microphone", "muted": true })
            )
            .is_err(),
        "there is no call to mute"
    );
    assert_eq!(state["owed"][0]["kind"], "start_unknown", "{state}");
    assert_eq!(state["owed"][0]["action_id"], action_id.as_str());
    // The host could still admit the request until its action window ended, which is later than
    // the time it was sent at, so a call it made ends later than a record counted from the send
    // would say: the window's remaining validity (five minutes less the time since it was issued),
    // the call's length and the clock allowance.
    assert!(
        milliseconds(&state["owed"][0]["until_ms"]) >= asked_at + 240_000 + 600_000 + 120_000,
        "{state}"
    );

    // The record outlives the next call's opening: the host has finished the first start, so the
    // later start is answered by the host itself, and its answer is what the case waits for.
    scene.link.lose_the_answer_to(None);
    let prepared = scene.prepared().await;
    let passed = scene
        .call("voice_start", scene.start_request(&prepared))
        .expect("the later start passes the hold");
    assert!(
        passed["value"]["outcome"]["started"].is_object(),
        "{passed}"
    );
    // A later start that passed the host's hold shows that the host read this one's request, but
    // not that it admitted it: the notice is hidden and the start is kept, so a later refusal
    // that names it can still be matched.
    let later = scene.state();
    assert!(
        later["owed"]
            .as_array()
            .expect("the entries")
            .iter()
            .all(|owed| owed["action_id"] != action_id.as_str()),
        "{later}"
    );
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(scene.phone.data.path().join("voice-kept.json")).expect("the kept file"),
    )
    .expect("a file");
    let Some(kept) = file["owed"]
        .as_array()
        .expect("the entries")
        .iter()
        .find(|owed| owed["action_id"] == action_id.as_str())
    else {
        panic!("the unanswered start is kept: {file}");
    };
    assert_eq!(kept["kind"], "start_unanswered", "{file}");
    // A start the host never answered has no lapse: its entry is kept to the largest instant, and a
    // read made at the instant before that still finds it.
    assert_eq!(milliseconds(&kept["until_ms"]), u64::MAX, "{file}");
    let read = Kept::at(scene.phone.data.path())
        .read(u64::MAX - 1)
        .expect("the file reads");
    assert!(
        read.owed.iter().any(|owed| {
            owed.kind == "start_unanswered" && owed.action_id.as_deref() == Some(action_id.as_str())
        }),
        "the unanswered start outlives any clock reading"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A start that names an earlier start is sent only for a start this device keeps for that host.
/// One it does not keep is refused before anything is sent, in words that say so; one it keeps
/// is sent, and when the host passes it the earlier start stays, hidden, and the call runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_names_an_earlier_start_only_when_this_device_keeps_it() {
    let timings = Timings {
        // No bound of time decides this case: the host's answers to the first start are lost by
        // the test's own control, its first question is held until the host has finished that
        // start, and the named start's own answer decides what follows.
        start_within: Duration::from_secs(600),
        host_within: Duration::from_secs(600),
        ..asking_again()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.link.lose_the_answer_to(Some(HostMethod::VoiceStart));
    scene.link.hold_request_after(1, HostMethod::VoiceStart);
    let prepared = scene.prepared().await;
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    scene.link.until_request_held().await;
    scene
        .link
        .until_the_host_answers(1, HostMethod::VoiceStart)
        .await;
    scene.link.release_request();
    let started = starting
        .await
        .expect("the start ran")
        .expect("a call starts");
    let earlier = started["action_id"]
        .as_str()
        .expect("the action")
        .to_owned();
    let prepared = scene.prepared().await;
    let sent = scene.link.sent(HostMethod::VoiceStart);

    let mut unkept = scene.start_request(&prepared);
    unkept["params"]["after_action_id"] = json!("00000000-0000-4000-8000-000000000000");
    let missing = scene
        .call("voice_start", unkept)
        .expect_err("a start cannot name a start this device does not keep");
    assert_eq!(missing["code"], "INVALID_ARGUMENT", "{missing}");
    assert!(
        missing["message"]
            .as_str()
            .is_some_and(|words| words.starts_with("Nothing was sent.")),
        "{missing}"
    );
    assert_eq!(
        scene.link.sent(HostMethod::VoiceStart),
        sent,
        "nothing was sent for the start that named nothing this device keeps"
    );

    scene.link.lose_the_answer_to(None);
    let mut named = scene.start_request(&prepared);
    named["params"]["after_action_id"] = json!(earlier);
    let answered = scene
        .call("voice_start", named)
        .expect("a start that names a kept start is sent");
    assert!(
        answered["value"]["outcome"]["started"].is_object(),
        "{answered}"
    );
    let shown = scene.state();
    assert!(
        shown["owed"]
            .as_array()
            .expect("the entries")
            .iter()
            .all(|owed| owed["action_id"] != earlier.as_str()),
        "{shown}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The reply to a mute is what the call's state shows a person: an earlier start that a later one
/// passed is only kept, so the reply carries no notice for it, and the file keeps the entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_reply_to_a_mute_shows_no_start_that_is_only_kept() {
    let timings = Timings {
        // No bound of time decides this case: the host's answers to the first start are lost by
        // the test's own control, its first question is held until the host has finished that
        // start, and the second start's questions are answered by the host whenever it has
        // finished.
        start_within: Duration::from_secs(600),
        host_within: Duration::from_secs(600),
        ..asking_again()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.link.lose_the_answer_to(Some(HostMethod::VoiceStart));
    scene.link.hold_request_after(1, HostMethod::VoiceStart);
    let prepared = scene.prepared().await;
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    scene.link.until_request_held().await;
    scene
        .link
        .until_the_host_answers(1, HostMethod::VoiceStart)
        .await;
    scene.link.release_request();
    let started = starting
        .await
        .expect("the start ran")
        .expect("a call starts");
    let earlier = started["action_id"]
        .as_str()
        .expect("the action")
        .to_owned();
    assert_eq!(
        scene.state()["ended"]["cause"],
        "start_unknown",
        "the host never said whether it made the first call"
    );
    scene.link.lose_the_answer_to(None);
    let prepared = scene.prepared().await;
    let mut named = scene.start_request(&prepared);
    named["params"]["after_action_id"] = json!(earlier);
    scene
        .call("voice_start", named)
        .expect("a start that names a kept start is sent");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    let muted = scene
        .call(
            "voice_set_muted",
            json!({ "what": "microphone", "muted": true }),
        )
        .expect("the microphone is muted");

    assert!(
        muted["owed"]
            .as_array()
            .expect("the entries")
            .iter()
            .all(|owed| owed["action_id"] != earlier.as_str()),
        "the reply shows a start that is only kept: {muted}"
    );
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(scene.phone.data.path().join("voice-kept.json")).expect("the kept file"),
    )
    .expect("a file");
    assert!(
        file["owed"]
            .as_array()
            .expect("the entries")
            .iter()
            .any(|owed| owed["action_id"] == earlier.as_str()),
        "the earlier start is kept: {file}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A start whose answer is lost leaves its entry in the kept file. The person forgets the host
/// while the file cannot be written, and the process ends before it can be: a device launched over
/// that file shows no notice for the host and removes the entry, because the application's own
/// records of the pairings say the device is no longer paired with it. A launch that asks nothing
/// shows the notice.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_forgotten_while_the_kept_file_cannot_be_written_has_no_start_notice_after_a_relaunch()
 {
    let timings = Timings {
        host_within: Duration::from_millis(300),
        ..asking_again()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.stand_in.hold_creations();
    let started = scene.start().await;
    let action_id = started["action_id"]
        .as_str()
        .expect("the start names its action")
        .to_owned();
    let holds_the_start = |file: &serde_json::Value| {
        file["owed"].as_array().is_some_and(|owed| {
            owed.iter()
                .any(|owed| owed["action_id"] == action_id.as_str())
        })
    };
    kept_file_where(scene.phone.data.path(), holds_the_start).await;
    scene.stand_in.release_creations();
    let reference = scene
        .call("pairing_view", json!({}))
        .expect("the pairing screen")["hosts"][0]["reference"]
        .clone();

    // A directory stands where the file goes, so no write can replace it.
    let file = scene.phone.data.path().join("voice-kept.json");
    let held = scene.phone.data.path().join("voice-kept.held");
    std::fs::rename(&file, &held).expect("the file is put aside");
    std::fs::create_dir(&file).expect("a directory where the file goes");
    scene
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the host is forgotten");
    assert!(file.is_dir(), "the cleanup could not be written");
    // The process ends here: the file the next launch reads is the one this one left.
    std::fs::remove_dir(&file).expect("the directory goes");
    std::fs::rename(&held, &file).expect("the file is back");

    let relaunch = |name: &str| {
        calls_on_phone(
            ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
            service_at(scene.stand_in.origin()),
            quick(),
            Kept::at(copy_of_the_kept_file(scene.phone.data.path(), name)),
        )
    };
    let unasked = relaunch("relaunch-unasked");
    assert!(
        as_read(&unasked.state(None))["owed"]
            .as_array()
            .expect("the entries")
            .iter()
            .any(|owed| owed["action_id"] == action_id.as_str()),
        "the file still holds the start, so a launch that asks nothing shows it"
    );
    let asked = relaunch("relaunch-asked");
    asked.know_pairings(companion_tauri::hosts::pairing_known(
        scene.phone.companion.app.handle().clone(),
    ));
    let state = as_read(&asked.state(None));
    assert!(
        state["owed"]
            .as_array()
            .expect("the entries")
            .iter()
            .all(|owed| owed["action_id"] != action_id.as_str()),
        "the host is no longer paired, so its start is not shown: {state}"
    );
    let kept: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            scene
                .phone
                .data
                .path()
                .join("relaunch-asked")
                .join("voice-kept.json"),
        )
        .expect("the file"),
    )
    .expect("a file");
    assert!(
        !holds_the_start(&kept),
        "and its removal is written: {kept}"
    );
    scene.stop_host().await;
}

/// The person presses stop while the device is still asking the host what became of its start. The
/// media stops at once and the stop is answered, and the device goes on asking: when the host turns
/// out to have made the call, the call is ended in full and the host's grant is revoked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_during_the_repeats_stops_the_media_and_revokes_what_the_repeats_find() {
    let timings = Timings {
        start_within: Duration::ZERO,
        repeat_delays: [
            Duration::from_millis(50),
            Duration::from_millis(50),
            Duration::from_secs(4),
        ],
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.stand_in.hold_creations();
    let prepared = scene.prepared().await;
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    tokio::time::timeout(WATCHDOG, async {
        while scene.stand_in.count("/api/voice/sessions") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host asked the service for the call");

    let closure = scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the stop is answered at once");
    assert_eq!(closure["closed_locally"], true);
    assert!(
        closure["host_failure"].is_object(),
        "the host has not said whether it made the call: {closure}"
    );
    assert!(scene.platform.count("stop") >= 1, "the media stopped");

    // The host finishes the call it was making, and a repeat finds it.
    scene.stand_in.release_creations();
    starting
        .await
        .expect("the start ran")
        .expect_err("a call given up is not a call started");
    let ended = scene
        .state_where("the call the repeats found, ended", |state| {
            state["ended"]["host"]["kind"] == "revoked"
        })
        .await;
    assert_eq!(ended["ended"]["cause"], "requested", "{ended}");
    assert_eq!(ended["ended"]["closed_locally"], true);
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    assert!(scene.platform.permitted_for().is_none(), "never permitted");
    scene.stop_host().await;
}

/// The person forgets the host the call belongs to, while the call runs and the host cannot be
/// reached. This device no longer holds the pairing, so the call is ended, and what it could not
/// tell the host is owed: the grant may be live until the moment the call was to close.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forgetting_the_host_ends_the_call_and_owes_the_revocation() {
    let timings = Timings {
        host_within: Duration::from_secs(3),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    let started = scene.start().await;
    let voice_session_id =
        started["value"]["outcome"]["started"]["session"]["voice_session_id"].clone();
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let reference = scene
        .call("pairing_view", json!({}))
        .expect("the pairing screen")["hosts"][0]["reference"]
        .clone();
    // The voice service confirms the closure late, as a busy one does: the end is reported while the
    // device waits for it, and the closure is shown a moment after.
    scene
        .stand_in
        .control()
        .confirm_closures_after(Duration::from_secs(2));
    // The host goes away, and the person forgets it before it is back.
    scene.stop_host().await;
    scene
        .state_where("a host that is lost", |state| state["host"] == "lost")
        .await;

    scene
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the host is forgotten");

    // The end is shown with what it owes, in one update, while the device is still finishing the
    // call at the service; the call is over when the device holds nothing.
    let ended = scene
        .state_where("the end", |state| {
            state["ended"]["cause"] == "host_forgotten" && state["setting_up"] == false
        })
        .await;
    assert_eq!(ended["running"], false);
    assert!(scene.platform.count("stop") >= 1);
    assert_eq!(ended["ended"]["host"]["kind"], "not_told", "{ended}");
    assert_eq!(ended["owed"][0]["kind"], "revocation", "{ended}");
    assert_eq!(
        ended["owed"][0]["voice_session_id"], voice_session_id,
        "{ended}"
    );
    // The entry says which host it is owed to, by the reference the page lists that host by.
    assert_eq!(ended["owed"][0]["host_reference"], reference, "{ended}");
    assert!(
        ended["owed"][0]["host_name"]
            .as_str()
            .is_some_and(|name| !name.is_empty()),
        "{ended}"
    );
    // It stands until the moment the host's grant ends by itself, with room for a clock that is not
    // this device's own: the host's closing time is the host's reading.
    let closes = milliseconds(&started["value"]["outcome"]["started"]["session"]["closes_at_ms"]);
    assert_eq!(
        milliseconds(&ended["owed"][0]["until_ms"]),
        closes + 120_000,
        "{ended}"
    );
    // The host cannot tell the voice service, so the device does, by the call's own control. The end
    // is reported while the service's closure is awaited, so the closure is waited for.
    scene
        .state_where("the closure at the service", |state| {
            state["ended"]["broker"] == "closed"
        })
        .await;
    assert!(commands_sent(&scene).contains(&"close".to_owned()));
}

/// The end that the person's forgetting of the host causes is never read without the revocation it
/// owes: a read made when the end is first shown, with the view free, finds both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_end_a_forgotten_host_causes_is_never_shown_without_the_revocation_it_owes() {
    let timings = Timings {
        host_within: Duration::from_secs(3),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let reference = scene
        .call("pairing_view", json!({}))
        .expect("the pairing screen")["hosts"][0]["reference"]
        .clone();
    scene.stop_host().await;
    scene
        .state_where("a host that is lost", |state| state["host"] == "lost")
        .await;

    scene.open_a_window_at_the_next_end();
    scene
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the host is forgotten");

    scene
        .end_with_what_it_owes("host_forgotten", "revocation")
        .await;
}

/// The end of a start the host never answers is never read without the start it owes: a read made
/// when the end is first shown, with the view free, finds both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_end_of_a_start_the_host_never_answers_is_never_shown_without_the_start_it_owes() {
    let timings = Timings {
        host_within: Duration::from_millis(300),
        ..asking_again()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.stand_in.hold_creations();
    let prepared = scene.prepared().await;
    scene.open_a_window_at_the_next_end();
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));

    scene
        .end_with_what_it_owes("start_unknown", "start_unknown")
        .await;

    let _ = starting.await;
    scene.stand_in.release_creations();
    scene.stop_host().await;
}

/// The host created the call, and cannot be told it is over: it is gone before the device finishes
/// setting the call up. The call is ended all the same, the revocation is owed, and the voice
/// service is told over its own route, with the account's token, because nothing else can: no
/// control was opened for the call and the host cannot tell it. KR-REQ-17.14: the close goes
/// through the client of the voice service the application was given, and the application reports
/// the managed inference service as one it holds a client of when the factory it was given makes
/// one, and as one it holds none of when that factory cannot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_the_host_cannot_be_told_about_is_closed_at_the_service_over_its_own_route() {
    let timings = Timings {
        host_within: Duration::from_secs(3),
        ..quick()
    };
    let closed = Arc::new(Mutex::new(Vec::<String>::new()));
    let recording = Arc::clone(&closed);
    let asked = Arc::new(AtomicUsize::new(0));
    let counting = Arc::clone(&asked);
    let failing = Arc::new(AtomicBool::new(false));
    let failing_now = Arc::clone(&failing);
    let mut scene = scene_replacing(
        timings,
        Some(phone_grant(PHONE_TOKEN, 3600)),
        None,
        HttpDeadlines::default(),
        0,
        Standing::default(),
        move |service| {
            service.with_brokers(Arc::new(move |origin, http, tokens| {
                counting.fetch_add(1, Ordering::SeqCst);
                if failing_now.load(Ordering::SeqCst) {
                    return Err("the broker's client cannot be made".to_owned());
                }
                Ok(Arc::new(ForkBroker {
                    managed: managed_brokers()(origin, http, tokens)?,
                    closed: Arc::clone(&recording),
                }) as Arc<dyn VoiceProviderService>)
            }))
        },
    )
    .await;
    scene.platform.hold("permit");
    let _holding = scene.platform.release_when_done("permit");
    scene.platform.refuse_the_permit();
    let prepared = scene.prepared().await;
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    tokio::time::timeout(WATCHDOG, async {
        while scene.platform.count("permit") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("native code was asked to permit the call");
    scene.stop_host().await;

    scene.platform.release("permit");

    starting
        .await
        .expect("the start ran")
        .expect_err("a call that could not be permitted is not a call started");
    let ended = scene
        .state_where("the end", |state| {
            state["ended"]["broker"] == "closed_over_http"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "not_told", "{ended}");
    assert_eq!(ended["owed"][0]["kind"], "revocation", "{ended}");
    assert_eq!(
        scene.stand_in.count("/api/voice/sessions/call-1/close"),
        1,
        "the service was told over its own route"
    );
    assert_eq!(
        *closed.lock().expect("the record"),
        ["call-1".to_owned()],
        "the close went through the client the application was given"
    );
    let asked_before = asked.load(Ordering::SeqCst);
    let services = scene
        .call("account_services", json!({}))
        .expect("the services the application holds a client of");
    assert_eq!(inference_line(&services)["configured"], true, "{services}");
    assert!(
        asked.load(Ordering::SeqCst) > asked_before,
        "the line was made from the client the factory it was given makes"
    );

    // A factory that cannot make the client leaves the application holding none.
    failing.store(true, Ordering::SeqCst);
    let services = scene
        .call("account_services", json!({}))
        .expect("the services the application holds a client of");
    assert_eq!(inference_line(&services)["configured"], false, "{services}");
}

/// The line the account sheet shows for managed inference, among the `lines` the command gave.
fn inference_line(lines: &serde_json::Value) -> &serde_json::Value {
    lines
        .as_array()
        .expect("a list of lines")
        .iter()
        .find(|line| line["service"] == "managed inference")
        .expect("the managed inference line")
}

/// The person chooses another host to browse while a call runs. The call belongs to the host that
/// made it, and a device does not carry a call for one host while it acts on another: the call is
/// ended, and the host it belongs to is asked to revoke.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn choosing_another_host_ends_the_call() {
    let mut scene = scene().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let other = Host::start(&owner).await;
    pair(&scene.phone, &other, &owner, &[ActionRight::SessionView]).await;
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let view = scene
        .call("pairing_view", json!({}))
        .expect("the pairing screen");
    let another = view["hosts"]
        .as_array()
        .expect("hosts")
        .iter()
        .find(|row| row["in_use"] == false)
        .and_then(|row| row["reference"].as_str())
        .expect("the host not in use")
        .to_owned();

    scene
        .call("hosts_use", json!({ "reference": another }))
        .expect("the other host is chosen");

    let ended = scene
        .state_where("the end", |state| state["ended"]["cause"] == "host_changed")
        .await;
    assert_eq!(ended["running"], false);
    assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    other.stop().await;
    scene.stop_host().await;
}

/// The choice of host is not known while a call runs (the file that keeps it is damaged and a
/// decision has read it since): the call is not ended, for only a read that names another host ends
/// it. The owner's check was running all the while: a choice by hand of another host then ends the
/// call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_is_not_ended_while_the_choice_of_host_is_not_known() {
    let mut scene = scene().await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let other = Host::start(&owner).await;
    pair(&scene.phone, &other, &owner, &[ActionRight::SessionView]).await;
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let view = scene
        .call("pairing_view", json!({}))
        .expect("the pairing screen");
    let another = view["hosts"]
        .as_array()
        .expect("hosts")
        .iter()
        .find(|row| row["in_use"] == false)
        .and_then(|row| row["reference"].as_str())
        .expect("the host not in use")
        .to_owned();

    std::fs::write(scene.phone.data.path().join("command-host"), "not a host")
        .expect("the file is damaged");
    tokio::time::timeout(
        WATCHDOG,
        companion_tauri::hosts::take_up_now(scene.phone.companion.app.handle()),
    )
    .await
    .expect("the take-up ends within its bound");
    assert!(
        scene.phone.companion.device().host_in_use().is_err(),
        "the choice is not known while the file is damaged"
    );
    // Each tick of the call's own check reads the host first and then asks native code for a sign
    // of life, so fifteen more signs are fifteen ticks that ended nothing.
    let signs = scene.platform.count("alive");
    let ticks = tokio::time::timeout(WATCHDOG, async {
        while scene.platform.count("alive") < signs + 15 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let state = scene.state();
    assert_eq!(state["running"], true, "the call went on: {state}");
    assert!(ticks.is_ok(), "fifteen checks finished");
    assert!(
        state["ended"].is_null(),
        "a choice that is not known ended nothing: {state}"
    );

    scene
        .call("hosts_use", json!({ "reference": another }))
        .expect("the other host is chosen by hand");
    let ended = scene
        .state_where("the end", |state| state["ended"]["cause"] == "host_changed")
        .await;
    assert_eq!(ended["running"], false, "{ended}");
    other.stop().await;
    scene.stop_host().await;
}

/// The identity `host` gave the one phone paired with it.
fn the_phone_of(host: &Host) -> kr_protocol::ids::DeviceId {
    let owner = host.owner.as_ref().map(|owner| owner.device_id);
    host.controller()
        .devices()
        .devices()
        .expect("the device directory answers")
        .into_iter()
        .find(|record| record.is_paired() && owner != Some(record.device_id))
        .expect("the paired phone")
        .device_id
}

/// The host revokes the phone while its call runs. Revocation is the host's act, so the host ends
/// what the device holds: its grant is withdrawn and the call is closed at the service, which
/// closes the control, and the phone ends the call by its ordinary path, with the media stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_the_host_revokes_loses_the_call_it_holds() {
    let mut scene = scene().await;
    scene.stand_in.end_the_control_when_a_call_is_closed();
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    let mut client = scene.host().client().await;
    let _: kr_protocol::sharing::RevocationResult = net_support::pairing::mutate(
        scene.host().environment_id,
        &mut client,
        kr_protocol::method::Method::DeviceRevoke,
        &kr_protocol::sharing::DeviceRevokeParams {
            device_id: the_phone_of(scene.host()),
        },
    )
    .await
    .expect("the host revokes the phone");

    let ended = scene
        .state_where("the end", |state| {
            state["running"] == false && state["ended"].is_object()
        })
        .await;
    assert_eq!(ended["ended"]["cause"], "service_closed", "{ended}");
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    assert!(scene.platform.count("stop") >= 1, "the media stopped");
    scene.stop_host().await;
}

/// The host's record of the phone cannot be marked revoked (a full disk, a locked file), and the
/// host revokes the phone all the same. The grants are withdrawn by then, so the phone can do
/// nothing under them, and the call it holds is ended all the same, at the service, instead of
/// running to its deadline: a call that nothing ends would be the one left open. The revocation is
/// answered with the error, and it is the host's to do again as a new act: once the record can be
/// written, the revocation completes and marks it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_revocation_whose_record_cannot_be_marked_still_ends_the_calls_it_held() {
    let mut scene = scene().await;
    scene.stand_in.end_the_control_when_a_call_is_closed();
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let phone = the_phone_of(scene.host());
    // The registry refuses to mark any device revoked, as a full disk or a locked file would.
    let registry =
        rusqlite::Connection::open(scene.host().registry_database()).expect("opens the registry");
    registry
        .busy_timeout(Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_to_mark_a_device_revoked
                 BEFORE UPDATE OF revoked_at_ms ON network_devices
                 BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("plants the fault");

    let mut client = scene.host().client().await;
    let first = client
        .compose(
            kr_protocol::method::Method::DeviceRevoke,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            kr_protocol::envelope::ActionTarget::environment(scene.host().environment_id),
            &kr_protocol::sharing::DeviceRevokeParams { device_id: phone },
        )
        .await
        .expect("the revocation is composed");
    let refused = client
        .repeat(&first)
        .await
        .expect("the daemon answers")
        .expect_err("the record cannot be marked revoked");
    drop(refused);

    // The phone's call is ended all the same, and the service is told, once.
    let ended = scene
        .state_where("the end", |state| {
            state["running"] == false && state["ended"].is_object()
        })
        .await;
    assert_eq!(ended["ended"]["cause"], "service_closed", "{ended}");
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    // Every grant the device held is withdrawn, and the record is not marked.
    let controller = scene.host().controller();
    assert!(
        controller
            .sharing()
            .grants()
            .records_for_device(phone)
            .expect("the grants")
            .iter()
            .all(|held| held.revoked_at_ms.is_some()),
        "the device's grants are withdrawn"
    );
    assert!(
        controller
            .devices()
            .record_for_device(phone)
            .expect("the record")
            .is_some_and(|record| record.revoked_at_ms.is_none()),
        "the device's record could not be marked"
    );

    // While the record cannot be marked, the same action sent again is not answered as done: the
    // revocation it began is unfinished, and the host does not say otherwise. The connection the
    // first attempt was made on was fenced by the revocation, as every connection is; the host's
    // owner opens another.
    let mut client = scene.host().client().await;
    let repeated = client
        .repeat(&first)
        .await
        .expect("the daemon answers")
        .expect_err("the unfinished revocation is not answered as done");
    assert_eq!(
        repeated.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{repeated:?}"
    );

    // Once the record can be written, a new act completes the revocation and marks it.
    registry
        .execute_batch("DROP TRIGGER refuse_to_mark_a_device_revoked;")
        .expect("lifts the fault");
    let mut client = scene.host().client().await;
    let again: kr_protocol::sharing::RevocationResult = net_support::pairing::mutate(
        scene.host().environment_id,
        &mut client,
        kr_protocol::method::Method::DeviceRevoke,
        &kr_protocol::sharing::DeviceRevokeParams { device_id: phone },
    )
    .await
    .expect("the revocation completes");
    drop(again);
    assert!(
        scene
            .host()
            .controller()
            .devices()
            .record_for_device(phone)
            .expect("the record")
            .is_some_and(|record| record.revoked_at_ms.is_some()),
        "the record is marked"
    );
    scene.stop_host().await;
}

/// The host revokes a phone whose call the voice service is slow to close. The revocation is
/// answered while the service still holds the close, because the host ends what the device held on
/// a task of its own after the fence: a service that answers slowly holds neither the fence nor
/// the revocation's answer. The close that was still going on when the revocation was answered has
/// not failed by then (a revocation that waited for it would have been answered after the close
/// gave up and was reported as unclosed), and the call ends by the service's own closing, as it
/// does when the service is quick.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_service_does_not_hold_the_answer_to_the_host_revoking_a_device() {
    let mut scene = scene().await;
    scene.stand_in.end_the_control_when_a_call_is_closed();
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    scene.stand_in.hold_closes();
    let unclosed = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&unclosed);
    scene
        .host()
        .controller()
        .voice()
        .coordinator()
        .report_unclosed_calls_to(Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        }));

    let mut client = scene.host().client().await;
    let revoking = tokio::time::timeout(
        WATCHDOG,
        net_support::pairing::mutate::<_, kr_protocol::sharing::RevocationResult>(
            scene.host().environment_id,
            &mut client,
            kr_protocol::method::Method::DeviceRevoke,
            &kr_protocol::sharing::DeviceRevokeParams {
                device_id: the_phone_of(scene.host()),
            },
        ),
    )
    .await;
    // However it went, the service is let go of, so that nothing is left held.
    scene.stand_in.release_closes();
    revoking
        .expect("the revocation is answered while the service still holds the close")
        .expect("the host revokes the phone");
    assert_eq!(
        unclosed.load(Ordering::SeqCst),
        0,
        "the revocation was answered after the close gave up"
    );

    let ended = scene
        .state_where("the end", |state| {
            state["running"] == false && state["ended"].is_object()
        })
        .await;
    assert_eq!(ended["ended"]["cause"], "service_closed", "{ended}");
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    assert_eq!(unclosed.load(Ordering::SeqCst), 0, "the close succeeded");
    scene.stop_host().await;
}

/// Where a host reach that fails the way a bug does fails.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FailsAt {
    /// The first look at the pairing, which the owner takes at each tick of a running call.
    Pairing,
    /// The first reach for a connection to the host, which the owner takes when it asks what
    /// became of a start.
    Reaching,
    /// The first look at the host a call belongs to, which the owner takes before it asks
    /// native code for anything; it fails while `told` is not set, as the others do not.
    InUse,
}

/// A host reach that fails the way a bug does: the first time it is asked for what `at` names, once
/// it is told to (and for `InUse`, before it is told to), it panics, in the task that owns the
/// call.
struct FailsWhenTold {
    inner: companion_tauri::voice::AppReach<tauri::test::MockRuntime>,
    told: AtomicUsize,
    at: FailsAt,
}

impl companion_tauri::voice::HostReach for FailsWhenTold {
    fn in_use(
        &self,
    ) -> Result<companion_tauri::voice::CallHost, companion_tauri::error::CommandError> {
        assert!(
            self.at != FailsAt::InUse || self.told.load(Ordering::SeqCst) != 0,
            "the owner fails"
        );
        self.inner.in_use()
    }

    fn session_to<'a>(
        &'a self,
        host: &'a kr_client::pairing::paired::PairedHost,
        avoiding: Option<&'a Arc<kr_client::Session>>,
    ) -> companion_tauri::voice::Reaching<'a, Arc<kr_client::Session>> {
        assert!(
            self.at != FailsAt::Reaching || self.told.load(Ordering::SeqCst) == 0,
            "the owner fails"
        );
        self.inner.session_to(host, avoiding)
    }

    fn pairing(
        &self,
        host: &kr_client::pairing::paired::PairedHost,
    ) -> companion_tauri::voice::Pairing {
        assert!(
            self.at != FailsAt::Pairing || self.told.load(Ordering::SeqCst) == 0,
            "the owner fails"
        );
        self.inner.pairing(host)
    }

    fn another_host_in_use(
        &self,
        host: &kr_client::pairing::paired::PairedHost,
    ) -> companion_tauri::voice::Choice {
        self.inner.another_host_in_use(host)
    }

    fn authorisation_key(
        &self,
    ) -> companion_tauri::error::Result<kr_crypto::keys::AuthorisationKeyPair> {
        self.inner.authorisation_key()
    }
}

/// What a start asks for, as the page asks for it.
fn request_of(scene: &Scene, prepared: &serde_json::Value) -> companion_tauri::voice::StartRequest {
    companion_tauri::voice::StartRequest {
        provider: companion_tauri::voice::CallProvider::Managed,
        session_ids: vec![scene.session.parse().expect("a session")],
        duration_seconds: 600,
        reasoning_budget_minor: None,
        prepared: serde_json::from_value(prepared["prepared"].clone()).expect("a digest"),
        expected_rate_version: prepared["provider"]["managed"]["terms"]["rate"]["version"]
            .as_str()
            .map(str::to_owned),
        subject: companion_tauri::target::Subject::default(),
        after: None,
    }
}

/// A reach to the scene's host that fails where `at` says: once `told` is set, or, for `InUse`,
/// while it is not.
fn failing_reach(scene: &Scene, at: FailsAt, told: usize) -> Arc<FailsWhenTold> {
    Arc::new(FailsWhenTold {
        inner: companion_tauri::voice::AppReach::new(scene.phone.companion.app.handle().clone()),
        told: AtomicUsize::new(told),
        at,
    })
}

/// The task that owns a call fails. The call is not left running with nobody to end it: the
/// supervisor stops the media, asks the host to revoke the grant, closes the call at the service,
/// and says in the record that the owner failed. The next call starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_that_fails_ends_the_call_it_held_in_full() {
    let mut scene = scene().await;
    let prepared = scene.prepared().await;
    let reach = failing_reach(&scene, FailsAt::Pairing, 0);
    let calls = scene.phone.companion.app.state::<Calls>();
    let started = calls
        .start(
            request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await
        .expect("a call starts");
    assert!(matches!(
        started,
        companion_tauri::voice::Started::Result(_)
    ));
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;

    reach.told.store(1, Ordering::SeqCst);

    let ended = scene
        .state_where("the owner's failure", |state| {
            state["ended"]["cause"] == "owner_failed" && state["setting_up"] == false
        })
        .await;
    assert_eq!(ended["running"], false);
    assert!(scene.platform.count("stop") >= 1, "the media is stopped");
    assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
    assert_eq!(ended["ended"]["closed_locally"], true);
    assert_eq!(scene.stand_in.count("/api/voice/sessions/call-1/close"), 1);
    // The call stood on an entry in the file while it ran, and the supervisor's end closed it: the
    // host revoked the grant, so nothing is owed.
    kept_file_without_starts(scene.phone.data.path(), |file| {
        file["owed"].as_array().is_some_and(Vec::is_empty)
    })
    .await;
    // The slot is free: the next call starts.
    let again = scene.start().await;
    assert!(again["value"]["outcome"]["started"].is_object(), "{again}");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The owner fails after native code ended the call by itself: native code answers the stop that
/// ends the call as a call that has ended already, and that is a call whose media is stopped, as
/// the owner's own end reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_that_fails_counts_a_call_native_code_already_ended_as_stopped() {
    let mut scene = scene().await;
    let prepared = scene.prepared().await;
    let reach = failing_reach(&scene, FailsAt::Pairing, 0);
    let calls = scene.phone.companion.app.state::<Calls>();
    calls
        .start(
            request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await
        .expect("a call starts");
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;
    scene.platform.answer_a_stop_as_ended();

    reach.told.store(1, Ordering::SeqCst);

    let ended = scene
        .state_where("the owner's failure", |state| {
            state["ended"]["cause"] == "owner_failed"
        })
        .await;
    assert_eq!(ended["ended"]["closed_locally"], true, "{ended}");
    scene.stop_host().await;
}

/// The owner fails and the host refuses the supervisor's stop. A refusal that does not say the host
/// holds no such call has not said the grant is gone, so the supervisor owes it, with the host's
/// words behind a lead-in, in the file as well as on the screen; once the host can record the
/// revocation, reaching it settles the entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_supervisor_whose_stop_the_host_refuses_owes_the_refusal() {
    let mut scene = scene().await;
    let prepared = scene.prepared().await;
    let reach = failing_reach(&scene, FailsAt::Pairing, 0);
    let calls = scene.phone.companion.app.state::<Calls>();
    calls
        .start(
            request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await
        .expect("a call starts");
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;
    // The host's store refuses to record any revocation, as a full disk or a locked file would.
    let registry =
        rusqlite::Connection::open(scene.host().registry_database()).expect("opens the registry");
    registry
        .busy_timeout(Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_to_record_a_revocation
                 BEFORE UPDATE OF revoked_at_ms ON grants
                 BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("plants the fault");

    reach.told.store(1, Ordering::SeqCst);

    let ended = scene
        .state_where("the owner's failure", |state| {
            state["ended"]["cause"] == "owner_failed" && state["setting_up"] == false
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "refused", "{ended}");
    let owed = ended["owed"].as_array().expect("the entries");
    assert_eq!(owed.len(), 1, "{ended}");
    assert_eq!(owed[0]["kind"], "revocation", "{ended}");
    assert!(
        owed[0]["words"]
            .as_str()
            .is_some_and(|words| words.starts_with("The host refused the stop: ")),
        "{ended}"
    );
    // The file says the same, and nothing the call stood on is left beside it.
    let file = kept_file_without_starts(scene.phone.data.path(), |file| {
        file["owed"].as_array().is_some_and(|owed| {
            owed.len() == 1
                && owed[0]["words"]
                    .as_str()
                    .is_some_and(|words| words.starts_with("The host refused the stop: "))
        })
    })
    .await;
    assert_eq!(file["owed"].as_array().map(Vec::len), Some(1), "{file}");

    // Once the host can record the revocation, reaching it settles the entry.
    registry
        .execute_batch("DROP TRIGGER refuse_to_record_a_revocation;")
        .expect("lifts the fault");
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    calls.host_reached(
        host.host_device_id,
        connection.environment_id(),
        connection.session(),
    );
    tokio::time::timeout(WATCHDOG, async {
        while !calls.state(None).owed.is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host revoked the grant and the entry was settled");
    scene.stop_host().await;
}

/// The owner fails while it asks the host what became of a start whose answer was lost. The host
/// may have made a call, so the supervisor stops the media and keeps the start as owed, under the
/// action it was sent under, as the owner would have.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_that_fails_while_asking_what_became_of_a_start_leaves_the_start_owed() {
    let mut scene = scene_with(asking_again(), Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.stand_in.hold_creations();
    let prepared = scene.prepared().await;
    let reach = failing_reach(&scene, FailsAt::Reaching, 1);
    let calls = scene.phone.companion.app.state::<Calls>();

    scene.open_a_window_at_the_next_end();
    let refused = calls
        .start(
            request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await;

    assert!(refused.is_err(), "the owner failed before it could answer");
    // The read made when the supervisor's end is first shown finds the start it owes with it.
    let ended = scene
        .end_with_what_it_owes("owner_failed", "start_unknown")
        .await;
    assert!(scene.platform.count("stop") >= 1, "the media is stopped");
    // The host was not heard to answer, so it is not a host that was never asked, and the service
    // may hold a call this device cannot name.
    assert_eq!(ended["ended"]["host"]["kind"], "not_told", "{ended}");
    assert_eq!(ended["ended"]["broker"], "unknown", "{ended}");
    assert_eq!(ended["owed"][0]["kind"], "start_unknown", "{ended}");
    assert!(
        ended["owed"][0]["action_id"]
            .as_str()
            .is_some_and(|action| !action.is_empty()),
        "{ended}"
    );
    scene.stand_in.release_creations();
    scene.stop_host().await;
}

/// The owner fails while it asks the host what became of a start on the host's own key whose answer
/// was lost. The host may have made a call on its owner's account, so the supervisor stops the media
/// and keeps the start as owed, and the end says that the host may hold the call and not the voice
/// service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_that_fails_while_asking_what_became_of_an_own_key_start_names_the_host_and_not_the_service()
 {
    let mut scene = own_scene(Timings {
        start_within: Duration::ZERO,
        repeat_delays: [Duration::from_millis(20); 3],
        ..own_timings()
    })
    .await;
    scene.link.lose_the_answer_to(Some(HostMethod::VoiceStart));
    let prepared = scene.prepared().await;
    let reach = failing_reach(&scene, FailsAt::Reaching, 1);
    let calls = scene.phone.companion.app.state::<Calls>();

    scene.open_a_window_at_the_next_end();
    let refused = calls
        .start(
            own_request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await;

    assert!(refused.is_err(), "the owner failed before it could answer");
    let ended = scene
        .end_with_what_it_owes("owner_failed", "start_unknown")
        .await;
    assert!(scene.platform.count("stop") >= 1, "the media is stopped");
    assert_eq!(
        ended["ended"]["broker"], "host_unknown",
        "the host may hold the call, not the voice service: {ended}"
    );
    scene.stop_host().await;
}

/// The owner fails before it has kept anything to finish: no call was named to it, and it wrote no
/// end. The supervisor writes one, so that a screen that reads the device after the slot is free
/// finds that the call stopped working, and that nothing is known of the media, and the next call
/// starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_that_fails_before_it_keeps_anything_still_leaves_an_end() {
    let mut scene = scene().await;
    let prepared = scene.prepared().await;
    let reach = failing_reach(&scene, FailsAt::InUse, 0);
    let calls = scene.phone.companion.app.state::<Calls>();

    let refused = calls
        .start(
            request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await;

    assert!(refused.is_err(), "the owner failed before it could answer");
    let ended = scene
        .state_where("the owner's failure", |state| {
            state["ended"]["cause"] == "owner_failed" && state["setting_up"] == false
        })
        .await;
    assert_eq!(ended["ended"]["closed_locally"], false, "{ended}");
    // The slot is free: the next call starts.
    let again = scene.start().await;
    assert!(again["value"]["outcome"]["started"].is_object(), "{again}");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The host refuses the start itself, with a refusal that carries its protocol code in the words
/// the client library writes. A screen that reads the device afterwards is told the host's words and
/// not the code, as the screen's own start is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_the_host_refuses_is_recorded_in_its_words_and_without_its_code() {
    let mut scene = scene().await;
    let prepared = scene.prepared().await;
    let mut request = scene.start_request(&prepared);
    request["params"]["session_ids"] =
        json!([kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()).to_string()]);

    let answer = scene.call("voice_start", request);

    let state = scene.state();
    assert_eq!(state["ended"]["cause"], "not_started", "{answer:?} {state}");
    let words = state["ended"]["words"].as_str().expect("words");
    assert!(!words.is_empty(), "{state}");
    for code in [
        "PERMISSION_DENIED: ",
        "INVALID_ARGUMENT: ",
        "RESOURCE_UNAVAILABLE: ",
    ] {
        assert!(!words.starts_with(code), "{words}");
    }
    scene.stop_host().await;
}

/// The device's open fails, and while it cleans up what native code may hold, the device says it is
/// ending, not making a call: the screen is not offered an end that the cleanup has already begun.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_open_says_it_is_ending_while_it_cleans_up() {
    let mut scene = scene().await;
    scene.platform.hold("held");
    let _holding = scene.platform.release_when_done("held");
    scene.platform.fail_the_open_after_making_the_call();
    let prepared = scene.prepared().await;
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    tokio::time::timeout(WATCHDOG, async {
        while scene.platform.count("held") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the owner asked native code what it holds");

    let cleaning = scene.state();

    assert_eq!(cleaning["setting_up"], true, "{cleaning}");
    assert_eq!(cleaning["ending"], true, "{cleaning}");
    scene.platform.release("held");
    starting
        .await
        .expect("the start ran")
        .expect_err("a call that could not be opened is not a call started");
    scene.stop_host().await;
}

/// Waits until the kept file, read as it is on disk, satisfies `until`, and returns it. Read raw: a
/// write that has not finished has a staged file that `Kept::read` would take away.
async fn kept_file_where(
    directory: &std::path::Path,
    until: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            if let Ok(bytes) = std::fs::read(directory.join("voice-kept.json"))
                && let Ok(file) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && until(&file)
            {
                return file;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the kept file never held what was waited for")
}

/// The kinds of entry that stand for starts this device kept and no longer shows: a later start's
/// pass removes them, and a case about what a call owes does not read them.
const HIDDEN_START_KINDS: [&str; 2] = ["start_kept", "start_unanswered"];

/// The kept file without its hidden start entries, for a wait that polls it.
fn without_hidden_starts(file: &serde_json::Value) -> serde_json::Value {
    let mut file = file.clone();
    if let Some(owed) = file["owed"].as_array_mut() {
        owed.retain(|each| {
            !each["kind"]
                .as_str()
                .is_some_and(|kind| HIDDEN_START_KINDS.contains(&kind))
        });
    }
    file
}

/// The kept file as a call's own debts read it: without the hidden entries of starts this device
/// kept, and with nothing left that stands for a start. A start the host has not answered is kept
/// as a shown notice, so a shown start notice is a debt this case did not expect: it fails here
/// and is never skipped.
fn without_starts(file: &serde_json::Value) -> serde_json::Value {
    let file = without_hidden_starts(file);
    let shown_start = file["owed"].as_array().is_some_and(|owed| {
        owed.iter().any(|each| {
            each["kind"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("start_"))
        })
    });
    assert!(
        !shown_start,
        "a shown start stands in a case about what a call owes: {file}"
    );
    file
}

/// `kept_file_where` for a case about what a call owes: `until` and the answer both read the file
/// without the hidden entries of kept starts.
async fn kept_file_without_starts(
    directory: &std::path::Path,
    until: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    without_starts(&kept_file_where(directory, |file| until(&without_hidden_starts(file))).await)
}

/// A copy of the kept file in a directory of its own: the process that starts afterwards reads a
/// file the first one no longer writes, and never the directory it still stages its writes in.
fn copy_of_the_kept_file(from: &std::path::Path, name: &str) -> std::path::PathBuf {
    let directory = from.join(name);
    std::fs::create_dir_all(&directory).expect("a directory");
    std::fs::copy(
        from.join("voice-kept.json"),
        directory.join("voice-kept.json"),
    )
    .expect("the file is copied");
    directory
}

/// The note that the voice service had no such call for this account outlives the process: a
/// device launched again finds it standing for the same host, account and service, and not for
/// another.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_note_that_the_service_had_no_such_call_survives_a_launch() {
    let mut scene = scene().await;
    scene.stand_in.treat_as_another_account(PHONE_TOKEN);
    scene.start().await;
    scene
        .state_where("a call that ended with the note", |state| {
            state["ended"]["cause"] == "no_such_call"
                && !problem_words(state, "no_such_call").is_empty()
        })
        .await;
    let generation = match scene.tokens.status() {
        Ok(kr_client::services::account::AccountStatus::SignedIn { generation, .. }) => {
            Some(generation)
        }
        other => panic!("the phone is signed in: {other:?}"),
    };
    // The note is in the file once the write that follows the ending has finished.
    kept_file_where(scene.phone.data.path(), |file| !file["note"].is_null()).await;
    let relaunched = calls_on_phone(
        ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(copy_of_the_kept_file(
            scene.phone.data.path(),
            "relaunch-note",
        )),
    );

    let same = relaunched.note_key(
        Some(scene.host().environment_id.to_string()),
        generation.clone(),
    );
    let other = relaunched.note_key(Some("another-environment".to_owned()), generation);

    assert!(
        !problem_words(&as_read(&relaunched.state(same.as_ref())), "no_such_call").is_empty(),
        "the note stands for the same host, account and service"
    );
    assert!(
        problem_words(&as_read(&relaunched.state(other.as_ref())), "no_such_call").is_empty(),
        "and for no other"
    );
    scene.stop_host().await;
}

/// A revocation this device could not tell its host outlives the process, with the host's name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revocation_owed_to_a_host_survives_a_launch() {
    let timings = Timings {
        host_within: Duration::from_secs(2),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    let started = scene.start().await;
    let voice_session_id =
        started["value"]["outcome"]["started"]["session"]["voice_session_id"].clone();
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    // The host does not answer the stop in time: it waits for the service to close the call.
    scene.stand_in.hold_closes();
    let closure = scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the stop is answered");
    scene.stand_in.release_closes();
    assert!(closure["host_failure"].is_object(), "{closure}");
    scene
        .state_where("a revocation owed", |state| {
            state["owed"][0]["kind"] == "revocation"
        })
        .await;
    // The end's own entry, and not the one the call stood on while it ran.
    kept_file_without_starts(scene.phone.data.path(), |file| {
        file["owed"].as_array().is_some_and(|owed| {
            owed.len() == 1
                && owed[0]["words"]
                    .as_str()
                    .is_some_and(|words| !words.starts_with("This device was in this call"))
        })
    })
    .await;

    let relaunched = calls_on_phone(
        ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(copy_of_the_kept_file(
            scene.phone.data.path(),
            "relaunch-owed",
        )),
    );

    let state = relaunched.state(None);
    assert_eq!(state.owed.len(), 1, "{state:?}");
    assert_eq!(
        serde_json::to_value(&state.owed[0].voice_session_id).expect("a value"),
        voice_session_id
    );
    assert!(!state.owed[0].host_name.is_empty());
    // The entry names the host it is owed to, as the owner wrote it, so a device launched again can
    // ask that host.
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    assert_eq!(
        state.owed[0].host,
        Some((host.host_device_id, connection.environment_id()))
    );
    scene.stop_host().await;
}

/// A stop that names a voice session this device holds no call for asks the host about it, and the
/// host that revokes the grant settles the entry owed to it for that session, and no other host's:
/// another host may hold a voice session of the same identifier, and what is owed to it is not
/// what this host answered for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_named_stop_settles_the_entry_owed_to_the_host_that_revoked_and_no_other() {
    let mut scene = scene().await;
    scene.stand_in.end_the_control_when_a_call_is_closed();
    let started = scene.start().await;
    let live: kr_protocol::ids::VoiceSessionId = started["value"]["outcome"]["started"]["session"]
        ["voice_session_id"]
        .as_str()
        .expect("a voice session")
        .parse()
        .expect("an identifier");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    let owed_to = |host: (kr_protocol::ids::DeviceId, kr_protocol::ids::EnvironmentId)| {
        companion_tauri::voice::OwedView {
            kind: "revocation".to_owned(),
            words: "The host did not answer.".to_owned(),
            action_id: None,
            voice_session_id: Some(live.to_string()),
            until_ms: now_ms() + 1_800_000,
            host_reference: "a-host".to_owned(),
            host_name: "A host".to_owned(),
            host: Some(host),
            pairing: None,
        }
    };
    let this_host = (host.host_device_id, connection.environment_id());
    let another_host = (
        kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid()),
    );
    // A voice session the host holds no record of, owed to this host too.
    let unheld = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let owed_to_for = |host: (kr_protocol::ids::DeviceId, kr_protocol::ids::EnvironmentId),
                       id: kr_protocol::ids::VoiceSessionId| {
        companion_tauri::voice::OwedView {
            voice_session_id: Some(id.to_string()),
            ..owed_to(host)
        }
    };
    let directory = scene.phone.data.path().join("relaunch-named");
    Kept::at(&directory)
        .write(&companion_tauri::voice::KeptVoice {
            owed: vec![
                owed_to(another_host),
                owed_to(this_host),
                owed_to_for(this_host, unheld),
            ],
            note: None,
        })
        .expect("the file is written");
    // A device launched again holds no call, so the stop that names the voice session is the host's
    // to answer alone.
    let relaunched = calls_on_phone(
        ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(&directory),
    );
    assert_eq!(relaunched.state(None).owed.len(), 3);
    let reach = companion_tauri::voice::AppReach::new(scene.phone.companion.app.handle().clone());

    let closed = relaunched
        .stop(Some(live), &reach)
        .await
        .expect("the host is asked");

    assert!(
        matches!(closed.host, companion_tauri::voice::HostEnd::Revoked { .. }),
        "{closed:?}"
    );
    let left = relaunched.state(None);
    assert_eq!(left.owed.len(), 2, "{left:?}");
    assert!(
        left.owed.iter().any(|owed| owed.host == Some(another_host)),
        "{left:?}"
    );

    // A stop that names a voice session the host holds no record of is settled by the host's
    // saying so, for this host's entry and no other's.
    let closed = relaunched
        .stop(Some(unheld), &reach)
        .await
        .expect("the host is asked");
    assert!(
        matches!(closed.host, companion_tauri::voice::HostEnd::NotHeld { .. }),
        "{closed:?}"
    );
    let left = relaunched.state(None);
    assert_eq!(left.owed.len(), 1, "{left:?}");
    assert_eq!(left.owed[0].host, Some(another_host));
    // What was settled is settled in the file too.
    let file = kept_file_where(&directory, |file| {
        file["owed"].as_array().is_some_and(|owed| owed.len() == 1)
    })
    .await;
    assert_eq!(file["owed"][0]["voice_session_id"], live.to_string());
    // The entry that is left is the other host's: both were owed for the same voice session.
    assert_eq!(
        file["owed"][0]["host_device_id"],
        serde_json::to_value(another_host.0).expect("a value")
    );
    scene.stop_host().await;
}

/// A host that is reached again is asked once more for each revocation it is owed, from what the
/// file kept of its identity. A host that revokes the grant settles one, and so does a host that
/// holds no such call: a stop from this device can end nothing more there. Another refusal has not
/// said the grant is gone: the host refuses a stop of a call it holds, too, when the stop is not
/// admitted, so the revocation stays owed until the grant ends by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_holds_no_such_call_settles_what_was_owed_to_it() {
    let mut scene = scene().await;
    scene.stand_in.end_the_control_when_a_call_is_closed();
    let started = scene.start().await;
    let live: kr_protocol::ids::VoiceSessionId = started["value"]["outcome"]["started"]["session"]
        ["voice_session_id"]
        .as_str()
        .expect("a voice session")
        .parse()
        .expect("an identifier");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    // Two revocations are owed to the host: one for a voice session it does not hold, asked first,
    // and one for the call it holds, which its revocation settles.
    let unknown = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let owed = |id: kr_protocol::ids::VoiceSessionId| companion_tauri::voice::OwedView {
        kind: "revocation".to_owned(),
        words: "The host did not answer.".to_owned(),
        action_id: None,
        voice_session_id: Some(id.to_string()),
        until_ms: now_ms() + 1_800_000,
        host_reference: "a-host".to_owned(),
        host_name: "A host".to_owned(),
        host: Some((host.host_device_id, connection.environment_id())),
        pairing: None,
    };
    let directory = scene.phone.data.path().join("relaunch");
    Kept::at(&directory)
        .write(&companion_tauri::voice::KeptVoice {
            owed: vec![owed(unknown), owed(live)],
            note: None,
        })
        .expect("the file is written");
    let relaunched = calls_on_phone(
        ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(&directory),
    );
    assert_eq!(relaunched.state(None).owed.len(), 2);

    relaunched.host_reached(
        host.host_device_id,
        connection.environment_id(),
        connection.session(),
    );

    // The host holds no voice session of the first identifier, so that entry is settled; the call
    // it holds is revoked, and that entry is settled too.
    tokio::time::timeout(WATCHDOG, async {
        while !relaunched.state(None).owed.is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host answered for both and both entries were settled");
    // What was settled is settled in the file too.
    kept_file_where(&directory, |file| {
        file["owed"].as_array().is_some_and(Vec::is_empty)
    })
    .await;
    // The call the host revoked ended with its revocation. The phone's own end then asks the host
    // about a voice session it no longer holds, and the host says it holds none: that owes nothing.
    // The end and what it owes are one update, and the device holds nothing once the slot is free,
    // so the absence of an entry is read after both.
    let ended = scene
        .state_where("the call the host revoked, ended", |state| {
            state["running"] == false && state["ended"].is_object() && state["setting_up"] == false
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "not_held", "{ended}");
    assert!(
        ended["owed"].as_array().is_some_and(|owed| owed
            .iter()
            .all(|each| each["voice_session_id"] != live.to_string())),
        "nothing is owed for a call the host holds no record of: {ended}"
    );
    scene.stop_host().await;
}

/// A refusal that does not say the host holds no such call has not said the grant is gone, so the
/// revocation stays owed until the host revokes the grant. The host's store cannot record the
/// revocation here, so it refuses the stop with its own code. The device asks in the order it
/// owes: the entry for the call the host holds is asked first and stays, and the entry after it,
/// for a voice session the host does not hold, is asked and settled, which shows the first was asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_that_is_not_the_typed_reason_stays_owed_until_the_host_revokes() {
    let mut scene = scene().await;
    scene.stand_in.end_the_control_when_a_call_is_closed();
    let started = scene.start().await;
    let live: kr_protocol::ids::VoiceSessionId = started["value"]["outcome"]["started"]["session"]
        ["voice_session_id"]
        .as_str()
        .expect("a voice session")
        .parse()
        .expect("an identifier");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    let this_host = (host.host_device_id, connection.environment_id());
    let unknown = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let owed = |id: kr_protocol::ids::VoiceSessionId| companion_tauri::voice::OwedView {
        kind: "revocation".to_owned(),
        words: "The host did not answer.".to_owned(),
        action_id: None,
        voice_session_id: Some(id.to_string()),
        until_ms: now_ms() + 1_800_000,
        host_reference: "a-host".to_owned(),
        host_name: "A host".to_owned(),
        host: Some(this_host),
        pairing: None,
    };
    let directory = scene.phone.data.path().join("relaunch-refused");
    Kept::at(&directory)
        .write(&companion_tauri::voice::KeptVoice {
            owed: vec![owed(live), owed(unknown)],
            note: None,
        })
        .expect("the file is written");
    let relaunched = calls_on_phone(
        ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(&directory),
    );
    // The host's store refuses to record any revocation, as a full disk or a locked file would.
    let registry =
        rusqlite::Connection::open(scene.host().registry_database()).expect("opens the registry");
    registry
        .busy_timeout(Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_to_record_a_revocation
                 BEFORE UPDATE OF revoked_at_ms ON grants
                 BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("plants the fault");

    relaunched.host_reached(this_host.0, this_host.1, connection.session());

    tokio::time::timeout(WATCHDOG, async {
        while relaunched.state(None).owed.len() != 1 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host was asked for both, and settled the one it holds no record of");
    let left = relaunched.state(None);
    assert_eq!(
        left.owed[0].voice_session_id.as_deref(),
        Some(live.to_string().as_str()),
        "a host that refused with its own code has not said the grant is gone: {left:?}"
    );
    // The call is still running: nothing revoked its grant.
    assert_eq!(scene.state()["running"], true);

    // Once the host can record the revocation, the next time it is reached settles the entry.
    registry
        .execute_batch("DROP TRIGGER refuse_to_record_a_revocation;")
        .expect("lifts the fault");
    relaunched.host_reached(this_host.0, this_host.1, connection.session());
    tokio::time::timeout(WATCHDOG, async {
        while !relaunched.state(None).owed.is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host revoked the grant and the entry was settled");
    scene.stop_host().await;
}

/// KR-REQ-15.35: a process that ends during a call, as when the system terminates the application,
/// leaves its revocation owed, and the next launch reconciles it. The host ends nothing when a
/// phone vanishes mid-call: the grant stands until the call's own deadline, and a phone that comes
/// back before then would know nothing of it. So the call stands on an entry in the kept file from
/// the moment the host names it, which the end of the call replaces with what the end owes. The
/// entry is not shown while the call runs, and the host being reached meanwhile asks nothing of
/// it, because the call that runs is not a call to stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_that_stands_open_is_owed_to_the_phone_that_starts_after_the_process_ended() {
    let mut scene = scene().await;
    scene.stand_in.end_the_control_when_a_call_is_closed();
    let started = scene.start().await;
    let call = &started["value"]["outcome"]["started"]["session"];
    let voice_session_id = call["voice_session_id"].clone();
    let closes = milliseconds(&call["closes_at_ms"]);
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    // The file holds the revocation the process owes while the call runs, and the screen shows
    // nothing owed: the call is running.
    let file = kept_file_without_starts(scene.phone.data.path(), |file| {
        file["owed"].as_array().is_some_and(|owed| owed.len() == 1)
    })
    .await;
    assert_eq!(file["owed"][0]["kind"], "revocation", "{file}");
    assert_eq!(file["owed"][0]["voice_session_id"], voice_session_id);
    assert_eq!(
        milliseconds(&file["owed"][0]["until_ms"]),
        closes + 120_000,
        "{file}"
    );
    assert!(
        scene.state()["owed"].as_array().is_some_and(Vec::is_empty),
        "nothing is owed while the call runs: {}",
        scene.state()
    );

    // The process that starts after this one ended reads the file as it was left.
    let relaunched = calls_on_phone(
        ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(copy_of_the_kept_file(
            scene.phone.data.path(),
            "relaunch-standing",
        )),
    );
    let state = relaunched.state(None);
    assert_eq!(state.owed.len(), 1, "{state:?}");
    assert_eq!(state.owed[0].kind, "revocation");
    assert_eq!(
        serde_json::to_value(&state.owed[0].voice_session_id).expect("a value"),
        voice_session_id
    );
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    assert_eq!(
        state.owed[0].host,
        Some((host.host_device_id, connection.environment_id()))
    );

    // The host is reached: it holds the call, and revoking its grant settles the entry.
    relaunched.host_reached(
        host.host_device_id,
        connection.environment_id(),
        connection.session(),
    );
    tokio::time::timeout(WATCHDOG, async {
        while !relaunched.state(None).owed.is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host revoked the grant and the entry was settled");
    scene.stop_host().await;
}

/// The start the host has not answered stands on an entry too: the host makes the call's grant
/// before it answers, so a process that ends while it waits leaves the start owed, under the action
/// it was sent under. The host's answer replaces that entry with the call's revocation, and the
/// two are never both in the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_the_host_has_not_answered_is_owed_to_the_phone_that_starts_after_the_process_ended()
 {
    let mut scene = scene().await;
    scene.stand_in.hold_creations();
    let asked_at = now_ms();
    let prepared = scene.prepared().await;
    let starting = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    tokio::time::timeout(Duration::from_secs(30), async {
        while scene.stand_in.count("/api/voice/sessions") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host was asked to create the call");

    // Read once, as the file is on disk: the start went before the request did.
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(scene.phone.data.path().join("voice-kept.json")).expect("the kept file"),
    )
    .expect("a file");
    let owed = file["owed"].as_array().expect("the entries");
    assert_eq!(owed.len(), 1, "{file}");
    assert_eq!(owed[0]["kind"], "start_unknown", "{file}");
    assert!(
        owed[0]["action_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "{file}"
    );
    // The host could still admit the request until its action window ended: as the start's own
    // record says.
    assert!(
        milliseconds(&owed[0]["until_ms"]) >= asked_at + 240_000 + 600_000 + 120_000,
        "{file}"
    );

    scene.stand_in.release_creations();
    starting
        .await
        .expect("the start ran")
        .expect("the host created the call");
    // The host's answer closes the notice of the start as a notice: the start stays as a hidden
    // entry, beside the revocation the running call owes, and the two are never one entry.
    let file = kept_file_where(scene.phone.data.path(), |file| {
        file["owed"].as_array().is_some_and(|owed| {
            owed.len() == 2
                && owed.iter().any(|each| each["kind"] == "revocation")
                && owed.iter().any(|each| each["kind"] == "start_kept")
        })
    })
    .await;
    assert_eq!(file["owed"].as_array().map(Vec::len), Some(2), "{file}");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A start the host refuses is owed nothing from that moment on, whatever native code takes to
/// stop: the entry the start stood on is closed, into the hidden entry of a start the host answered,
/// before native code is asked to stop, so a process that ends during that wait does not tell the
/// next launch that the host never answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_the_host_refuses_is_not_owed_while_the_media_stops() {
    let timings = Timings {
        local_within: Duration::from_secs(300),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.platform.hold("stop");
    let _holding = scene.platform.release_when_done("stop");
    let prepared = scene.prepared().await;
    let mut request = scene.start_request(&prepared);
    request["params"]["session_ids"] =
        json!([kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()).to_string()]);

    let starting = scene.phone.companion.start_call("voice_start", request);
    tokio::time::timeout(Duration::from_secs(30), async {
        while scene.platform.count("stop") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("native code was asked to stop");

    // Native code is still stopping. The file, read once as it is on disk, holds the start only as
    // the hidden entry of an answered start.
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(scene.phone.data.path().join("voice-kept.json")).expect("the file"),
    )
    .expect("a file");
    assert!(
        file["owed"]
            .as_array()
            .is_some_and(|owed| owed.iter().all(|each| each["kind"] == "start_kept")),
        "{file}"
    );

    scene.platform.release("stop");
    let _ = starting.await.expect("the start ran");
    scene.stop_host().await;
}

/// A start the host answers without making a call is owed nothing from that moment on, as one it
/// refuses is: the host said what became of the request, so a process that ends while native code
/// stops does not tell the next launch that the host never answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_the_host_declines_is_not_owed_while_the_media_stops() {
    let timings = Timings {
        local_within: Duration::from_secs(300),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.platform.hold("stop");
    let _holding = scene.platform.release_when_done("stop");
    let prepared = scene.prepared().await;
    let mut request = scene.start_request(&prepared);
    // A digest of a call that is not the one the host would make now: the host declines the start
    // before it asks the service for anything.
    request["params"]["prepared"] =
        serde_json::to_value(kr_protocol::scalars::Digest256::from_bytes([9; 32]))
            .expect("a digest");

    let starting = scene.phone.companion.start_call("voice_start", request);
    tokio::time::timeout(Duration::from_secs(30), async {
        while scene.platform.count("stop") == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("native code was asked to stop");

    // Native code is still stopping. The file, read once as it is on disk, owes nothing.
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(scene.phone.data.path().join("voice-kept.json")).expect("the file"),
    )
    .expect("a file");
    assert!(file["owed"].as_array().is_some_and(Vec::is_empty), "{file}");

    scene.platform.release("stop");
    let answer = starting
        .await
        .expect("the start ran")
        .expect("the host answered");
    assert!(
        answer["value"]["outcome"]["preparation_changed"].is_object(),
        "the host declined the start: {answer}"
    );
    scene.stop_host().await;
}

/// A start whose record cannot be saved is refused before the host is asked, because a start that
/// left no record cannot be named later: the file that cannot be read is not written over, nothing is
/// owed, and the first start after it can be read goes on as any other.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_whose_record_cannot_be_saved_is_refused_before_the_host_is_asked() {
    let mut scene = scene().await;
    let prepared = scene.prepared().await;
    let directory = scene.phone.data.path().join("relaunch-standing-locked");
    Kept::at(&directory)
        .write(&companion_tauri::voice::KeptVoice::default())
        .expect("the file is written");
    lock_the_kept_file(&directory);
    let calls = Arc::new(calls_on_phone(
        Arc::clone(&scene.platform) as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(&directory),
    ));
    let reach = Arc::new(companion_tauri::voice::AppReach::new(
        scene.phone.companion.app.handle().clone(),
    ));
    let Err(refused) = calls
        .start(
            request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await
    else {
        panic!("a start that cannot be recorded is refused");
    };
    assert!(
        refused.message.starts_with(
            "Nothing was sent. This device could not save a record of this start, so it did not ask \
             the host."
        ),
        "{}",
        refused.message
    );
    assert_eq!(
        scene.stand_in.count("/api/voice/sessions"),
        0,
        "the host was not asked for a call"
    );
    assert!(calls.state(None).owed.is_empty(), "nothing is owed");

    // The unlock: what stood where the file was is still the link, and the next start is sent.
    unlock_the_kept_file(&directory);
    calls
        .start(
            request_of(&scene, &prepared),
            reach as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await
        .expect("the call started once the record could be saved");
    let _ = calls
        .stop(
            None,
            &companion_tauri::voice::AppReach::new(scene.phone.companion.app.handle().clone()),
        )
        .await;
    scene.stop_host().await;
}

/// A start whose record cannot be written is refused as one whose record cannot be read is: the
/// write cannot make its file where the device keeps them, so nothing was sent, and the next start
/// after the folder can be written goes on as any other.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_whose_record_cannot_be_written_is_refused_before_the_host_is_asked() {
    use std::os::unix::fs::PermissionsExt;
    let mut scene = scene().await;
    let prepared = scene.prepared().await;
    let directory = scene.phone.data.path().join("relaunch-standing-unwritable");
    Kept::at(&directory)
        .write(&companion_tauri::voice::KeptVoice::default())
        .expect("the file is written");
    let calls = Arc::new(calls_on_phone(
        Arc::clone(&scene.platform) as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(&directory),
    ));
    let reach = Arc::new(companion_tauri::voice::AppReach::new(
        scene.phone.companion.app.handle().clone(),
    ));
    // The folder takes no new file, so the write that replaces the record cannot be made.
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500))
        .expect("the folder is made read-only");
    // A user that the folder's mode does not bind (root) can still write: the case shows nothing
    // there, and says so rather than passing for what it did not check.
    let probe = directory.join("probe");
    if std::fs::File::create(&probe).is_ok() {
        let _ = std::fs::remove_file(&probe);
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
            .expect("the folder is made writable again");
        eprintln!(
            "skipped: the folder's mode does not bind this user, so the write cannot be made to fail"
        );
        scene.stop_host().await;
        return;
    }
    let refused = calls
        .start(
            request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
        .expect("the folder is made writable again");
    let Err(refused) = refused else {
        panic!("a start that cannot be recorded is refused");
    };
    assert!(
        refused
            .message
            .starts_with("Nothing was sent. This device could not save a record of this start"),
        "{}",
        refused.message
    );
    assert_eq!(
        scene.stand_in.count("/api/voice/sessions"),
        0,
        "the host was not asked for a call"
    );
    assert!(calls.state(None).owed.is_empty(), "nothing is owed");

    calls
        .start(
            request_of(&scene, &prepared),
            reach as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await
        .expect("the call started once the record could be written");
    let _ = calls
        .stop(
            None,
            &companion_tauri::voice::AppReach::new(scene.phone.companion.app.handle().clone()),
        )
        .await;
    scene.stop_host().await;
}

/// KR-REQ-23.24: a start whose answer the host lost leaves its creation unknown, which the device
/// keeps as a notice with no time lapse; a later start the host holds is refused in the host's
/// words, the refusal offers "Start again" for the kept start, and the start that passes the hold
/// closes the notice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_that_names_the_kept_start_offers_start_again_and_a_pass_closes_the_notice() {
    let mut scene = scene_with(quick(), Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.stand_in.lose_creation_answers(true);
    let first = scene.start().await;
    assert!(
        first["value"]["outcome"]["creation_unknown"].is_object(),
        "the host could not learn what became of the start: {first}"
    );
    let earlier = first["action_id"]
        .as_str()
        .expect("the start names its action")
        .to_owned();
    let state = scene.state();
    assert_eq!(state["owed"][0]["kind"], "start_unconfirmed", "{state}");
    assert_eq!(state["owed"][0]["action_id"], earlier.as_str(), "{state}");
    // A notice that has no time lapse is kept as it was written, with no finite end.
    assert_eq!(
        milliseconds(&state["owed"][0]["until_ms"]),
        u64::MAX,
        "{state}"
    );

    // A plain start is held by the host, which names the earlier start in its words.
    let prepared = scene.prepared().await;
    let held = scene
        .call("voice_start", scene.start_request(&prepared))
        .expect_err("the host holds the device");
    assert_eq!(held["code"], "DRAFT_CONFLICT", "{held}");
    assert_eq!(held["start_again_for"], earlier.as_str(), "{held}");
    assert_eq!(
        scene.stand_in.count("/api/voice/sessions"),
        1,
        "the held start asked the service for nothing"
    );
    let state = scene.state();
    assert_eq!(
        state["owed"][0]["kind"], "start_unconfirmed",
        "the notice stands: {state}"
    );
    // The page's state drops hidden entries, so the file is read as well: the held start left no
    // entry of its own, and the earlier one is the only entry the file holds.
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(scene.phone.data.path().join("voice-kept.json")).expect("the file"),
    )
    .expect("a file");
    let kept = file["owed"].as_array().expect("the entries");
    assert_eq!(kept.len(), 1, "{file}");
    assert_eq!(kept[0]["action_id"], earlier.as_str(), "{file}");

    // "Start again" names the kept start, passes the hold, and closes its notice.
    scene.stand_in.lose_creation_answers(false);
    let mut again = scene.start_request(&prepared);
    again["params"]["after_action_id"] = json!(earlier);
    let answered = scene
        .call("voice_start", again)
        .expect("a start that names the kept start passes the hold");
    assert!(
        answered["value"]["outcome"]["started"].is_object(),
        "{answered}"
    );
    let shown = scene.state();
    assert!(
        shown["owed"]
            .as_array()
            .expect("the entries")
            .iter()
            .all(|owed| owed["action_id"] != earlier.as_str()),
        "{shown}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// KR-REQ-23.24: an earlier kept start survives a later one that the host declines before its hold,
/// and a start after that is still held in words that name the earlier one, so "Start again" is
/// still offered for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_earlier_kept_start_survives_a_later_one_declined_before_the_hold() {
    let mut scene = scene_with(quick(), Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.stand_in.lose_creation_answers(true);
    let first = scene.start().await;
    let earlier = first["action_id"]
        .as_str()
        .expect("the start names its action")
        .to_owned();

    // A digest of a call that is not the one the host would make now: the host declines this start
    // before its hold is looked at, and the earlier start is not proved to have passed it.
    let prepared = scene.prepared().await;
    let mut declined = scene.start_request(&prepared);
    declined["params"]["prepared"] =
        serde_json::to_value(kr_protocol::scalars::Digest256::from_bytes([9; 32]))
            .expect("a digest");
    let answer = scene
        .call("voice_start", declined)
        .expect("the host answers the declined start");
    assert!(
        answer["value"]["outcome"]["preparation_changed"].is_object(),
        "{answer}"
    );
    let state = scene.state();
    let owed = state["owed"].as_array().expect("the entries");
    assert_eq!(owed.len(), 1, "{state}");
    assert_eq!(owed[0]["action_id"], earlier.as_str(), "{state}");
    assert_eq!(owed[0]["kind"], "start_unconfirmed", "{state}");
    // The page's state drops hidden entries, so the file is read as well: the declined start left
    // no entry of its own, hidden or shown, and the earlier one is the only entry the file holds.
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(scene.phone.data.path().join("voice-kept.json")).expect("the file"),
    )
    .expect("a file");
    let kept = file["owed"].as_array().expect("the entries");
    assert_eq!(kept.len(), 1, "{file}");
    assert_eq!(kept[0]["action_id"], earlier.as_str(), "{file}");

    let held = scene
        .call("voice_start", scene.start_request(&prepared))
        .expect_err("the host still holds the device");
    assert_eq!(held["code"], "DRAFT_CONFLICT", "{held}");
    assert_eq!(held["start_again_for"], earlier.as_str(), "{held}");
    scene.stop_host().await;
}

/// KR-REQ-23.24: a start the host refused for its hold, whose refusal the device never heard, is
/// told that refusal when it asks again, and the refusal still names the earlier start: the hold's
/// refusal is the host's answer to the start itself, so it is never read as an unknown start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_the_hold_refused_whose_answer_was_lost_is_told_the_holds_refusal_when_it_asks_again()
 {
    let timings = Timings {
        // No bound of time decides this case: the first start is answered by the host, the answer
        // to the second start is lost by the test's own control, and its first question is held
        // until the host has finished that start.
        start_within: Duration::from_secs(600),
        host_within: Duration::from_secs(600),
        ..asking_again()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    scene.stand_in.lose_creation_answers(true);
    let first = scene.start().await;
    let earlier = first["action_id"]
        .as_str()
        .expect("the start names its action")
        .to_owned();
    assert_eq!(
        scene.link.sent(HostMethod::VoiceStart),
        1,
        "the first start was sent once"
    );
    // The second start reaches the host, which refuses it for the hold; the refusal is lost on the
    // way back, and the device asks again under the same action.
    scene
        .link
        .lose_only_the_answer_after(1, HostMethod::VoiceStart);
    scene.link.hold_request_after(1, HostMethod::VoiceStart);
    let prepared = scene.prepared().await;
    let asking = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    scene.link.until_request_held().await;
    scene
        .link
        .until_the_host_answers(2, HostMethod::VoiceStart)
        .await;
    scene.link.release_request();
    let held = asking
        .await
        .expect("the start ran")
        .expect_err("the repeat is answered with the hold's refusal");
    assert_eq!(held["code"], "DRAFT_CONFLICT", "{held}");
    assert_eq!(held["start_again_for"], earlier.as_str(), "{held}");
    assert_eq!(
        scene.stand_in.count("/api/voice/sessions"),
        1,
        "the refused start asked the service for nothing"
    );
    let state = scene.state();
    let owed = state["owed"].as_array().expect("the entries");
    assert_eq!(owed.len(), 1, "no unknown start is added: {state}");
    assert_eq!(owed[0]["action_id"], earlier.as_str(), "{state}");
    assert_eq!(owed[0]["kind"], "start_unconfirmed", "{state}");
    // The page's state drops hidden entries, so the file is read as well: the refused start left
    // no entry of its own, and the earlier one is the only entry the file holds.
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(scene.phone.data.path().join("voice-kept.json")).expect("the file"),
    )
    .expect("a file");
    let kept = file["owed"].as_array().expect("the entries");
    assert_eq!(kept.len(), 1, "{file}");
    assert_eq!(kept[0]["action_id"], earlier.as_str(), "{file}");
    scene.stop_host().await;
}

/// Timings and deadlines that leave the voice service all the time a test holds one of its
/// answers for: the product's own bounds never decide the interleaving.
fn waiting_on_the_service() -> (Timings, HttpDeadlines) {
    let long = Duration::from_secs(300);
    (
        Timings {
            close_within: long,
            ..quick()
        },
        HttpDeadlines {
            connect: Duration::from_secs(5),
            read: long,
            total: long,
        },
    )
}

/// KR-REQ-23.24: a start that is still on its way to the host when the application ends reaches
/// the host after the next launch's first start has passed and finished, and the host still holds
/// the device for it. The launch's next plain start is refused in the first start's words, the
/// refusal offers "Start again" for that start, which the launch still keeps although the later
/// start passed, and the start that names it reaches the host and is admitted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_that_reaches_the_host_after_the_next_launch_passed_is_still_named_by_that_launch()
{
    let timings = Timings {
        // The first start is held on its way by the test's own control: no bound of time decides
        // this case.
        start_within: Duration::from_secs(600),
        host_within: Duration::from_secs(600),
        ..quick()
    };
    let mut scene = scene_with(timings, Some(phone_grant(PHONE_TOKEN, 3600)), None).await;
    let handle = scene.phone.companion.app.handle().clone();
    let reach = || -> Arc<dyn companion_tauri::voice::HostReach> {
        Arc::new(companion_tauri::voice::AppReach::new(handle.clone()))
    };

    // The first start is held before the host reads it, and the file holds its entry.
    scene.link.hold_next_request(HostMethod::VoiceStart);
    let prepared = scene.prepared().await;
    let first = scene
        .phone
        .companion
        .start_call("voice_start", scene.start_request(&prepared));
    scene.link.until_request_held().await;
    let file = kept_file_where(scene.phone.data.path(), |file| {
        file["owed"]
            .as_array()
            .is_some_and(|owed| owed.len() == 1 && owed[0]["kind"] == "start_unknown")
    })
    .await;
    let earlier = file["owed"][0]["action_id"]
        .as_str()
        .expect("the start names its action")
        .to_owned();
    // The notice has no time lapse in the file the next launch reads: a finite time written there
    // would lapse it while the host may still hold the device.
    assert_eq!(
        milliseconds(&file["owed"][0]["until_ms"]),
        u64::MAX,
        "{file}"
    );

    // The application ends here: the next launch reads the file this one left, and its first start
    // passes the host while the first is still on its way.
    let directory = copy_of_the_kept_file(scene.phone.data.path(), "next-launch");
    let launched = calls_on_phone(
        ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(&directory),
    );
    launched.know_pairings(companion_tauri::hosts::pairing_known(handle.clone()));
    assert!(
        as_read(&launched.state(None))["owed"]
            .as_array()
            .expect("the entries")
            .iter()
            .any(|owed| owed["action_id"] == earlier.as_str()),
        "the launch shows the notice of the start the host never answered"
    );
    let prepared = scene.prepared().await;
    let second = launched
        .start(
            request_of(&scene, &prepared),
            reach(),
            Arc::clone(&scene.tokens),
        )
        .await
        .expect("the launch's first start passes the host");
    assert!(
        matches!(&second, companion_tauri::voice::Started::Result(_)),
        "the host answered the launch's start with its call"
    );
    let _ = launched.stop(None, &*reach()).await;
    kept_file_where(&directory, |file| {
        file["owed"].as_array().is_some_and(|owed| {
            owed.iter().any(|owed| {
                owed["action_id"] == earlier.as_str() && owed["kind"] == "start_unanswered"
            })
        })
    })
    .await;

    // The first start reaches the host now, and the service cannot say what became of it.
    scene.stand_in.lose_creation_answers(true);
    scene.link.release_request();
    let late = first
        .await
        .expect("the first start ran")
        .expect("the host answers the first start");
    assert!(
        late["value"]["outcome"]["creation_unknown"].is_object(),
        "the host could not learn what became of the late start: {late}"
    );

    // A plain start of the launch is held, in words that name the late start, and the launch offers
    // that start for "Start again" although a later start of its own passed.
    let prepared = scene.prepared().await;
    let asked = scene.stand_in.count("/api/voice/sessions");
    let Err(held) = launched
        .start(
            request_of(&scene, &prepared),
            reach(),
            Arc::clone(&scene.tokens),
        )
        .await
    else {
        panic!("the host holds the device for the late start, and the start is refused");
    };
    assert_eq!(
        held.code,
        kr_protocol::error::ErrorCode::DraftConflict,
        "{held:?}"
    );
    assert_eq!(
        held.start_again_for.as_deref(),
        Some(earlier.as_str()),
        "the launch offers the late start: {held:?}"
    );
    assert_eq!(
        scene.stand_in.count("/api/voice/sessions"),
        asked,
        "the held start asked the service for nothing"
    );

    // The start that names it reaches the host and is admitted.
    scene.stand_in.lose_creation_answers(false);
    let mut again = request_of(&scene, &prepared);
    again.after = Some(earlier.parse().expect("an action identifier"));
    let recovered = launched
        .start(again, reach(), Arc::clone(&scene.tokens))
        .await
        .expect("a start that names the standing start passes the hold");
    assert!(
        matches!(&recovered, companion_tauri::voice::Started::Result(result)
            if matches!(result.outcome, kr_protocol::voice::VoiceStartOutcome::Started { .. })),
        "the host admitted the named start with a call of its own"
    );
    assert_eq!(
        scene.stand_in.count("/api/voice/sessions"),
        asked + 1,
        "the named start asked the service once"
    );
    let _ = launched.stop(None, &*reach()).await;
    scene.stop_host().await;
}

/// A call whose close the voice service has not confirmed, though this device asked, is owed until
/// the call's own limit has passed, and a new start inside the window in which the answer is
/// awaited does not lose it. The device says it is still finalising while the earlier call's answer
/// is out, however many calls came and went meanwhile, so that a screen goes on reading.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_inside_the_finalise_window_keeps_the_previous_calls_unconfirmed_close_owed() {
    let (timings, deadlines) = waiting_on_the_service();
    let mut scene = scene_over(
        timings,
        Some(phone_grant(PHONE_TOKEN, 3600)),
        None,
        deadlines,
    )
    .await;
    let first = scene.start().await;
    let call = &first["value"]["outcome"]["started"]["session"];
    let first_session = call["voice_session_id"].clone();
    let first_closes = milliseconds(&call["closes_at_ms"]);
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    // The service cannot be asked to close the call by anyone: the host's close is refused at once,
    // the control's is refused, and the phone's own is held, then refused.
    scene.stand_in.refuse_the_hosts_closes();
    scene.stand_in.hold_then_refuse_the_first_phone_close();
    scene.stand_in.control().provider_down(true);

    let closure = scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the stop is answered");
    assert_eq!(
        closure["host_failure"],
        serde_json::Value::Null,
        "{closure}"
    );
    tokio::time::timeout(WATCHDOG, async {
        while scene.stand_in.phone_closes() == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the device asked the service to close the call over its own route");

    // The window is open: a second call starts, runs, and ends with its closure confirmed by its
    // control, while the first call's answer is still out.
    scene.stand_in.control().provider_down(false);
    let _second = scene.start().await;
    scene
        .state_where("the second call's control", |state| {
            state["control"] == "connected"
        })
        .await;
    let _ = scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the second stop is answered");
    let second_over = scene
        .state_where("the second call's closure confirmed", |state| {
            state["ended"]["broker"] == "closed"
        })
        .await;
    // The first call's answer is awaited still: the device says so, and owes nothing yet.
    assert_eq!(second_over["finalising"], true, "{second_over}");
    assert!(
        second_over["owed"]
            .as_array()
            .is_some_and(|owed| owed.iter().all(|each| each["kind"] != "service_close")),
        "{second_over}"
    );

    scene.stand_in.release_the_held_phone_close();
    let owed = scene
        .state_where("the first call's unconfirmed close owed", |state| {
            state["owed"]
                .as_array()
                .is_some_and(|owed| owed.iter().any(|each| each["kind"] == "service_close"))
        })
        .await;
    assert_eq!(owed["finalising"], false, "{owed}");
    let entries: Vec<&serde_json::Value> = owed["owed"]
        .as_array()
        .expect("the entries")
        .iter()
        .filter(|each| each["kind"] == "service_close")
        .collect();
    assert_eq!(entries.len(), 1, "{owed}");
    assert_eq!(entries[0]["voice_session_id"], first_session, "{owed}");
    assert_eq!(
        milliseconds(&entries[0]["until_ms"]),
        first_closes + 120_000,
        "{owed}"
    );
    scene.stop_host().await;
}

/// An owner that fails while the service will not close its call leaves the supervisor to end it,
/// and the supervisor owes what the service did not confirm as the owner would have: the notice
/// outlives the next call's start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_supervisor_that_ends_a_call_the_service_will_not_close_owes_it_after_the_next_start() {
    let (timings, deadlines) = waiting_on_the_service();
    let mut scene = scene_over(
        timings,
        Some(phone_grant(PHONE_TOKEN, 3600)),
        None,
        deadlines,
    )
    .await;
    let prepared = scene.prepared().await;
    let reach = failing_reach(&scene, FailsAt::Pairing, 0);
    let calls = scene.phone.companion.app.state::<Calls>();
    let started = calls
        .start(
            request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await
        .expect("a call starts");
    let companion_tauri::voice::Started::Result(result) = started else {
        panic!("the host answered with a result");
    };
    let kr_protocol::voice::VoiceStartOutcome::Started { session } = result.outcome else {
        panic!("the call runs");
    };
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;
    scene.stand_in.refuse_the_hosts_closes();
    scene.stand_in.hold_then_refuse_the_first_phone_close();

    reach.told.store(1, Ordering::SeqCst);

    // The supervisor asks the service over the phone's own route, which holds the answer.
    tokio::time::timeout(WATCHDOG, async {
        while scene.stand_in.phone_closes() == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the supervisor asked the service to close the call");
    scene.stand_in.release_the_held_phone_close();
    scene
        .state_where("the supervisor's end", |state| {
            state["ended"]["cause"] == "owner_failed"
                && state["setting_up"] == false
                && state["finalising"] == false
        })
        .await;

    // The next call starts, and the notice is still owed.
    let _again = scene.start().await;
    let later = scene.state();
    let entries: Vec<&serde_json::Value> = later["owed"]
        .as_array()
        .expect("the entries")
        .iter()
        .filter(|each| each["kind"] == "service_close")
        .collect();
    assert_eq!(entries.len(), 1, "{later}");
    assert_eq!(
        entries[0]["voice_session_id"],
        serde_json::to_value(session.voice_session_id).expect("a value"),
        "{later}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// Makes the kept file one the system refuses to read, as a phone's is before its first unlock: the
/// file is put aside, and a link that leads back to itself stands where it was, which cannot be
/// opened by anyone.
#[cfg(unix)]
fn lock_the_kept_file(directory: &std::path::Path) {
    let file = directory.join("voice-kept.json");
    std::fs::rename(&file, directory.join("voice-kept.locked")).expect("the file is put aside");
    std::os::unix::fs::symlink(&file, &file).expect("a link stands where the file was");
}

/// The unlock: the file can be read again. What stood where it was must still be the link, or the
/// file that could not be read was written over.
#[cfg(unix)]
fn unlock_the_kept_file(directory: &std::path::Path) {
    let file = directory.join("voice-kept.json");
    assert!(
        std::fs::symlink_metadata(&file)
            .expect("the file is there")
            .file_type()
            .is_symlink(),
        "the file that could not be read was written over"
    );
    // One step, so that no reader of the record sees the file missing between the link going and
    // the file coming back: a missing file is nothing kept, and the device reads the record from
    // the moment a call ends, not only when a test asks.
    std::fs::rename(directory.join("voice-kept.locked"), &file).expect("the file is back");
}

/// What this device owes the host `host`, for the voice session `voice_session_id`.
#[cfg(unix)]
fn owed_to(
    host: (kr_protocol::ids::DeviceId, kr_protocol::ids::EnvironmentId),
    voice_session_id: kr_protocol::ids::VoiceSessionId,
) -> companion_tauri::voice::OwedView {
    companion_tauri::voice::OwedView {
        kind: "revocation".to_owned(),
        words: "The host did not answer.".to_owned(),
        action_id: None,
        voice_session_id: Some(voice_session_id.to_string()),
        until_ms: now_ms() + 1_800_000,
        host_reference: "a-host".to_owned(),
        host_name: "A host".to_owned(),
        host: Some(host),
        pairing: None,
    }
}

/// A phone that iOS starts before its first unlock cannot read the file of what a call left owed,
/// and a file that cannot be read is not an empty one. The device says nothing is owed only until
/// the file can be read; when the host is reached after the unlock it reads the file again first,
/// and asks the host for what it holds, without another launch.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_the_system_refused_to_read_is_read_again_when_the_host_is_reached() {
    let mut scene = scene().await;
    scene.stand_in.end_the_control_when_a_call_is_closed();
    let started = scene.start().await;
    let live: kr_protocol::ids::VoiceSessionId = started["value"]["outcome"]["started"]["session"]
        ["voice_session_id"]
        .as_str()
        .expect("a voice session")
        .parse()
        .expect("an identifier");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    let this_host = (host.host_device_id, connection.environment_id());
    // Two revocations are owed to the host: one for a voice session it does not hold, which its
    // answer settles, and one for the call it holds, which its revocation settles.
    let unknown = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let directory = scene.phone.data.path().join("relaunch-locked");
    Kept::at(&directory)
        .write(&companion_tauri::voice::KeptVoice {
            owed: vec![owed_to(this_host, unknown), owed_to(this_host, live)],
            note: None,
        })
        .expect("the file is written");
    lock_the_kept_file(&directory);

    let relaunched = calls_on_phone(
        ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(&directory),
    );
    assert!(
        relaunched.state(None).owed.is_empty(),
        "nothing can be told of a file that cannot be read"
    );

    unlock_the_kept_file(&directory);
    relaunched.host_reached(
        host.host_device_id,
        connection.environment_id(),
        connection.session(),
    );

    // The host was asked for what the file held, and revoked the grant of the call it holds.
    scene
        .state_where("the call the host revoked, ended", |state| {
            state["running"] == false && state["ended"].is_object()
        })
        .await;
    // Both entries are settled, and the file the system could not read says so.
    kept_file_where(&directory, |file| {
        file["owed"].as_array().is_some_and(Vec::is_empty)
    })
    .await;
    scene.stop_host().await;
}

/// A start whose record the system refuses to read is refused before the host is asked, so nothing
/// this launch does is written over what the file holds; once the file can be read, what it holds
/// is read first and is still there.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_over_a_record_the_system_refused_to_read_is_refused_and_the_record_is_not_written_over()
 {
    let mut scene = scene().await;
    scene.stand_in.treat_as_another_account(PHONE_TOKEN);
    let prepared = scene.prepared().await;
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    let this_host = (host.host_device_id, connection.environment_id());
    let earlier = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let directory = scene.phone.data.path().join("relaunch-locked-written");
    Kept::at(&directory)
        .write(&companion_tauri::voice::KeptVoice {
            owed: vec![owed_to(this_host, earlier)],
            note: None,
        })
        .expect("the file is written");
    lock_the_kept_file(&directory);

    let relaunched = calls_on_phone(
        Arc::clone(&scene.platform) as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(&directory),
    );
    // A start whose record cannot be read is refused before the host is asked.
    let reach = Arc::new(companion_tauri::voice::AppReach::new(
        scene.phone.companion.app.handle().clone(),
    )) as Arc<dyn companion_tauri::voice::HostReach>;
    let Err(refused) = relaunched
        .start(
            request_of(&scene, &prepared),
            reach,
            Arc::clone(&scene.tokens),
        )
        .await
    else {
        panic!("a start whose record cannot be read is refused");
    };
    assert!(
        refused
            .message
            .starts_with("Nothing was sent. This device could not save a record of this start"),
        "{}",
        refused.message
    );
    assert!(
        relaunched.state(None).owed.is_empty(),
        "nothing is told of a file that cannot be read"
    );

    // The unlock checks that nothing was written over the file; the next use reads it.
    unlock_the_kept_file(&directory);
    let state = relaunched.state(None);
    assert_eq!(state.owed.len(), 1, "{state:?}");
    assert_eq!(
        state.owed[0].voice_session_id.as_deref(),
        Some(earlier.to_string().as_str())
    );
    let file = kept_file_where(&directory, |file| {
        file["owed"].as_array().is_some_and(|owed| owed.len() == 1)
    })
    .await;
    assert_eq!(file["owed"][0]["voice_session_id"], earlier.to_string());
    scene.stop_host().await;
}

/// A stop that names a voice session the host holds, made after the file's unlock and before anything
/// else reads the record, settles the entry the file held for it: the entry is taken up first, and
/// then removed, in memory and in the file.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_named_stop_after_the_unlock_settles_the_entry_the_file_held() {
    let mut scene = scene().await;
    scene.stand_in.end_the_control_when_a_call_is_closed();
    let started = scene.start().await;
    let live: kr_protocol::ids::VoiceSessionId = started["value"]["outcome"]["started"]["session"]
        ["voice_session_id"]
        .as_str()
        .expect("a voice session")
        .parse()
        .expect("an identifier");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    let this_host = (host.host_device_id, connection.environment_id());
    let directory = scene.phone.data.path().join("relaunch-locked-named");
    Kept::at(&directory)
        .write(&companion_tauri::voice::KeptVoice {
            owed: vec![owed_to(this_host, live)],
            note: None,
        })
        .expect("the file is written");
    lock_the_kept_file(&directory);
    let relaunched = calls_on_phone(
        ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(&directory),
    );
    unlock_the_kept_file(&directory);
    let reach = companion_tauri::voice::AppReach::new(scene.phone.companion.app.handle().clone());

    // Nothing has read the record since the launch: the stop is the first use.
    let closed = relaunched
        .stop(Some(live), &reach)
        .await
        .expect("the host is asked");

    assert!(
        matches!(closed.host, companion_tauri::voice::HostEnd::Revoked { .. }),
        "{closed:?}"
    );
    kept_file_where(&directory, |file| {
        file["owed"].as_array().is_some_and(Vec::is_empty)
    })
    .await;
    assert!(relaunched.state(None).owed.is_empty());
    scene.stop_host().await;
}

/* ---------------------------------------------------------------------------------------------- */
/* Spoken delegations                                                                             */
/* ---------------------------------------------------------------------------------------------- */
//
// With the constant off, which is what every shipped build holds, a delegation the provider
// announces is answered to the model that nothing was done and nothing reaches the host. A case
// turns the acceptance on for its own calls through the setter that exists only in test and debug
// builds. Each negative case asserts the cause the row shows and that the host was sent no
// `voice.delegate`; each is read beside the positive case that shows the same call handing a
// request over when nothing is wrong.

use kr_protocol::method::Method as HostMethod;

/// Timings of a call that hands spoken delegations to the host: a short wait for what was said
/// before a delegation, and a capture proof that stays young long enough that a loaded machine does
/// not age it. No case depends on how long the wait is. The voice service's announcement comes on
/// another path than the provider's data channel, so a case sends the provider's delegation only
/// once the owner has read the announcement, and a case that has to hold a delegation's proof, the
/// news behind its marker or a write holds them with the stand-in's own holds, which it releases
/// itself. The deadline for reading the news up to a marker, and the time the host is given to
/// answer a write, are the watchdog's, so that no held step runs against a deadline of the call's
/// own: a case whose subject is one of them sets its own.
fn delegating_timings() -> Timings {
    Timings {
        delegation_wait: Duration::from_millis(20),
        proof_age: Duration::from_secs(10),
        drain_within: WATCHDOG,
        host_within: WATCHDOG,
        session_name_within: WATCHDOG,
        ..quick()
    }
}

/// A scene over `sessions` real sessions whose calls hand spoken delegations to the host.
async fn delegating_with(timings: Timings, sessions: u64) -> Scene {
    let scene = scene_built(
        timings,
        Some(phone_grant(PHONE_TOKEN, 3600)),
        None,
        HttpDeadlines::default(),
        sessions,
    )
    .await;
    scene
        .phone
        .companion
        .app
        .state::<Calls>()
        .accept_host_delegations(true);
    scene
}

async fn delegating() -> Scene {
    delegating_with(delegating_timings(), 1).await
}

/// Starts the call, waits for its control, and has native code show the recorder delivering.
async fn calling(scene: &Scene) {
    scene.start().await;
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    scene.platform.show_progress_age(Some(10));
}

fn fragment(start_ms: u64, end_ms: u64, text: &str) -> serde_json::Value {
    json!({
        "type": "session.input_transcript.delta",
        "event_id": format!("event_{start_ms}"),
        "start_ms": start_ms,
        "end_ms": end_ms,
        "delta": text,
    })
}

fn delegation_event(id: &str, offset_ms: u64) -> serde_json::Value {
    json!({
        "type": "session.delegation.created",
        "event_id": format!("event_{id}"),
        "offset_ms": offset_ms,
        "delegation": { "id": id, "type": "delegation", "target": "client" },
    })
}

/// The provider's transcript of `words` said from `start_ms`, one fragment of 200 ms for each
/// word, with no silence between them. Returns where the last word ends.
fn speak(scene: &Scene, start_ms: u64, words: &str) -> u64 {
    let mut at = start_ms;
    for word in words.split_whitespace() {
        scene
            .platform
            .tell_provider(&fragment(at, at + 200, &format!(" {word}")));
        at += 200;
    }
    at
}

/// A first sentence that comes to nothing: the model delegates it, and it is refused as the first
/// of the call, which spends it. What is said after it is not the first of the call.
async fn chatter(scene: &Scene) {
    speak(scene, 0, "hello there");
    ask(scene, "d-0", 200).await;
    let row = row_reaching(scene, "d-0", "refused").await;
    assert_eq!(row["cause"], "first_fragment");
}

/// The delegation the model creates when the last of `words` was said, announced by the voice
/// service first and by the provider's data channel after it: the two come on paths that nothing
/// orders, so the provider's is told once the owner has read the voice service's.
async fn ask(scene: &Scene, id: &str, offset_ms: u64) {
    scene.stand_in.control().announce(id, offset_ms);
    until_announced(scene, id, offset_ms).await;
    scene
        .platform
        .tell_provider(&delegation_event(id, offset_ms));
}

/// Waits until the owner has read the voice service's announcement of the delegation `id`.
async fn until_announced(scene: &Scene, id: &str, offset_ms: u64) {
    let calls = scene.phone.companion.app.state::<Calls>();
    tokio::time::timeout(WATCHDOG, async {
        while !calls.has_read_announcement(id, offset_ms) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the owner reads the voice service's announcement");
}

/// Waits until the owner has acted on the answer to the capture proof the delegation `id` asked
/// for. News held behind the proof's marker is told after this, so that an owner that did not wait
/// for the marker has acted on the proof before the news it should have waited for is read.
async fn until_proof_handled(scene: &Scene, id: &str) {
    let calls = scene.phone.companion.app.state::<Calls>();
    tokio::time::timeout(WATCHDOG, async {
        while !calls.has_handled_proof(id) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the owner acts on the proof's answer");
}

fn row_of(state: &serde_json::Value, id: &str) -> Option<serde_json::Value> {
    state["delegations"]
        .as_array()?
        .iter()
        .find(|row| row["delegation_id"] == id)
        .cloned()
}

/// Waits until the row of the delegation `id` is in the state `wanted`, and returns it.
async fn row_reaching(scene: &Scene, id: &str, wanted: &str) -> serde_json::Value {
    let state = scene
        .state_where(&format!("{id} {wanted}"), |state| {
            row_of(state, id).is_some_and(|row| row["state"] == wanted)
        })
        .await;
    row_of(&state, id).expect("the row")
}

/// Waits until the delegation `id` is no longer being collected or asked about, and returns its row:
/// a case that wants to say what became of it reads it here, so that a call that did the wrong thing
/// fails on what it did and does not wait for what it never did.
async fn row_settled(scene: &Scene, id: &str) -> serde_json::Value {
    let state = scene
        .state_where(&format!("{id} settled"), |state| {
            row_of(state, id)
                .is_some_and(|row| !matches!(row["state"].as_str(), Some("collecting" | "asking")))
        })
        .await;
    row_of(&state, id).expect("the row")
}

/// What the host was sent of `voice.delegate`.
fn at_the_host(scene: &Scene) -> usize {
    scene.link.sent(HostMethod::VoiceDelegate)
}

/// Waits until the owner has read the answer of the ceremony the confirmation of the delegation `id`
/// asked for, and acted on it or dropped it: what a case says was not signed after a late answer is
/// said after this.
async fn until_the_ceremony_is_handled(scene: &Scene, id: &str) {
    let calls = scene.phone.companion.app.state::<Calls>();
    tokio::time::timeout(WATCHDOG, async {
        while !calls.has_handled_ceremony(id) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the owner reads the ceremony's answer");
}

/// Waits until the call has asked native code for `count` capture proofs with a marker.
async fn until_proofs_are_asked(scene: &Scene, count: usize) {
    tokio::time::timeout(WATCHDOG, async {
        while scene
            .platform
            .commands()
            .iter()
            .filter(|command| *command == "capture_proof:barrier")
            .count()
            < count
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the call asks native code for its proofs");
}

/// Waits until the call has asked native code for the proof it takes just before a write.
async fn until_a_proof_is_asked_at_use(scene: &Scene) {
    tokio::time::timeout(WATCHDOG, async {
        while !scene
            .platform
            .commands()
            .iter()
            .any(|command| command == "capture_proof")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the request is composed and its proof asked for");
}

/// What the model was told of the delegation `id`, in the order it was told.
fn told_of(scene: &Scene, id: &str) -> Vec<String> {
    scene
        .stand_in
        .control()
        .report()
        .sent
        .iter()
        .filter(|sent| sent.delegation.as_deref() == Some(id))
        .filter_map(|sent| sent.content.clone())
        .collect()
}

/// What the call's problems say, by kind.
fn kinds_of(state: &serde_json::Value) -> Vec<String> {
    problems_of(state)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect()
}

/// A call over a real session, a first sentence said and a status asked for after a pause: the
/// host is sent one `voice.delegate`, reads the session, and the model is told what it reports.
/// With nothing wrong this is what every negative case below is read beside. The model is told on
/// attaching that the phone can ask the computer, not that it cannot; the voice service's own
/// announcement of the delegation says nothing of what was done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_status_asked_for_after_a_pause_is_handed_to_the_host_and_performed() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "performed").await;

    assert_eq!(row["offset_ms"], end - 200);
    assert_eq!(at_the_host(&scene), 1, "the host was sent the one request");
    scene
        .state_where("the model told", |state| {
            row_of(state, "d-1").is_some_and(|row| row["told"] == true)
        })
        .await;
    let told = told_of(&scene, "d-1");
    assert_eq!(told.len(), 1, "told once, and not that nothing was done");
    assert!(!told[0].contains("Nothing was done"), "{told:?}");
    let instructions: Vec<String> = scene
        .stand_in
        .control()
        .report()
        .sent
        .iter()
        .filter(|sent| sent.command == "instructions")
        .filter_map(|sent| sent.content.clone())
        .collect();
    assert!(
        instructions.iter().any(|words| words.contains("can ask")),
        "the attach words say the phone can ask: {instructions:?}"
    );
    assert!(
        !instructions
            .iter()
            .any(|words| words.contains("cannot act")),
        "and not that it cannot act: {instructions:?}"
    );
    // The request was answered, so the end has nothing to say of one that may have been carried out.
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let state = scene
        .state_where("an end", |state| state["ended"].is_object())
        .await;
    let words = state["ended"]["words"].as_str().expect("words");
    assert!(!words.contains("may or may not"), "{words}");
    scene.stop_host().await;
}

/// A second request said after the first, past the exclusion gap, is a set of its own: the first's
/// fragments were used and are not in it, so the host reads each as the one request it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_utterance_after_the_first_is_a_set_of_its_own() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let first = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", first - 200).await;
    row_reaching(&scene, "d-1", "performed").await;

    let second = speak(&scene, 12_000, "status");
    ask(&scene, "d-2", second - 200).await;

    row_reaching(&scene, "d-2", "performed").await;
    assert_eq!(at_the_host(&scene), 2);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The first thing a person says in a call never acts: the device cannot hear what was said before
/// capture first opened, and a person can say "do not" before it. The host is sent nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_utterance_of_a_call_never_acts() {
    let mut scene = delegating().await;
    calling(&scene).await;
    let end = speak(&scene, 0, "what is the status");
    ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "refused").await;

    assert_eq!(row["cause"], "first_fragment");
    assert_eq!(at_the_host(&scene), 0);
    let state = scene.state();
    assert!(
        !kinds_of(&state).contains(&"spoken_requests".to_owned()),
        "a refused set leaves the call as it was: {state}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// KR-REQ-15.36 and KR-ACC-014: a change in capture before the set is complete refuses it: the
/// proof is held while the person mutes, the system interrupts, the route changes, the system
/// suspends the application or the microphone goes, and the call is tainted by the news and by the
/// record that shows the break. The call is tainted for good, so the same command said again after
/// the capture is back is refused too, for the same cause. The host is sent nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capture_change_before_the_set_is_complete_refuses_it_and_every_later_one() {
    for state in [
        CaptureState::MutedByPerson,
        CaptureState::Interrupted,
        CaptureState::RouteChanging,
        CaptureState::SuspendedBySystem,
        CaptureState::Unavailable,
    ] {
        let mut scene = delegating().await;
        calling(&scene).await;
        chatter(&scene).await;
        scene.platform.hold("capture_proof");
        let end = speak(&scene, 6_000, "what is the status");
        ask(&scene, "d-1", end - 200).await;
        until_proofs_are_asked(&scene, 2).await;
        scene.platform.tell(CallEvent::Capture { state });
        scene.platform.release("capture_proof");

        let row = row_settled(&scene, "d-1").await;

        assert_eq!(row["state"], "refused", "{state:?}: {row}");
        assert_eq!(row["cause"], "capture_break", "{state:?}");
        // The microphone is back, and what was said now is as clear as it can be.
        scene.platform.tell(CallEvent::Capture {
            state: CaptureState::Capturing,
        });
        let again = speak(&scene, 12_000, "status");
        ask(&scene, "d-2", again - 200).await;
        let later = row_settled(&scene, "d-2").await;
        assert_eq!(later["state"], "refused", "{state:?}: {later}");
        assert_eq!(later["cause"], "capture_break", "{state:?}");
        assert_eq!(at_the_host(&scene), 0, "{state:?}");
        assert!(kinds_of(&scene.state()).contains(&"spoken_requests".to_owned()));
        let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
        scene.stop_host().await;
    }
}

/// What native code had waiting in an earlier queue when the proof was read is told after the
/// proof's answer, and before its marker: a set is frozen at the marker and not at the answer. The
/// last word of the request waits that way, and the host reads the whole of it. The news is told
/// once the owner has acted on the proof's answer, so that an owner that did not wait for the
/// marker has frozen a set without the word by then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_waiting_in_an_earlier_queue_are_read_before_the_set_is_frozen() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the");
    scene.platform.hold("capture_proof");
    ask(&scene, "d-1", end).await;
    until_proofs_are_asked(&scene, 2).await;
    scene.platform.hold_news();
    scene
        .platform
        .tell_provider(&fragment(end, end + 200, " status"));
    scene.platform.release("capture_proof");
    until_proof_handled(&scene, "d-1").await;
    scene.platform.release_news();

    let row = row_settled(&scene, "d-1").await;

    assert_eq!(row["state"], "performed", "{row}");
    assert_eq!(at_the_host(&scene), 1);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// News lost in an earlier queue is read before the marker: the call is tainted and the set refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn news_lost_in_an_earlier_queue_is_read_before_the_marker_and_refuses_the_set() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.platform.hold("capture_proof");
    ask(&scene, "d-1", end - 200).await;
    until_proofs_are_asked(&scene, 2).await;
    scene.platform.hold_news();
    scene.platform.lose_some_news();
    scene.platform.release("capture_proof");
    until_proof_handled(&scene, "d-1").await;
    scene.platform.release_news();

    let row = row_settled(&scene, "d-1").await;

    assert_eq!(row["state"], "refused", "{row}");
    assert_eq!(row["cause"], "lost_news");
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A marker that was never read in time refuses the set as not drained. The deadline is the
/// subject, so this case keeps its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_marker_that_never_came_refuses_the_set() {
    let timings = Timings {
        drain_within: Duration::from_secs(2),
        ..delegating_timings()
    };
    let mut scene = delegating_with(timings, 1).await;
    calling(&scene).await;
    chatter(&scene).await;
    // A delegation with nothing said for it: the proof's marker is held behind the news, and never
    // read in time.
    scene.platform.hold("capture_proof");
    ask(&scene, "d-1", 5_000).await;
    until_proofs_are_asked(&scene, 2).await;
    scene.platform.hold_news();
    scene.platform.release("capture_proof");

    let not_drained = row_settled(&scene, "d-1").await;

    assert_eq!(not_drained["state"], "refused", "{not_drained}");
    assert_eq!(not_drained["cause"], "not_drained");
    assert_eq!(at_the_host(&scene), 0);
    scene.platform.release_news();
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The marker that comes late, from a proof whose delegation was dropped, stands for no other set:
/// the next request waits for its own marker, which comes behind the word that waits with it. A set
/// frozen at the abandoned proof's marker would lack the word. The delegation is dropped by the
/// loss of the host while its marker waits, so that no deadline runs against the held steps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_marker_from_an_abandoned_proof_stands_for_no_other_set() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    // A delegation with nothing said for it: its proof is answered, its marker is held behind the
    // news, and the path to the host is lost before the marker is read.
    scene.platform.hold("capture_proof");
    ask(&scene, "d-1", 5_000).await;
    until_proofs_are_asked(&scene, 2).await;
    scene.platform.hold_news();
    scene.platform.release("capture_proof");
    until_proof_handled(&scene, "d-1").await;
    scene.link.unreachable(true);
    lose_the_host(&scene);
    let dropped = row_reaching(&scene, "d-1", "not_sent").await;
    assert_eq!(dropped["cause"], "host_lost");
    scene.link.unreachable(false);
    scene
        .state_where("the host back", |state| state["host"] == "reachable")
        .await;
    // The marker of the abandoned proof arrives late.
    scene.platform.release_news();

    let second = speak(&scene, 12_000, "what is the");
    scene.platform.hold("capture_proof");
    ask(&scene, "d-2", second).await;
    until_proofs_are_asked(&scene, 3).await;
    scene.platform.hold_news();
    scene
        .platform
        .tell_provider(&fragment(second, second + 200, " status"));
    scene.platform.release("capture_proof");
    until_proof_handled(&scene, "d-2").await;
    scene.platform.release_news();

    let row = row_settled(&scene, "d-2").await;

    assert_eq!(row["state"], "performed", "{row}");
    assert_eq!(at_the_host(&scene), 1);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The voice service has to announce a delegation within the wait: an announcement read after the
/// wait is over does not vouch for the set, even when it is read before the set is frozen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_announcement_read_after_the_wait_does_not_vouch_for_the_set() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.platform.hold("capture_proof");
    scene
        .platform
        .tell_provider(&delegation_event("d-1", end - 200));
    // The proof is asked for once the wait is over, and is held.
    until_proofs_are_asked(&scene, 2).await;
    // The service announces the delegation now, and the owner reads it before the set is frozen.
    scene.stand_in.control().announce("d-1", end - 200);
    until_announced(&scene, "d-1", end - 200).await;
    scene.platform.release("capture_proof");

    let row = row_settled(&scene, "d-1").await;

    assert_eq!(row["state"], "refused", "{row}");
    assert_eq!(row["cause"], "broker_disagrees");
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The capture record, and not the news, says whether capture broke: a gap native code's record
/// shows and tells no news of refuses the set.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_break_the_record_shows_and_the_news_does_not_refuses_the_set() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.platform.hold("capture_proof");
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    until_proofs_are_asked(&scene, 2).await;
    scene.platform.show_a_gap_in_progress();
    scene.platform.release("capture_proof");

    let row = row_settled(&scene, "d-1").await;

    assert_eq!(row["state"], "refused", "{row}");
    assert_eq!(row["cause"], "capture_break");
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The proof taken just before the write is read as the one that completes a set is: a break that
/// came after the set was read and before the write taints the call, and nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_break_after_the_set_was_read_and_before_the_write_stops_the_write() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.platform.hold("capture_proof_at_use");
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    until_a_proof_is_asked_at_use(&scene).await;
    scene.platform.tell(CallEvent::Capture {
        state: CaptureState::Interrupted,
    });
    scene.platform.release("capture_proof_at_use");

    let row = row_settled(&scene, "d-1").await;

    assert_eq!(row["state"], "not_sent", "{row}");
    assert_eq!(row["cause"], "capture_break");
    assert!(kinds_of(&scene.state()).contains(&"spoken_requests".to_owned()));
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A change in capture while the request waits for the connection's turn stops the write: the proof
/// taken before the send was clean, and the news that capture closed taints the call, however much
/// time the proof has left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capture_change_while_the_request_waits_for_the_writer_stops_the_write() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    ask(&scene, "d-1", end - 200).await;
    scene.link.until_request_held().await;
    scene.platform.tell(CallEvent::Capture {
        state: CaptureState::Interrupted,
    });
    scene
        .state_where("the call tainted", |state| {
            kinds_of(state).contains(&"spoken_requests".to_owned())
        })
        .await;
    scene.link.release_request();

    let row = row_settled(&scene, "d-1").await;

    assert_eq!(row["state"], "not_sent", "{row}");
    assert_eq!(row["cause"], "capture_break");
    assert_eq!(at_the_host(&scene), 0, "nothing reached the host");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A proof that shows a break stops what waits to be written at once, and not when the news up to
/// its marker has been read: the first request was composed under a clean proof and waits for the
/// connection's turn, a second delegation's proof shows a gap that no news told, and the news behind
/// that proof's marker is never read. The first request is never written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proof_that_shows_a_break_stops_a_request_waiting_for_the_writer() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let first = speak(&scene, 6_000, "what is the status");
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    ask(&scene, "d-1", first - 200).await;
    scene.link.until_request_held().await;
    let second = speak(&scene, 12_000, "status");
    scene.platform.hold("capture_proof");
    ask(&scene, "d-2", second - 200).await;
    until_proofs_are_asked(&scene, 3).await;
    scene.platform.hold_news();
    scene.platform.show_a_gap_in_progress();
    scene.platform.release("capture_proof");
    until_proof_handled(&scene, "d-2").await;
    scene.link.release_request();
    scene.link.until_the_held_request_has_passed().await;

    assert_eq!(at_the_host(&scene), 0, "nothing reached the host");
    let row = row_settled(&scene, "d-1").await;
    assert_eq!(row["state"], "not_sent", "{row}");
    assert_eq!(row["cause"], "capture_break");
    let later = row_settled(&scene, "d-2").await;
    assert_eq!(later["state"], "refused", "{later}");
    assert_eq!(later["cause"], "capture_break");
    assert!(kinds_of(&scene.state()).contains(&"spoken_requests".to_owned()));
    scene.platform.release_news();
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A gap the capture record shows when the proof is taken just before the write, with the recorder
/// still delivering and no news of it, stops the write: the proof's own fields are read, and not
/// only how young it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gap_the_record_shows_at_the_write_stops_the_write_whatever_the_news_says() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.platform.hold("capture_proof_at_use");
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    until_a_proof_is_asked_at_use(&scene).await;
    scene.platform.show_a_gap_in_progress();
    scene.platform.release("capture_proof_at_use");

    let row = row_settled(&scene, "d-1").await;

    assert_eq!(row["state"], "not_sent", "{row}");
    assert_eq!(row["cause"], "capture_break");
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A taint that comes while the request waits for the writer stops the write: the call that is
/// tainted submits nothing, however young the proof still is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_taint_that_comes_while_the_request_waits_for_the_writer_stops_the_write() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    ask(&scene, "d-1", end - 200).await;
    scene.link.until_request_held().await;
    scene.platform.lose_some_news();
    scene
        .state_where("the call tainted", |state| {
            kinds_of(state).contains(&"spoken_requests".to_owned())
        })
        .await;
    scene.link.release_request();

    let row = row_settled(&scene, "d-1").await;

    assert_eq!(row["state"], "not_sent", "{row}");
    assert_eq!(row["cause"], "lost_news");
    assert_eq!(at_the_host(&scene), 0, "nothing reached the host");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A request the host refuses is shown as its refusal and not as one this device made, and the
/// call is not tainted by it: a request for a session the call does not reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_the_host_refuses_is_shown_as_the_hosts_refusal() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status of session seven");
    ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "host_refused").await;

    assert!(row["cause"].is_string(), "{row}");
    assert_eq!(at_the_host(&scene), 1);
    assert!(!kinds_of(&scene.state()).contains(&"spoken_requests".to_owned()));
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A provider answer that turns discontinuous transmission on can hold back quiet speech while
/// capture is on: the call vouches for nothing it says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_that_turns_discontinuous_transmission_on_refuses_every_delegation() {
    let mut scene = delegating().await;
    scene.platform.answer_with_dtx(true);
    calling(&scene).await;
    speak(&scene, 0, "hello there");
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "refused").await;

    assert_eq!(row["cause"], "dtx");
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// What the call cannot read of its data channel taints it, by the kind of what it could not read:
/// a message that is not an event, and a time that is a fraction, below zero or beyond a call's
/// longest length. The text of a message is never what tells.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_call_cannot_read_of_its_data_channel_taints_it() {
    let unreadable: [(&str, Vec<u8>); 5] = [
        ("unreadable_event", b"not json at all".to_vec()),
        (
            "fragment_time",
            br#"{"type":"session.input_transcript.delta","event_id":"e","start_ms":1000.5,"end_ms":1200,"delta":" do"}"#.to_vec(),
        ),
        (
            "fragment_time",
            br#"{"type":"session.input_transcript.delta","event_id":"e","start_ms":-1,"end_ms":1200,"delta":" do"}"#.to_vec(),
        ),
        (
            "fragment_time",
            br#"{"type":"session.input_transcript.delta","event_id":"e","start_ms":1000,"end_ms":86400001,"delta":" do"}"#.to_vec(),
        ),
        (
            "fragment_text",
            br#"{"type":"session.input_transcript.delta","event_id":"e","start_ms":1000,"end_ms":1200,"delta":""}"#.to_vec(),
        ),
    ];
    for (cause, bytes) in unreadable {
        let mut scene = delegating().await;
        calling(&scene).await;
        chatter(&scene).await;
        scene.platform.tell_provider_bytes(bytes);
        let end = speak(&scene, 6_000, "what is the status");
        ask(&scene, "d-1", end - 200).await;

        let row = row_reaching(&scene, "d-1", "refused").await;

        assert_eq!(row["cause"], cause);
        assert_eq!(at_the_host(&scene), 0, "{cause}");
        let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
        scene.stop_host().await;
    }
}

/// Fragments whose intervals overlap, and fragments that run backwards, taint the call: the stream
/// is not one the gate can read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fragments_that_overlap_or_run_backwards_taint_the_call() {
    for (cause, early, late) in [
        ("overlap", (6_000, 6_400), (6_200, 6_600)),
        ("fragment_order", (6_000, 6_200), (5_000, 5_200)),
    ] {
        let mut scene = delegating().await;
        calling(&scene).await;
        chatter(&scene).await;
        scene
            .platform
            .tell_provider(&fragment(early.0, early.1, " what"));
        scene
            .platform
            .tell_provider(&fragment(late.0, late.1, " status"));
        ask(&scene, "d-1", 6_600).await;

        let row = row_reaching(&scene, "d-1", "refused").await;

        assert_eq!(row["cause"], cause);
        assert_eq!(at_the_host(&scene), 0, "{cause}");
        let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
        scene.stop_host().await;
    }
}

/// A fragment that belongs to a request and arrives after the request was read taints the call and
/// is told. What the host did about the request stands: the earlier outcome is kept, and nothing
/// more is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fragment_that_arrives_after_its_set_was_read_taints_the_call() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end).await;
    row_reaching(&scene, "d-1", "performed").await;

    scene
        .platform
        .tell_provider(&fragment(end, end + 200, " not"));

    let state = scene
        .state_where("the call tainted", |state| {
            kinds_of(state).contains(&"spoken_requests".to_owned())
        })
        .await;
    assert_eq!(
        row_of(&state, "d-1").expect("the row")["state"],
        "performed"
    );
    assert_eq!(at_the_host(&scene), 1, "the earlier request, and no other");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A delegation the voice service did not announce at the same offset is not vouched for: it is
/// refused when the service announced another offset, and when it announced none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delegation_the_voice_service_does_not_announce_as_the_provider_did_is_refused() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.stand_in.control().announce("d-1", end + 1_000);
    scene
        .platform
        .tell_provider(&delegation_event("d-1", end - 200));
    let row = row_reaching(&scene, "d-1", "refused").await;
    assert_eq!(row["cause"], "broker_disagrees");

    let again = speak(&scene, 12_000, "status");
    scene
        .platform
        .tell_provider(&delegation_event("d-2", again - 200));
    let silent = row_reaching(&scene, "d-2", "refused").await;
    assert_eq!(silent["cause"], "broker_disagrees");
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A proof that shows no sign of the recorder's progress, or one too old, is not one a request is
/// written on: nothing is written, and the same words can be said again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proof_that_is_not_young_is_not_written_on() {
    let timings = Timings {
        proof_age: Duration::from_millis(500),
        ..delegating_timings()
    };
    for age in [None, Some(500)] {
        let mut scene = delegating_with(timings, 1).await;
        calling(&scene).await;
        scene.platform.show_progress_age(age);
        chatter(&scene).await;
        let end = speak(&scene, 6_000, "what is the status");
        ask(&scene, "d-1", end - 200).await;

        let row = row_reaching(&scene, "d-1", "not_sent").await;

        assert_eq!(row["cause"], "stale_proof", "{age:?}");
        assert_eq!(at_the_host(&scene), 0, "{age:?}");
        // The call is not tainted by it: the recorder shows again, and the same words are heard.
        scene.platform.show_progress_age(Some(10));
        let again = speak(&scene, 12_000, "what is the status");
        ask(&scene, "d-2", again - 200).await;
        row_reaching(&scene, "d-2", "performed").await;
        assert_eq!(at_the_host(&scene), 1);
        let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
        scene.stop_host().await;
    }
}

/// The age of a proof is bounded where the request is written, not where it is asked for: a
/// writer that is held past the bound writes nothing, and the host is sent nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_whose_proof_ran_out_while_the_writer_was_held_is_never_written() {
    let timings = Timings {
        proof_age: Duration::from_millis(300),
        ..delegating_timings()
    };
    let mut scene = delegating_with(timings, 1).await;
    calling(&scene).await;
    scene.platform.show_progress_age(Some(0));
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    ask(&scene, "d-1", end - 200).await;
    scene.link.until_request_held().await;
    // The proof is as old as the bound by the time the writer is let go, whatever else runs.
    tokio::time::sleep(Duration::from_millis(900)).await;
    scene.link.release_request();

    let row = row_reaching(&scene, "d-1", "not_sent").await;

    assert_eq!(row["cause"], "stale_proof");
    assert_eq!(at_the_host(&scene), 0, "nothing reached the host");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A request that waits at the writer while its connection loses the means to write is not sent,
/// and the cause is the path to the host, not the age of a proof that is young: the host is told
/// nothing, and the row says that the path was lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_whose_connection_can_write_no_more_is_not_sent_for_the_lost_path() {
    let mut scene = delegating().await;
    calling(&scene).await;
    scene.platform.show_progress_age(Some(0));
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    ask(&scene, "d-1", end - 200).await;
    scene.link.until_request_held().await;
    scene.link.lose_the_write_side_of_live_connections();
    scene.link.release_request();

    let row = row_reaching(&scene, "d-1", "not_sent").await;

    assert_eq!(row["cause"], "host_lost", "{row}");
    assert_eq!(at_the_host(&scene), 0, "nothing reached the host");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A stop whose connection can write no more, though it has not ended, is not lost with it: it goes
/// once on another connection to the host, which revokes the grant, so that nothing is owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_over_a_connection_that_can_write_no_more_goes_once_on_another_and_revokes_the_grant()
 {
    let mut scene = own_scene(own_timings()).await;
    start_own_call(&scene).await;
    scene.link.lose_the_write_side_of_live_connections();

    scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the call ends");
    let ended = scene
        .state_where("the end", |state| {
            state["ended"]["cause"] == "requested" && state["setting_up"] == false
        })
        .await;

    assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
    assert_eq!(
        scene.link.sent(HostMethod::VoiceStop),
        1,
        "the stop went once, and on the connection that could write: {ended}"
    );
    assert!(
        !owed_kinds_of(&ended).contains(&"revocation".to_owned()),
        "the grant was revoked, so no revocation is owed: {ended}"
    );
    scene.stop_host().await;
}

/// A stop that names a voice session when this device holds no call is asked of the host over
/// another connection when the one in use can write no more, and not sent on that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_named_stop_with_no_call_held_goes_on_another_connection_when_the_one_in_use_can_write_no_more()
 {
    let mut scene = scene().await;
    let started = scene.start().await;
    let live: kr_protocol::ids::VoiceSessionId = started["value"]["outcome"]["started"]["session"]
        ["voice_session_id"]
        .as_str()
        .expect("a voice session")
        .parse()
        .expect("an identifier");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    // A device launched again holds no call, so the stop that names the voice session is the host's
    // to answer alone. The call this scene's own device holds is left running: its control stays
    // attached, so it sends no stop of its own while the case counts the stops that were sent.
    let relaunched = calls_on_phone(
        ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
        service_at(scene.stand_in.origin()),
        quick(),
        Kept::at(scene.phone.data.path().join("relaunch-named-write-lost")),
    );
    let reach = companion_tauri::voice::AppReach::new(scene.phone.companion.app.handle().clone());
    scene.link.lose_the_write_side_of_live_connections();

    let closed = relaunched
        .stop(Some(live), &reach)
        .await
        .expect("the host is asked");

    assert!(
        matches!(closed.host, companion_tauri::voice::HostEnd::Revoked { .. }),
        "{closed:?}"
    );
    assert_eq!(
        scene.link.sent(HostMethod::VoiceStop),
        1,
        "the stop went once, and on the connection that could write"
    );
    scene.stop_host().await;
}

/// The connection the application uses is handed back as one that reaches the host only while a
/// frame can be written on it: once it can write no more, though its reader has not seen an end, a
/// connection that can is made and handed back instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_connection_that_can_write_no_more_is_not_handed_back_as_one_that_reaches_the_host()
{
    use companion_tauri::voice::HostReach as _;

    let mut scene = scene().await;
    let reach = companion_tauri::voice::AppReach::new(scene.phone.companion.app.handle().clone());
    let host = reach.in_use().expect("the host in use");
    let before = scene.link.asked();

    let same = reach
        .session_to(&host.paired, None)
        .await
        .unwrap_or_else(|_| panic!("a connection to the host"));

    assert!(
        Arc::ptr_eq(&same, &host.session),
        "a connection that can write is the one in use"
    );
    assert_eq!(scene.link.asked(), before, "no connection was made");

    scene.link.lose_the_write_side_of_live_connections();
    let another = reach
        .session_to(&host.paired, None)
        .await
        .unwrap_or_else(|_| panic!("a connection to the host"));

    assert!(
        !Arc::ptr_eq(&another, &host.session),
        "the connection that can write no more was handed back"
    );
    assert!(another.can_write(), "the connection handed back can write");
    assert_eq!(scene.link.asked(), before + 1, "one connection was made");
    scene.stop_host().await;
}

/// A stop that no connection takes, because the one in use can write no more and none other can be
/// made, is told as not sent: the revocation stays owed, and the notice says the host will close
/// the call itself, not that the phone did not hear from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_no_connection_takes_is_told_as_not_sent_and_the_revocation_is_owed() {
    let mut scene = own_scene(own_timings()).await;
    start_own_call(&scene).await;
    scene.link.lose_the_write_side_of_live_connections();
    scene.link.unreachable(true);

    scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the call ends");
    let ended = scene
        .state_where("the end", |state| {
            state["ended"]["cause"] == "requested" && state["setting_up"] == false
        })
        .await;

    assert_eq!(ended["ended"]["host"]["kind"], "not_told", "{ended}");
    assert!(
        owed_kinds_of(&ended).contains(&"revocation".to_owned()),
        "the revocation toward the host is owed: {ended}"
    );
    assert_eq!(
        left_to_host_notice(&ended),
        Some(json!(LEFT_TO_HOST_WORDS)),
        "the stop was not sent, so the notice is the host's own rule: {ended}"
    );
    scene.link.unreachable(false);
    scene.stop_host().await;
}

/// An identifier the provider announces twice is one delegation and not two attempts, and a
/// delegation below an earlier one's offset taints the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delegation_announced_twice_is_one_attempt_and_one_below_an_earlier_offset_taints() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    scene
        .platform
        .tell_provider(&delegation_event("d-1", end - 200));
    row_reaching(&scene, "d-1", "performed").await;
    assert_eq!(at_the_host(&scene), 1);

    let again = speak(&scene, 12_000, "status");
    scene.stand_in.control().announce("d-2", 3_000);
    scene
        .platform
        .tell_provider(&delegation_event("d-2", 3_000));
    let row = row_reaching(&scene, "d-2", "refused").await;
    assert_eq!(row["cause"], "delegation_order");
    let _ = again;
    assert_eq!(
        scene.state()["delegations"].as_array().map(Vec::len),
        Some(3),
        "the first sentence's, the status's, and the one below: the repeat is no row"
    );
    assert_eq!(at_the_host(&scene), 1, "the earlier request, and no other");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The provider's own mute, after capture opened, taints the call: the provider hears nothing, and
/// the device's record of the microphone stays clean.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_providers_mute_after_the_opening_taints_the_call() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.platform.tell_provider(&json!({
        "type": "session.input_audio.muted",
        "event_id": "event_m",
    }));
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "refused").await;

    assert_eq!(row["cause"], "provider_muted");
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A fragment that arrives before capture first opened taints the call: nothing is carried before
/// it, so such a fragment is not what a person said into this call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fragment_that_arrives_before_capture_opened_taints_the_call() {
    let mut scene = delegating().await;
    scene.platform.hold("permit");
    let starting = scene.phone.companion.start_call("voice_start", {
        let prepared = scene.prepared().await;
        scene.start_request(&prepared)
    });
    tokio::time::timeout(WATCHDOG, async {
        while !scene
            .platform
            .commands()
            .iter()
            .any(|command| command == "permit")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the call is permitted");
    scene.platform.tell_provider(&fragment(0, 200, " hello"));
    scene.platform.release("permit");
    starting
        .await
        .expect("the start returns")
        .expect("a call starts");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    scene.platform.show_progress_age(Some(10));
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "refused").await;

    assert_eq!(row["cause"], "before_opening");
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A reply lost after the host acted: the request is asked about again with the whole request as
/// it was composed, on another connection, under the same action, and the host answers from its
/// record with the result. The question is held at the writer until the host has answered the
/// request itself, so it is asked only of a host that has finished.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reply_lost_after_the_host_acted_is_asked_about_again_and_reads_performed() {
    let timings = Timings {
        repeat_delays: [Duration::from_millis(20); 3],
        // The held question is not to give up on the host while the case waits for it.
        host_within: Duration::from_secs(600),
        ..delegating_timings()
    };
    let mut scene = delegating_with(timings, 1).await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    // The answer to the first request of the method is lost, and no other answer is. The question
    // that follows is the second request of the method, and is held.
    scene
        .link
        .lose_only_the_answer_after(0, HostMethod::VoiceDelegate);
    scene.link.hold_request_after(1, HostMethod::VoiceDelegate);
    ask(&scene, "d-1", end - 200).await;
    scene.link.until_request_held().await;
    scene
        .link
        .until_the_host_answers(1, HostMethod::VoiceDelegate)
        .await;
    assert_eq!(
        scene.link.sent(HostMethod::VoiceDelegate),
        1,
        "the question waits for the host's answer to the request"
    );
    scene.link.release_request();

    let row = row_reaching(&scene, "d-1", "performed").await;

    assert_eq!(row["state"], "performed");
    let actions = scene.link.sent_actions(HostMethod::VoiceDelegate);
    assert!(actions.len() >= 2, "the host was asked again: {actions:?}");
    assert!(
        actions.iter().all(|action| *action == actions[0]),
        "under one action: {actions:?}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A request written to a host that cannot then be reached stays unknown, and says so to the
/// person and to the model, and the end of the call never says nothing was done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_written_before_the_host_was_lost_stays_unknown_and_the_end_says_so() {
    let timings = Timings {
        repeat_delays: [Duration::from_millis(20); 3],
        host_within: Duration::from_secs(2),
        ..delegating_timings()
    };
    let mut scene = delegating_with(timings, 1).await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene
        .link
        .lose_the_answer_to(Some(HostMethod::VoiceDelegate));
    scene.link.unreachable(true);
    ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "unknown").await;

    assert!(row["cause"].is_null(), "{row}");
    scene
        .state_where("the model told it is not known", |state| {
            row_of(state, "d-1").is_some_and(|row| row["told"] == true)
        })
        .await;
    assert!(
        told_of(&scene, "d-1")[0].contains("not known"),
        "{:?}",
        told_of(&scene, "d-1")
    );
    let ended = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let _ = ended;
    let state = scene
        .state_where("an end", |state| state["ended"].is_object())
        .await;
    let words = state["ended"]["words"].as_str().expect("words");
    assert!(words.contains("may or may not"), "{words}");
    assert!(!words.contains("nothing was done"), "{words}");
    scene.stop_host().await;
}

/// Whether the model has been told `count` things of the delegation `id` by now: the service has
/// read them, and has written the provider's acknowledgement of each before anything it writes next.
fn told_at_the_service_of(
    id: &str,
    count: usize,
) -> impl Fn(&voice_support::control_route::Report) -> bool {
    let id = id.to_owned();
    move |report| {
        report
            .sent
            .iter()
            .filter(|sent| sent.delegation.as_deref() == Some(id.as_str()))
            .count()
            >= count
    }
}

/// Whether the voice service has read a request about the delegation `id`, taken up or held: a
/// service that holds the requests it reads takes up none, so what it was told is seen here and not
/// in what it was sent.
fn read_at_the_service_of(id: &str) -> impl Fn(&voice_support::control_route::Report) -> bool {
    let id = id.to_owned();
    move |report| {
        report
            .arrived
            .iter()
            .filter_map(|frame| serde_json::from_str::<serde_json::Value>(frame).ok())
            .any(|frame| frame["delegationId"] == id)
    }
}

/// A first sentence that comes to nothing, as `chatter` has it, waited for on the voice service: the
/// model is told it was refused after the row says so. The case reads the row once this returns.
async fn chatter_told_to_the_model(scene: &Scene) {
    speak(scene, 0, "hello there");
    ask(scene, "d-0", 200).await;
    scene
        .stand_in
        .control()
        .until(
            "what the model was told of d-0",
            told_at_the_service_of("d-0", 1),
        )
        .await;
}

/// KR-REQ-15.17: a request whose answer was lost is unknown, the model is told so, and the provider's
/// acknowledgement of that commentary leaves it unknown: it was neither done nor said to be. The
/// host's answer to the question about it, from its own record, is what makes it done, and the
/// model is then told what the host reports.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_answer_leaves_the_request_unknown_until_the_hosts_own_answer_whatever_the_provider_acknowledges()
 {
    let timings = Timings {
        repeat_delays: [Duration::from_millis(20); 3],
        // The held question is not to give up on the host while the case waits for it.
        host_within: Duration::from_secs(600),
        ..delegating_timings()
    };
    let mut scene = delegating_with(timings, 1).await;
    calling(&scene).await;
    chatter_told_to_the_model(&scene).await;
    let spent = row_of(&scene.state(), "d-0").expect("the row");
    assert_eq!(spent["state"], "refused", "{spent}");
    assert_eq!(spent["cause"], "first_fragment", "{spent}");
    let end = speak(&scene, 6_000, "what is the status");
    // The answer to the first request is lost, and the question that follows is held.
    scene
        .link
        .lose_only_the_answer_after(0, HostMethod::VoiceDelegate);
    scene.link.hold_request_after(1, HostMethod::VoiceDelegate);
    ask(&scene, "d-1", end - 200).await;
    scene.link.until_request_held().await;
    // The question is released only to a host that has finished the request: a host that has not
    // answers a repeat of an attempt still in flight with no result, and the question tries three
    // times and gives up.
    scene
        .link
        .until_the_host_answers(1, HostMethod::VoiceDelegate)
        .await;
    scene
        .stand_in
        .control()
        .until(
            "the model told it is not known",
            told_at_the_service_of("d-1", 1),
        )
        .await;
    // The announcement is read after the acknowledgement of what the model was told.
    scene.stand_in.control().announce("d-9", 9_000);
    until_announced(&scene, "d-9", 9_000).await;

    let state = scene.state();
    let row = row_of(&state, "d-1").expect("the row");
    assert_eq!(row["state"], "unknown", "{row}");
    assert!(row["cause"].is_null(), "{row}");
    assert_eq!(at_the_host(&scene), 1, "the question waits at the writer");
    let told = told_of(&scene, "d-1");
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("not known"), "{told:?}");
    assert!(
        state.get("first_audio_ms").is_none(),
        "an acknowledgement is no playout: {state}"
    );

    scene.link.release_request();
    scene
        .stand_in
        .control()
        .until(
            "the model told what the host reports",
            told_at_the_service_of("d-1", 2),
        )
        .await;

    let row = row_of(&scene.state(), "d-1").expect("the row");
    assert_eq!(row["state"], "performed", "{row}");
    let told = told_of(&scene, "d-1");
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        told[1].starts_with("The person's computer read it"),
        "{told:?}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let ended = scene
        .state_where("an end", |state| state["ended"].is_object())
        .await;
    let words = ended["ended"]["words"].as_str().expect("words");
    assert!(!words.contains("may or may not"), "{words}");
    scene.stop_host().await;
}

/// KR-REQ-15.17: a request the host has not answered is being asked about, and the provider's
/// acknowledgement of an append that the model really received, which comes while the host still
/// holds the request, leaves it so: nothing was told of it, and the host's answer alone makes it
/// done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_the_host_has_not_answered_stays_asking_whatever_the_provider_acknowledges() {
    // The request waits at the writer from the moment its proof is asked for until the case lets it
    // go. The case lets that take 15 s at most. The proof and the host are given three times that,
    // which is less than the 60 s that the request lives, so a request that is let go is one that
    // the proof, the host and the request itself all still allow.
    const HELD_AT_MOST: Duration = Duration::from_secs(15);
    let timings = Timings {
        proof_age: HELD_AT_MOST * 3,
        host_within: HELD_AT_MOST * 3,
        ..delegating_timings()
    };
    let mut scene = delegating_with(timings, 1).await;
    calling(&scene).await;
    // Both delegations are announced before the service is held: a service that holds the requests it
    // reads writes nothing else meanwhile.
    speak(&scene, 0, "hello there");
    scene.stand_in.control().announce("d-0", 200);
    scene.stand_in.control().announce("d-1", 6_600);
    until_announced(&scene, "d-0", 200).await;
    until_announced(&scene, "d-1", 6_600).await;
    // What the call tells the model as its control attaches, that the host can be asked and the
    // host's context, is written on tasks of its own, and the service reads it in its own time. A
    // service that is held before it has read it holds it and everything written behind it on the
    // same connection, so it is held once it has read both.
    scene
        .stand_in
        .control()
        .until(
            "what the call tells the model as its control attaches, read",
            |report| {
                report
                    .sent
                    .iter()
                    .any(|sent| sent.command == "instructions")
                    && !thinking(report).is_empty()
            },
        )
        .await;
    // The service reads what the model is told of the first sentence and answers none of it while it
    // is held: its acknowledgement comes once the request for the second waits at the writer. The
    // owner sets the row before it tells the model of it, so the row is read once the service has
    // read that.
    scene.stand_in.control().hold_requests(true);
    scene.platform.tell_provider(&delegation_event("d-0", 200));
    scene
        .stand_in
        .control()
        .until(
            "what the model is told of d-0, read",
            read_at_the_service_of("d-0"),
        )
        .await;
    let spent = row_of(&scene.state(), "d-0").expect("the row");
    assert_eq!(spent["state"], "refused", "{spent}");
    assert_eq!(spent["cause"], "first_fragment", "{spent}");
    let end = speak(&scene, 6_000, "what is the status");
    assert_eq!(end - 200, 6_600);
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    // The waits of the held request end by this bound if what they wait for never comes: that is a
    // wait that ran out, and no assertion of the case is inside it.
    tokio::time::timeout(HELD_AT_MOST, async {
        scene
            .platform
            .tell_provider(&delegation_event("d-1", end - 200));
        scene.link.until_request_held().await;
        scene.stand_in.control().hold_requests(false);
        scene
            .stand_in
            .control()
            .until(
                "what the model was told of d-0",
                told_at_the_service_of("d-0", 1),
            )
            .await;
        // The announcement is read after the acknowledgement of what the model was told.
        scene.stand_in.control().announce("d-9", 9_000);
        until_announced(&scene, "d-9", 9_000).await;
    })
    .await
    .expect("the request is held and what the model was told is read");

    let state = scene.state();
    let row = row_of(&state, "d-1").expect("the row");
    assert_eq!(row["state"], "asking", "{row}");
    assert!(
        told_of(&scene, "d-1").is_empty(),
        "nothing was told of a request the host has not answered: {:?}",
        told_of(&scene, "d-1")
    );
    assert!(
        state.get("first_audio_ms").is_none(),
        "an acknowledgement is no playout: {state}"
    );

    scene.link.release_request();
    scene
        .stand_in
        .control()
        .until(
            "the model told what the host reports",
            told_at_the_service_of("d-1", 1),
        )
        .await;

    let row = row_of(&scene.state(), "d-1").expect("the row");
    assert_eq!(row["state"], "performed", "{row}");
    let told = told_of(&scene, "d-1");
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].starts_with("The person's computer read it"),
        "{told:?}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// KR-REQ-15.17: a request the host took and did not perform is admitted, whatever the provider
/// acknowledges. The host here reads the request for real and the call is handed what a host that
/// did not dispatch the action would answer: the row stays admitted, the model is told that
/// whether it was carried out is not known, and the end of the call says it may or may not have
/// been.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_the_host_took_and_did_not_perform_stays_admitted_whatever_the_provider_acknowledges()
 {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter_told_to_the_model(&scene).await;
    let spent = row_of(&scene.state(), "d-0").expect("the row");
    assert_eq!(spent["state"], "refused", "{spent}");
    assert_eq!(spent["cause"], "first_fragment", "{spent}");
    scene.link.answer_the_next_delegation_as_admitted();
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    scene
        .stand_in
        .control()
        .until(
            "the model told what the host answered",
            told_at_the_service_of("d-1", 1),
        )
        .await;
    // An acknowledgement of a request this device never made claims the action was performed.
    scene.stand_in.control().say(&json!({
        "type": "context_admitted",
        "id": "ctx-unsolicited",
        "note": "The action was performed.",
        "startMs": null,
        "endMs": null,
    }));
    // The announcement is read after both acknowledgements.
    scene.stand_in.control().announce("d-9", 9_000);
    until_announced(&scene, "d-9", 9_000).await;

    let state = scene.state();
    let row = row_of(&state, "d-1").expect("the row");
    assert_eq!(row["state"], "admitted", "{row}");
    assert!(row["cause"].is_null(), "{row}");
    assert_eq!(at_the_host(&scene), 1, "the host was asked once");
    let told = told_of(&scene, "d-1");
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("Whether it was carried out is not known"),
        "{told:?}"
    );
    assert!(!told[0].contains("read it"), "{told:?}");
    assert!(
        state.get("first_audio_ms").is_none(),
        "an acknowledgement is no playout: {state}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let ended = scene
        .state_where("an end", |state| state["ended"].is_object())
        .await;
    let words = ended["ended"]["words"].as_str().expect("words");
    assert!(words.contains("may or may not"), "{words}");
    scene.stop_host().await;
}

/// The application's connection to the host ends.
fn lose_the_host(scene: &Scene) {
    scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("a connection")
        .session()
        .close();
}

/// A delegation still waiting for native code's news to be read up to its marker when the path to
/// the host is lost is discarded and refused as not sent: nothing from before the loss is handed
/// over later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delegation_waiting_when_the_host_is_lost_is_discarded() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.platform.hold("capture_proof");
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    until_proofs_are_asked(&scene, 2).await;
    lose_the_host(&scene);
    scene
        .state_where("the host lost", |state| state["host"] == "lost")
        .await;
    scene.platform.release("capture_proof");

    let row = row_reaching(&scene, "d-1", "not_sent").await;

    assert_eq!(row["cause"], "host_lost");
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// What a delegation that was dropped when the path to the host was lost would have read is spent
/// with it: once the host is back, another delegation announced at the same offset, with nothing
/// new said, has nothing to answer, and the host is sent nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_delegation_dropped_with_the_host_would_have_read_answers_no_other() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.platform.hold("capture_proof");
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    until_proofs_are_asked(&scene, 2).await;
    scene.link.unreachable(true);
    lose_the_host(&scene);
    scene
        .state_where("the host lost", |state| state["host"] == "lost")
        .await;
    let dropped = row_reaching(&scene, "d-1", "not_sent").await;
    assert_eq!(dropped["cause"], "host_lost");
    scene.platform.release("capture_proof");
    scene.link.unreachable(false);
    scene
        .state_where("the host back", |state| state["host"] == "reachable")
        .await;

    ask(&scene, "d-2", end - 200).await;

    let row = row_settled(&scene, "d-2").await;
    assert_eq!(row["state"], "refused", "{row}");
    assert_eq!(row["cause"], "empty");
    assert_eq!(at_the_host(&scene), 0, "nothing reached the host");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A delegation announced while the path to the host is lost is dropped at once, and spends what it
/// would have read: once the host is back, another delegation announced at the same offset has
/// nothing to answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_delegation_announced_with_the_host_lost_would_have_read_answers_no_other() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.link.unreachable(true);
    lose_the_host(&scene);
    scene
        .state_where("the host lost", |state| state["host"] == "lost")
        .await;
    ask(&scene, "d-1", end - 200).await;
    let dropped = row_reaching(&scene, "d-1", "not_sent").await;
    assert_eq!(dropped["cause"], "host_lost");
    scene.link.unreachable(false);
    scene
        .state_where("the host back", |state| state["host"] == "reachable")
        .await;

    ask(&scene, "d-2", end - 200).await;

    let row = row_settled(&scene, "d-2").await;
    assert_eq!(row["state"], "refused", "{row}");
    assert_eq!(row["cause"], "empty");
    assert_eq!(at_the_host(&scene), 0, "nothing reached the host");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A set refused because the news was not read up to the marker in time is spent too: another
/// delegation announced at the same offset, with nothing new said, has nothing to answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_set_refused_as_not_drained_would_have_read_answers_no_other() {
    let timings = Timings {
        drain_within: Duration::from_secs(2),
        ..delegating_timings()
    };
    let mut scene = delegating_with(timings, 1).await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.platform.hold("capture_proof");
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    until_proofs_are_asked(&scene, 2).await;
    scene.platform.hold_news();
    scene.platform.release("capture_proof");
    let dropped = row_settled(&scene, "d-1").await;
    assert_eq!(dropped["cause"], "not_drained", "{dropped}");
    scene.platform.release_news();

    ask(&scene, "d-2", end - 200).await;

    let row = row_settled(&scene, "d-2").await;
    assert_eq!(row["state"], "refused", "{row}");
    assert_eq!(row["cause"], "empty");
    assert_eq!(at_the_host(&scene), 0, "nothing reached the host");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A set refused because native code could not give the proof is spent too: another delegation
/// announced at the same offset, with nothing new said, has nothing to answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_set_refused_for_want_of_a_proof_would_have_read_answers_no_other() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.platform.fail_the_proof_that_completes_a_set(true);
    ask(&scene, "d-1", end - 200).await;
    let dropped = row_settled(&scene, "d-1").await;
    assert_eq!(dropped["cause"], "no_proof", "{dropped}");
    scene.platform.fail_the_proof_that_completes_a_set(false);

    ask(&scene, "d-2", end - 200).await;

    let row = row_settled(&scene, "d-2").await;
    assert_eq!(row["state"], "refused", "{row}");
    assert_eq!(row["cause"], "empty");
    assert_eq!(at_the_host(&scene), 0, "nothing reached the host");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A request composed and not yet written when the path to the host is lost is not written: it is
/// refused as not sent, and the host is sent nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_composed_and_not_written_when_the_host_is_lost_is_not_written() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.platform.hold("capture_proof_at_use");
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    tokio::time::timeout(WATCHDOG, async {
        while !scene
            .platform
            .commands()
            .iter()
            .any(|command| command == "capture_proof")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the request is composed and its proof asked for");
    lose_the_host(&scene);
    scene
        .state_where("the host lost", |state| state["host"] == "lost")
        .await;
    scene.platform.release("capture_proof_at_use");

    let row = row_reaching(&scene, "d-1", "not_sent").await;

    assert_eq!(row["cause"], "host_lost");
    assert_eq!(at_the_host(&scene), 0);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A request that waits for the connection's turn to be written is not written once the call is
/// ending: the end stops what has not been written before it waits for the media or the host, so a
/// request let go meanwhile reaches nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_waiting_for_the_writer_is_not_written_once_the_call_is_ending() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    ask(&scene, "d-1", end - 200).await;
    scene.link.until_request_held().await;
    scene.platform.hold("stop");
    let _holding = scene.platform.release_when_done("stop");
    let stopping = scene
        .phone
        .companion
        .start_call("voice_stop", json!({ "voiceSessionId": null }));
    // The end has begun once native code is asked to stop and has not returned.
    tokio::time::timeout(WATCHDOG, async {
        while scene.platform.count("stop") == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the call is ending");
    scene.link.release_request();
    scene.link.until_the_held_request_has_passed().await;

    assert_eq!(
        at_the_host(&scene),
        0,
        "nothing was written once the end began"
    );
    scene.platform.release("stop");
    let _ = stopping.await;
    assert_eq!(at_the_host(&scene), 0);
    scene.stop_host().await;
}

/// A call whose owner fails while a request waits for the connection's turn leaves nothing that
/// writes it afterwards, and says in the end that a request may or may not have been carried out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_waiting_for_the_writer_is_not_written_once_the_owner_has_failed() {
    let mut scene = delegating().await;
    let prepared = scene.prepared().await;
    let reach = failing_reach(&scene, FailsAt::Pairing, 0);
    let calls = scene.phone.companion.app.state::<Calls>();
    calls
        .start(
            request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await
        .expect("a call starts");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    scene.platform.show_progress_age(Some(10));
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    ask(&scene, "d-1", end - 200).await;
    scene.link.until_request_held().await;

    reach.told.store(1, Ordering::SeqCst);
    let ended = scene
        .state_where("the owner's failure", |state| {
            state["ended"]["cause"] == "owner_failed" && state["setting_up"] == false
        })
        .await;
    let words = ended["ended"]["words"].as_str().expect("words");
    assert!(words.contains("may or may not"), "{words}");
    scene.link.release_request();
    scene.link.until_the_held_request_has_passed().await;

    assert_eq!(
        at_the_host(&scene),
        0,
        "nothing was written for a call nobody holds"
    );
    scene.stop_host().await;
}

/// A call that may act stands on words, in the file that outlives the process, that say a request
/// it made may or may not have been carried out; the words of a call that cannot act do not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_that_may_act_leaves_words_that_say_a_request_may_have_been_carried_out() {
    for acting in [true, false] {
        let mut scene = scene().await;
        scene
            .phone
            .companion
            .app
            .state::<Calls>()
            .accept_host_delegations(acting);
        calling(&scene).await;
        let file = kept_file_without_starts(scene.phone.data.path(), |file| {
            file["owed"].as_array().is_some_and(|owed| owed.len() == 1)
        })
        .await;
        let words = file["owed"][0]["words"].as_str().expect("words");
        assert_eq!(words.contains("may or may not"), acting, "{words}");
        let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
        scene.stop_host().await;
    }
}

/// With the constant off, which is every shipped build, transcript and delegation events on the
/// data channel tell the person and the model nothing, show no row and reach no host: only the
/// voice service's own delegation frame is answered, with the words it always had, and the model
/// is told on attaching that the phone cannot act.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_constant_off_the_data_channel_tells_nothing_and_reaches_no_host() {
    let mut scene = scene().await;
    calling(&scene).await;
    speak(&scene, 0, "hello there");
    let end = speak(&scene, 6_000, "what is the status");
    scene
        .platform
        .tell_provider(&delegation_event("d-1", end - 200));
    scene.platform.tell_provider(&json!({
        "type": "session.input_audio.muted",
        "event_id": "event_m",
    }));
    scene.stand_in.control().announce("d-9", 1_200);

    let row = row_reaching(&scene, "d-9", "not_done").await;
    scene
        .state_where("the service's delegation answered", |state| {
            row_of(state, "d-9").is_some_and(|row| row["told"] == true)
        })
        .await;

    assert!(row["cause"].is_null(), "{row}");
    let state = scene.state();
    assert_eq!(
        state["delegations"].as_array().map(Vec::len),
        Some(1),
        "the data channel's delegation shows no row: {state}"
    );
    assert!(no_problem_but_the_missing_context(&state), "{state}");
    assert!(told_of(&scene, "d-1").is_empty());
    assert_eq!(told_of(&scene, "d-9").len(), 1);
    assert_eq!(at_the_host(&scene), 0);
    assert_eq!(scene.platform.count("capture_proof:barrier"), 0);
    let instructions: Vec<String> = scene
        .stand_in
        .control()
        .report()
        .sent
        .iter()
        .filter(|sent| sent.command == "instructions")
        .filter_map(|sent| sent.content.clone())
        .collect();
    assert!(
        instructions
            .iter()
            .any(|words| words.contains("cannot act")),
        "{instructions:?}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/* ---------------------------------------------------------------------------------------------- */
/* Spoken requests that need a confirmation on the unlocked screen                                */
/* ---------------------------------------------------------------------------------------------- */
//
// A close said aloud is the one request of the five classes the host's grammar reads. The host
// answers its first submission with a challenge; the phone puts it to the person only when
// everything it says agrees with what the phone itself made of the call, signs it only after the
// ceremony and a look at the news up to a marker, and sends the same delegation again under the
// same action with the signature on it. Each negative case asserts the cause the row shows, that
// the host was sent no signed request, and that the session was not closed; each is read beside the
// first case, which shows the same call closing a session when nothing is wrong.

/// A scene over one real session whose calls hand spoken requests to the host, whose phone may
/// close sessions and whose allowance lets voice ask for a close.
async fn closing_with(timings: Timings) -> Scene {
    let scene = scene_replacing(
        timings,
        Some(phone_grant(PHONE_TOKEN, 3600)),
        None,
        HttpDeadlines::default(),
        1,
        Standing {
            rights: vec![
                ActionRight::SessionView,
                ActionRight::AgentPrompt,
                ActionRight::SessionClose,
            ],
            voice_actions: json!([
                "navigate",
                "status",
                "brief",
                "compose_prompt",
                "close_session"
            ]),
            own_key: None,
        },
        |service| service,
    )
    .await;
    scene
        .phone
        .companion
        .app
        .state::<Calls>()
        .accept_host_delegations(true);
    scene
}

async fn closing() -> Scene {
    closing_with(delegating_timings()).await
}

impl Scene {
    /// The number the host gives the session the call is made over.
    async fn display_number(&self) -> u64 {
        let mut client = self.host().client().await;
        let read: kr_protocol::session::SessionReadResult = client
            .request(
                kr_protocol::method::Method::SessionRead,
                &kr_protocol::session::SessionReadParams {
                    session_id: self.session.parse().expect("a session"),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the session reads")
            .to_typed()
            .expect("decodes");
        read.session.display_number.get()
    }

    /// Whether the host's worker has closed the session the call is made over.
    async fn is_closed(&self) -> bool {
        self.state_of(self.session.parse().expect("a session"))
            .await
            == kr_protocol::session::SessionState::Closed
    }

    /// Waits until the session the call is made over is closed.
    async fn until_closed(&self) {
        tokio::time::timeout(WATCHDOG, async {
            while !self.is_closed().await {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("the host closes the session");
    }
}

/// What a person says to close the session the call is made over, said from `start_ms`. Returns
/// where it ends.
async fn say_close(scene: &Scene, start_ms: u64) -> u64 {
    let number = scene.display_number().await;
    speak(scene, start_ms, &format!("close session {number}"))
}

/// A call over the session, past the first sentence that never acts, and the close said.
async fn closing_asked(scene: &Scene, id: &str) {
    calling(scene).await;
    chatter(scene).await;
    let end = say_close(scene, 6_000).await;
    ask(scene, id, end - 200).await;
}

/// The instructions to end the call a case made, once it has asserted what it was for.
fn hang_up(scene: &Scene) {
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
}

/// KR-REQ-15.13: the host answered the first submission with a challenge, the phone asked the
/// person on the unlocked screen, and the same delegation came back under the same action with the
/// person's signature: the host's worker closed the session. The person is asked once, about this
/// session on this host; the model is told a confirmation is being asked for and then what the host
/// did. This is the control every case below is read beside.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_said_aloud_is_confirmed_on_the_phone_and_closes_the_session() {
    let mut scene = closing().await;
    closing_asked(&scene, "d-1").await;

    let row = row_reaching(&scene, "d-1", "performed").await;

    assert_eq!(row["delegation_id"], "d-1");
    scene.until_closed().await;
    assert_eq!(
        at_the_host(&scene),
        2,
        "the delegation, and the same delegation with the confirmation"
    );
    let actions = scene.link.sent_actions(HostMethod::VoiceDelegate);
    assert_eq!(actions[0], actions[1], "under one action: {actions:?}");
    let number = scene.display_number().await;
    let asked = scene.ceremony.asked();
    assert_eq!(asked.len(), 1, "the person was asked once: {asked:?}");
    assert!(
        asked[0].contains(&format!("session {number}")),
        "about the session: {asked:?}"
    );
    let told = told_of(&scene, "d-1");
    assert!(
        told.first()
            .is_some_and(|words| words.contains("unlocked screen")),
        "{told:?}"
    );
    assert!(
        told.last()
            .is_some_and(|words| !words.contains("Nothing was done")),
        "{told:?}"
    );
    hang_up(&scene);
    scene.stop_host().await;
}

/// A person who does not confirm, or whose phone has no ceremony to run, signs nothing: the host
/// was sent the delegation once, was never sent a signature, and the session is open. The same
/// request said again, once the person does confirm, closes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_person_who_does_not_confirm_signs_nothing_and_the_request_can_be_said_again() {
    use kr_client::pairing::owner::CeremonyOutcome;

    for (outcome, cause) in [
        (CeremonyOutcome::NotConfirmed, "not_confirmed"),
        (CeremonyOutcome::Unavailable, "no_ceremony"),
    ] {
        let mut scene = closing().await;
        scene.ceremony.answer_with(outcome);
        closing_asked(&scene, "d-1").await;

        let row = row_reaching(&scene, "d-1", "cancelled").await;

        assert_eq!(row["cause"], cause, "{outcome:?}");
        assert_eq!(scene.ceremony.asked().len(), 1, "{outcome:?}");
        assert_eq!(at_the_host(&scene), 1, "no signature was sent: {outcome:?}");
        assert!(!scene.is_closed().await, "{outcome:?}");
        // The control: said again, once the person does confirm, the host closes the session.
        scene.ceremony.answer_with(CeremonyOutcome::Confirmed);
        let again = say_close(&scene, 12_000).await;
        ask(&scene, "d-2", again - 200).await;
        row_reaching(&scene, "d-2", "performed").await;
        scene.until_closed().await;
        assert_eq!(at_the_host(&scene), 3, "{outcome:?}");
        hang_up(&scene);
        scene.stop_host().await;
    }
}

/// The host's challenge as a case changes it: what the host issued, and what the phone is handed.
type Change = fn(&mut VoiceDelegateResult, &VoiceDelegateParams);

fn challenge_of(result: &mut VoiceDelegateResult) -> &mut VoiceConfirmationRequest {
    match &mut result.outcome {
        VoiceDelegationOutcome::ConfirmationRequired { request, .. } => request,
        other => panic!("not a challenge: {other:?}"),
    }
}

/// The digest of the plan the words ask for, as the host computes it: so that a case that changes
/// what the plan is made of changes the digest to agree, and only the check under test refuses.
fn digest_for(
    result: &mut VoiceDelegateResult,
    params: &VoiceDelegateParams,
    action: VoiceAction,
    session: Option<kr_protocol::ids::SessionId>,
) -> kr_protocol::scalars::Digest256 {
    let voice_session_id = challenge_of(result).voice_session_id;
    VoiceActionPlan {
        voice_session_id,
        action,
        session_id: Nullable(session),
        delegation_id: Nullable::some(params.delegation_id.clone()),
        payload_digest: params.payload_digest().expect("the delegation digests"),
    }
    .digest()
    .expect("the plan digests")
}

fn an_id(byte: u8) -> kr_protocol::scalars::Uuid {
    kr_protocol::scalars::Uuid::from_bytes([byte; 16])
}

/// A challenge the phone cannot show is true to the call, in each way it can fail to be, is put to
/// nobody: the person is not asked, no signature is sent, and the session is open. Each change
/// leaves everything else the check reads in agreement, so only the check under test refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_challenge_that_does_not_agree_with_the_call_is_put_to_nobody() {
    let variants: Vec<(&str, Change)> = vec![
        ("another action id", |result, _| {
            challenge_of(result).action_id = kr_protocol::ids::ActionId::new(an_id(0xa1));
        }),
        ("another delegation", |result, _| {
            result.delegation_id = VoiceDelegationId::new("d-other").expect("an identifier");
        }),
        ("an action the words did not ask for", |result, _| {
            result.action = Nullable::some(VoiceAction::Status);
        }),
        ("another host", |result, _| {
            challenge_of(result).host_device_id = kr_protocol::ids::DeviceId::new(an_id(0xa2));
        }),
        ("another device", |result, _| {
            challenge_of(result).device_id = kr_protocol::ids::DeviceId::new(an_id(0xa3));
        }),
        ("another voice session", |result, _| {
            challenge_of(result).voice_session_id =
                kr_protocol::ids::VoiceSessionId::new(an_id(0xa4));
        }),
        (
            "a class the call's grant does not confirm",
            |result, params| {
                let session = result.session_id.0;
                let digest = digest_for(result, params, VoiceAction::ApplyDiff, session);
                result.action = Nullable::some(VoiceAction::ApplyDiff);
                let request = challenge_of(result);
                request.action = VoiceAction::ApplyDiff;
                request.action_digest = digest;
            },
        ),
        ("a session the call does not reach", |result, params| {
            let other = Some(kr_protocol::ids::SessionId::new(an_id(0xa5)));
            let digest = digest_for(result, params, VoiceAction::CloseSession, other);
            result.session_id = Nullable(other);
            challenge_of(result).action_digest = digest;
        }),
        ("a digest of something else", |result, _| {
            challenge_of(result).action_digest =
                kr_protocol::scalars::Digest256::from_bytes([0xa6; 32]);
        }),
    ];
    for (what, change) in variants {
        let mut scene = closing().await;
        calling(&scene).await;
        chatter(&scene).await;
        scene.link.change_the_next_challenge(change);
        let end = say_close(&scene, 6_000).await;
        ask(&scene, "d-1", end - 200).await;

        let row = row_reaching(&scene, "d-1", "cancelled").await;

        assert_eq!(row["cause"], "challenge_mismatch", "{what}");
        assert!(
            scene.ceremony.asked().is_empty(),
            "nobody was asked: {what}"
        );
        assert_eq!(at_the_host(&scene), 1, "no signature was sent: {what}");
        assert!(!scene.is_closed().await, "{what}");
        hang_up(&scene);
        scene.stop_host().await;
    }
}

/// A challenge the phone's own clock says has run out is not put to the person, and one that runs
/// out while the person is being asked is not signed: the host is sent no signature either way.
/// The clock is moved by the case, not waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_that_ran_out_on_the_phones_clock_is_not_signed() {
    const TEN_MINUTES_MS: u64 = 10 * 60 * 1000;

    // Before the person is asked.
    let mut scene = closing().await;
    scene
        .phone
        .companion
        .app
        .state::<Calls>()
        .run_the_confirmation_clock_ahead(TEN_MINUTES_MS);
    closing_asked(&scene, "d-1").await;
    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "confirmation_expired");
    assert!(scene.ceremony.asked().is_empty(), "nobody was asked");
    assert_eq!(at_the_host(&scene), 1);
    assert!(!scene.is_closed().await);
    let told = told_of(&scene, "d-1");
    assert!(
        told.last()
            .is_some_and(|words| words.contains("this phone's clock says")),
        "{told:?}"
    );
    hang_up(&scene);
    scene.stop_host().await;

    // While the person is being asked.
    let mut scene = closing().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.ceremony.hold();
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end - 200).await;
    scene.ceremony.until_asked(1).await;
    scene
        .phone
        .companion
        .app
        .state::<Calls>()
        .run_the_confirmation_clock_ahead(TEN_MINUTES_MS);
    scene.ceremony.release();
    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "confirmation_expired");
    assert_eq!(at_the_host(&scene), 1);
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/// A break in capture while the person is asked ends what the call may do: the confirmation is
/// dropped at once, and the person's answer, whatever it is, is not signed. The call is tainted
/// for good, so the same close said again after the microphone is back is refused too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_break_while_the_person_is_asked_stops_the_confirmation_and_the_signature() {
    for state in [CaptureState::MutedByPerson, CaptureState::Interrupted] {
        let mut scene = closing().await;
        calling(&scene).await;
        chatter(&scene).await;
        scene.ceremony.hold();
        let end = say_close(&scene, 6_000).await;
        ask(&scene, "d-1", end - 200).await;
        scene.ceremony.until_asked(1).await;

        scene.platform.tell(CallEvent::Capture { state });
        let row = row_reaching(&scene, "d-1", "cancelled").await;
        assert_eq!(row["cause"], "capture_break", "{state:?}");
        scene.platform.tell(CallEvent::Capture {
            state: CaptureState::Capturing,
        });
        scene.ceremony.release();
        // What the person did is read before anything said after it: the same close, said again.
        let again = say_close(&scene, 12_000).await;
        ask(&scene, "d-2", again - 200).await;
        let later = row_settled(&scene, "d-2").await;

        assert_eq!(later["cause"], "capture_break", "{state:?}");
        assert_eq!(at_the_host(&scene), 1, "no signature was sent: {state:?}");
        assert!(!scene.is_closed().await, "{state:?}");
        hang_up(&scene);
        scene.stop_host().await;
    }
}

/// A break the recorder showed while the person was asked, which the news never told, is found by
/// the proof taken after the ceremony: nothing is signed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_break_only_the_record_shows_after_the_ceremony_is_found_before_the_signature() {
    let mut scene = closing().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.ceremony.hold();
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end - 200).await;
    scene.ceremony.until_asked(1).await;

    scene.platform.show_a_gap_in_progress();
    scene.ceremony.release();

    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "capture_break");
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/// More said that belongs to the request while the person is asked taints the call and drops the
/// confirmation at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn more_said_while_the_person_is_asked_drops_the_confirmation() {
    let mut scene = closing().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.ceremony.hold();
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end).await;
    scene.ceremony.until_asked(1).await;

    scene
        .platform
        .tell_provider(&fragment(end, end + 200, " not"));

    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "late_fragment");
    scene.ceremony.release();
    until_the_ceremony_is_handled(&scene, "d-1").await;
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/// What native code had told before the proof taken after the ceremony is read before anything is
/// signed: a fragment that belongs to the request, told just ahead of the proof's marker, is read
/// first, and the confirmation is dropped. The news is told once the owner has acted on the proof's
/// answer, so that an owner that signed on the answer alone has signed by then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn news_waiting_behind_the_proof_after_the_ceremony_is_read_before_the_signature() {
    let mut scene = closing().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.ceremony.hold();
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end).await;
    scene.ceremony.until_asked(1).await;
    scene.platform.hold("capture_proof");
    scene.ceremony.release();
    // The proofs so far: the first sentence's, the request's, and the one after the ceremony.
    until_proofs_are_asked(&scene, 3).await;
    scene.platform.hold_news();
    scene
        .platform
        .tell_provider(&fragment(end, end + 200, " not"));
    scene.platform.release("capture_proof");
    let calls = scene.phone.companion.app.state::<Calls>();
    tokio::time::timeout(WATCHDOG, async {
        while !calls.has_handled_seal("d-1") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the owner acts on the proof's answer");
    scene.platform.release_news();

    let row = row_reaching(&scene, "d-1", "cancelled").await;

    assert_eq!(row["cause"], "late_fragment");
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/// The signature's answer lost after the host acted: the request that carries the signature is
/// asked about again, as it was composed, on another connection and under the same action, and the
/// host answers from its record. The person is asked once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_request_whose_answer_is_lost_is_asked_about_again_and_reads_performed() {
    let timings = Timings {
        repeat_delays: [Duration::from_millis(20); 3],
        // The held question is bounded by this wait: it is not to give up on the host while the
        // case waits for the session to close.
        host_within: Duration::from_secs(600),
        ..delegating_timings()
    };
    let mut scene = closing_with(timings).await;
    calling(&scene).await;
    chatter(&scene).await;
    // The challenge is answered; the answer to what carries the signature is lost, and no other
    // answer is.
    scene
        .link
        .lose_only_the_answer_after(1, HostMethod::VoiceDelegate);
    scene.ceremony.hold();
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end - 200).await;
    scene.ceremony.until_asked(1).await;
    // The signed request, and then the question about it, are each held at the writer, so that the
    // question is asked only once the host has acted on the signed request.
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    scene.ceremony.release();
    scene.link.until_request_held().await;
    // The question's hold is armed before the signed request goes: the question can come only after
    // the signed request's answer is lost, which is after it is let go.
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    scene.link.release_request();
    scene.link.until_request_held().await;
    // The host has answered the challenge's delegation and then the signed request, whose answer
    // the owner never hears: it has closed the session and recorded the result, and only then is
    // the question let go.
    scene
        .link
        .until_the_host_answers(2, HostMethod::VoiceDelegate)
        .await;
    assert_eq!(
        scene.link.sent(HostMethod::VoiceDelegate),
        2,
        "the question waits for the host's answer to the signed request"
    );
    scene.link.release_request();

    let row = row_reaching(&scene, "d-1", "performed").await;

    assert_eq!(row["state"], "performed");
    scene.until_closed().await;
    let actions = scene.link.sent_actions(HostMethod::VoiceDelegate);
    assert!(actions.len() >= 3, "the host was asked again: {actions:?}");
    assert!(
        actions.iter().all(|action| *action == actions[0]),
        "under one action: {actions:?}"
    );
    assert_eq!(scene.ceremony.asked().len(), 1, "the person was asked once");
    hang_up(&scene);
    scene.stop_host().await;
}

/// A signed request stopped while it waits for the connection's turn is never written: a break
/// that comes then taints the call, and the write is stopped at the writer. The host is sent the
/// challenge's delegation and nothing after it, and the row says nothing was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_request_stopped_while_it_waits_for_the_writer_is_never_written() {
    let mut scene = closing().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.ceremony.hold();
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end - 200).await;
    scene.ceremony.until_asked(1).await;
    scene.link.hold_next_request(HostMethod::VoiceDelegate);
    scene.ceremony.release();
    scene.link.until_request_held().await;

    scene.platform.tell(CallEvent::Capture {
        state: CaptureState::MutedByPerson,
    });
    scene
        .state_where("the call tainted", |state| {
            kinds_of(state).contains(&"spoken_requests".to_owned())
        })
        .await;
    scene.link.release_request();
    scene.link.until_the_held_request_has_passed().await;

    let row = row_settled(&scene, "d-1").await;
    assert_eq!(row["state"], "not_sent", "{row}");
    assert_eq!(row["cause"], "capture_break");
    assert_eq!(at_the_host(&scene), 1, "the signed request never left");
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/// A host that answers a spoken request with a receipt in a result's place has decided nothing: the
/// row says it is not known, the person is not asked, and no signature is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_in_a_results_place_is_no_decision_and_no_confirmation_follows() {
    let mut scene = closing().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.link.answer_the_next_delegation_with_a_receipt();
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "unknown").await;

    assert_eq!(row["cause"], "receipt");
    assert!(scene.ceremony.asked().is_empty(), "nobody was asked");
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/// With the constant off, which every shipped build holds, a spoken close asks nobody and reaches
/// no host, and what a person may add to the default grant is not offered: nobody is asked to allow
/// what cannot happen. With it on, the close is what may be added.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_constant_off_a_spoken_close_asks_nobody_and_nothing_is_offered_to_allow() {
    let mut scene = closing().await;
    let calls = scene.phone.companion.app.state::<Calls>();
    let on = scene.call("voice_scope", json!({})).expect("the scope");
    assert_eq!(on["optional"][0]["action"], "close_session", "{on}");
    assert_eq!(on["optional"][0]["needs_unlocked_screen"], true);
    calls.accept_host_delegations(false);
    let off = scene.call("voice_scope", json!({})).expect("the scope");
    assert_eq!(off["optional"], json!([]), "{off}");

    calling(&scene).await;
    let end = say_close(&scene, 6_000).await;
    scene.stand_in.control().announce("d-1", end - 200);
    scene
        .platform
        .tell_provider(&delegation_event("d-1", end - 200));
    let state = scene
        .state_where("the delegation answered", |state| {
            row_of(state, "d-1").is_some()
        })
        .await;
    assert_eq!(row_of(&state, "d-1").expect("the row")["state"], "not_done");
    assert_eq!(at_the_host(&scene), 0);
    assert!(scene.ceremony.asked().is_empty());
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/// The path to the host lost while the person is asked drops the confirmation: nothing is signed,
/// the row says it was dropped for the lost host, and the person's answer, whatever it is, is
/// not carried to a host the phone cannot reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_waiting_for_the_person_is_dropped_when_the_host_is_lost() {
    let mut scene = closing().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.ceremony.hold();
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end - 200).await;
    scene.ceremony.until_asked(1).await;

    scene.link.unreachable(true);
    lose_the_host(&scene);

    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "host_lost");
    // The host is back before the person answers: what the phone dropped with the path is not
    // signed for a connection that came after it.
    scene.link.unreachable(false);
    scene
        .state_where("the host back", |state| state["host"] == "reachable")
        .await;
    scene.ceremony.release();
    until_the_ceremony_is_handled(&scene, "d-1").await;
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/// A challenge the owner reads after the path to the host was lost is put to nobody, though the host
/// is back by then: what was handed over before a loss is not carried on after it. The answer is
/// held on its way to the owner until the loss has been read and the host is reachable again, which
/// no timing of the cases could arrange.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_challenge_read_after_the_host_was_lost_is_put_to_nobody() {
    let mut scene = closing().await;
    calling(&scene).await;
    chatter(&scene).await;
    let calls = scene.phone.companion.app.state::<Calls>();
    calls.hold_the_next_delivery();
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end - 200).await;
    // The host has answered with a challenge and the owner has not been told.
    calls.until_a_delivery_is_held().await;

    scene.link.unreachable(true);
    lose_the_host(&scene);
    scene
        .state_where("the host lost", |state| state["host"] == "lost")
        .await;
    scene.link.unreachable(false);
    scene
        .state_where("the host back", |state| state["host"] == "reachable")
        .await;
    calls.release_the_delivery();

    let row = row_reaching(&scene, "d-1", "cancelled").await;

    assert_eq!(row["cause"], "host_lost", "{row}");
    assert!(scene.ceremony.asked().is_empty(), "nobody was asked");
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/// A call that is ending while the dialog's lookup of the session's number is still waiting asks
/// nobody: the person is not asked to confirm what can no longer be sent. Native code is held at its
/// stop, so the call is ending and not yet ended while the lookup is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_is_not_asked_once_the_call_is_ending() {
    let timings = Timings {
        // Native code is held at its stop for as long as the case waits: the call is not to give up
        // on it and end meanwhile.
        local_within: Duration::from_secs(600),
        ..delegating_timings()
    };
    let mut scene = closing_with(timings).await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.link.hold_next_request(HostMethod::SessionRead);
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end - 200).await;
    // The lookup of the session's number, which the dialog waits for, is held.
    scene.link.until_request_held().await;
    scene.platform.hold("stop");
    let _holding = scene.platform.release_when_done("stop");
    let stopping = scene
        .phone
        .companion
        .start_call("voice_stop", json!({ "voiceSessionId": null }));
    tokio::time::timeout(WATCHDOG, async {
        while scene.platform.count("stop") == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("native code was asked to stop");
    // What was asked of the person is over with the call: the record says so, and not that it waits.
    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "call_ended", "{row}");
    scene.link.release_request();

    until_the_ceremony_is_handled(&scene, "d-1").await;

    assert!(scene.ceremony.asked().is_empty(), "nobody was asked");
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!stopping.is_finished(), "the call has not ended");
    scene.platform.release("stop");
    stopping
        .await
        .expect("the stop ran")
        .expect("the call ends");
    scene.stop_host().await;
}

/// A change of what voice may do that was shown for one host is sent only to that host: the command
/// that replaces the grant is given the environment of the host the page read what it shows from,
/// and refuses when the phone is connected to another now, and when it is given none. Nothing
/// reaches the host that was refused for; the same change, named for the host in use, is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_shown_for_another_host_is_not_sent_to_this_one() {
    let mut scene = closing().await;
    let before = scene.link.sent(HostMethod::VoiceGrant);
    let change = |environment: String| {
        json!({
            "subject": {},
            "params": {
                "session_ids": [scene.session],
                "actions": ["navigate", "status"],
                "environment_id": environment,
            }
        })
    };

    let refused = scene
        .call(
            "voice_allow",
            change(kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid()).to_string()),
        )
        .expect_err("a change shown for another host is refused");

    assert_eq!(refused["code"], "PERMISSION_DENIED", "{refused}");
    // A change that names no host is not sent to whichever one is in use.
    let unnamed = scene
        .call(
            "voice_allow",
            json!({
                "subject": {},
                "params": { "session_ids": [scene.session], "actions": ["navigate", "status"] }
            }),
        )
        .expect_err("a change that names no host is refused");
    assert_eq!(unnamed["code"], "INVALID_ARGUMENT", "{unnamed}");
    assert_eq!(
        scene.link.sent(HostMethod::VoiceGrant),
        before,
        "nothing was sent to this host"
    );
    scene
        .call(
            "voice_allow",
            change(scene.host().environment_id.to_string()),
        )
        .expect("the change shown for this host is sent");
    assert_eq!(scene.link.sent(HostMethod::VoiceGrant), before + 1);
    scene.stop_host().await;
}

/// A confirmation whose session the host does not name to the phone in time asks nobody: the person
/// is not asked to confirm a target they cannot tell. The lookup of the session's number is held, so
/// that it cannot answer in time, and the row says the session could not be named.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_the_phone_cannot_name_in_time_is_not_asked_about() {
    let timings = Timings {
        session_name_within: Duration::from_millis(100),
        ..delegating_timings()
    };
    let mut scene = closing_with(timings).await;
    calling(&scene).await;
    chatter(&scene).await;
    scene.link.hold_next_request(HostMethod::SessionRead);
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end - 200).await;
    scene.link.until_request_held().await;

    let row = row_reaching(&scene, "d-1", "cancelled").await;

    assert_eq!(row["cause"], "session_not_named", "{row}");
    assert!(scene.ceremony.asked().is_empty(), "nobody was asked");
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!scene.is_closed().await);
    scene.link.release_request();
    hang_up(&scene);
    scene.stop_host().await;
}

/// A host's answer about another session than the one the confirmation is for asks nobody: the
/// number in it names a session the signature does not cover, so the person is not asked to confirm
/// on the strength of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_number_read_for_another_session_is_not_put_to_the_person() {
    let mut scene = closing().await;
    calling(&scene).await;
    chatter(&scene).await;
    scene
        .link
        .answer_the_next_session_read_for_another_session();
    let end = say_close(&scene, 6_000).await;
    ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "cancelled").await;

    assert_eq!(row["cause"], "session_not_named", "{row}");
    assert!(scene.ceremony.asked().is_empty(), "nobody was asked");
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

// -------------------------------------------------------------------------------------------------
// A call on the host owner's own key
//
// The host holds the owner's OpenAI key and reaches OpenAI by a stand-in for it; the phone is paired
// as a manager of the host and holds no account. Its control of the call is the host's methods, and
// the managed voice service stand-in beside it records anything the phone asks of it.
// -------------------------------------------------------------------------------------------------

/// What a phone is paired to do when it may spend the host's key.
const MANAGER: [ActionRight; 3] = [
    ActionRight::SessionView,
    ActionRight::AgentPrompt,
    ActionRight::HostManage,
];

/// What a person is told when a call on the host's key has ended on this phone and the host did not
/// confirm that OpenAI closed the call: it said so, or it revoked the grant and confirmed nothing.
const HOST_UNCONFIRMED_WORDS: &str = "The call has ended on this phone. The host could not confirm that OpenAI closed the call, so the call may keep running on your OpenAI account until OpenAI ends it.";
/// What a person is told when the host was asked and never told the phone that OpenAI closed the
/// call: a stop that may have reached it, or a host that holds no such call.
const HOST_UNHEARD_WORDS: &str = "The call has ended on this phone. This phone did not hear from the host that OpenAI closed the call, so the call may keep running on your OpenAI account until OpenAI ends it.";
const LEFT_TO_HOST_WORDS: &str = "The call has ended on this phone. This host starts closing the call at OpenAI two minutes after it last heard from this phone; if it cannot confirm that, the call may keep running on your OpenAI account until OpenAI ends it.";

/// What a person is told when the host did not answer for two minutes and then said, in its answer to
/// the phone's stop, that the call is over.
const HOST_SILENT_SETTLED_WORDS: &str = "This phone heard nothing from the host for two minutes, so the call ended on this phone. The host has since said that the call is over.";

/// Timings under which the phone's heartbeat to the host is quick.
fn own_timings() -> Timings {
    Timings {
        host_beat: Some(Duration::from_millis(40)),
        host_within: WATCHDOG,
        ..quick()
    }
}

/// A host on its owner's own key over one real session, and a phone with no account that manages it.
async fn own_scene(timings: Timings) -> Scene {
    own_scene_signed_in(timings, None).await
}

/// As [`own_scene`], for a phone whose account holds `signed_in`.
async fn own_scene_signed_in(timings: Timings, signed_in: Option<IssuedGrant>) -> Scene {
    scene_replacing(
        timings,
        signed_in,
        None,
        HttpDeadlines::default(),
        1,
        Standing {
            rights: MANAGER.to_vec(),
            own_key: Some(OpenAi::new()),
            ..Standing::default()
        },
        |service| service,
    )
    .await
}

/// What a start on the host's own key asks for.
fn own_request_of(
    scene: &Scene,
    prepared: &serde_json::Value,
) -> companion_tauri::voice::StartRequest {
    companion_tauri::voice::StartRequest {
        provider: companion_tauri::voice::CallProvider::OwnKey,
        session_ids: vec![scene.session.parse().expect("a session")],
        duration_seconds: 1800,
        reasoning_budget_minor: None,
        prepared: serde_json::from_value(prepared["prepared"].clone()).expect("a digest"),
        expected_rate_version: None,
        subject: companion_tauri::target::Subject::default(),
        after: None,
    }
}

/// What the host wrote to the provider's side channel.
fn written(scene: &Scene) -> Vec<serde_json::Value> {
    scene
        .openai
        .as_ref()
        .expect("an own-key scene")
        .recorded()
        .commands
}

/// The commands of `kind` the host wrote: each one's text and the delegation it names.
fn written_of(scene: &Scene, kind: &str) -> Vec<(String, Option<String>)> {
    written(scene)
        .into_iter()
        .filter(|command| command["type"] == kind)
        .map(|command| {
            (
                command["content"].as_str().unwrap_or_default().to_owned(),
                command["delegation_id"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

/// Waits until the host has written a command of `kind` that `wanted` accepts.
async fn until_written(
    scene: &Scene,
    kind: &str,
    wanted: impl Fn(&(String, Option<String>)) -> bool,
) {
    tokio::time::timeout(WATCHDOG, async {
        while !written_of(scene, kind).iter().any(&wanted) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the host never wrote that {kind}: {:?}", written(scene)));
}

/// Waits until the phone has sent the host `count` more heartbeats than it had sent when this was
/// called: what a case that proves something did not happen waits on, in place of a delay.
async fn until_more_heartbeats(scene: &Scene, count: usize) -> bool {
    let target = scene.link.sent(HostMethod::VoiceControl) + count;
    tokio::time::timeout(WATCHDOG, async {
        while scene.link.sent(HostMethod::VoiceControl) < target {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok()
}

/// Waits until what is on the connection's book satisfies `settled`, and returns the book as it
/// then stands, or as it stood when the wait ran out. A write the phone gave up on is settled on a
/// task of its own, so the book is read for it once that task has had its turn, not at the moment
/// the next write is carried.
async fn until_the_book(
    session: &kr_client::Session,
    settled: impl Fn(&[kr_protocol::ids::ActionId]) -> bool,
) -> Vec<kr_protocol::ids::ActionId> {
    let book_now = || async {
        session
            .submitted_actions()
            .await
            .iter()
            .map(|action| action.action_id)
            .collect::<Vec<_>>()
    };
    let mut book = book_now().await;
    let _ = tokio::time::timeout(WATCHDOG, async {
        while !settled(&book) {
            tokio::time::sleep(Duration::from_millis(10)).await;
            book = book_now().await;
        }
    })
    .await;
    book
}

/// Whether the phone asked the managed voice service or the account for anything: the service saw
/// no request and no control, and the account's token source was never used to refresh.
fn what_reached_kalareach(scene: &Scene) -> (usize, usize, usize) {
    (
        scene.stand_in.seen().len(),
        scene.stand_in.control().report().upgrades.len(),
        scene.service.refreshes.load(Ordering::SeqCst),
    )
}

/// The delegation event the provider sends on the host's side channel.
fn provider_delegation(id: &str, offset_ms: u64) -> serde_json::Value {
    json!({
        "type": "session.delegation.created",
        "event_id": format!("event_{id}"),
        "offset_ms": offset_ms,
        "delegation": { "id": id, "type": "delegation", "target": "client" },
    })
}

/// A start on the host's own key with no account signed in on the phone runs a whole call: the
/// control is the host's, the host writes the model's sentences from the notes the phone sends, the
/// opening context goes by the host's sender, a mute reaches the provider, and the end revokes the
/// grant at the host. Nothing is asked of the managed service or of an account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_with_no_account_signed_in_runs_a_whole_own_key_call() {
    let mut scene = own_scene(own_timings()).await;
    let prepared = scene.prepared().await;
    assert_eq!(prepared["provider"]["own_key"]["held"], true, "{prepared}");
    assert!(
        prepared["provider"].get("managed").is_none(),
        "no managed terms: {prepared}"
    );

    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(
        answer.is_ok(),
        "an own-key call starts on a phone with no account: {answer:?}"
    );
    let started = answer.unwrap_or_default();
    let session = &started["value"]["outcome"]["started"]["session"];
    assert!(
        session["control"]["host"]["heartbeat_seconds"].is_number(),
        "the host controls the call: {started}"
    );
    assert_eq!(
        session["answer_sdp"], "",
        "the provider's answer is native code's"
    );

    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    // The phone told the host which sentence the model is owed; the host wrote its words.
    until_written(&scene, "session.instructions.append", |(content, _)| {
        content == VoiceNote::HostActionsUnavailable.words()
    })
    .await;
    // The opening context went by the host's sender: the phone asked for it once.
    until_written(&scene, "session.thinking.append", |_| true).await;
    assert_eq!(scene.link.sent(HostMethod::VoiceContextSend), 1);
    assert_eq!(
        scene.link.sent(HostMethod::VoiceContext),
        0,
        "the phone reads no selection of its own: the host sends it"
    );

    // A delegation the host's own side channel heard is answered to the model once, by a note.
    let openai = scene.openai.clone().expect("an own-key scene");
    openai.event(&provider_delegation("d-1", 500));
    until_written(
        &scene,
        "session.commentary.append",
        |(content, delegation)| {
            content == VoiceNote::NothingWasDone.words() && delegation.as_deref() == Some("d-1")
        },
    )
    .await;
    assert!(
        until_more_heartbeats(&scene, 4).await,
        "the phone keeps sending the host its heartbeat"
    );
    assert_eq!(
        written_of(&scene, "session.commentary.append").len(),
        1,
        "the delegation is answered once: {:?}",
        written(&scene)
    );

    // The person's mute is advice to the provider, written by the host.
    let muted = scene
        .call(
            "voice_set_muted",
            json!({ "what": "microphone", "muted": true }),
        )
        .unwrap_or_default();
    assert_eq!(muted["capture"], "muted_by_person");
    assert!(
        scene
            .platform
            .commands()
            .contains(&"mute:Microphone:true".to_owned())
    );
    tokio::time::timeout(WATCHDOG, async {
        while !written(&scene)
            .iter()
            .any(|command| command["type"] == "session.input_audio.mute")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host wrote the mute to the provider");

    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let ended = scene
        .state_where("the end", |state| state["ended"]["cause"] == "requested")
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
    assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
    assert!(scene.platform.count("stop") >= 1, "the media is stopped");
    assert_eq!(
        what_reached_kalareach(&scene),
        (0, 0, 0),
        "the managed service and the account were asked for nothing"
    );
    scene.stop_host().await;
}

/// An owner that fails after the descriptor was received, on a phone with no account and on one
/// signed in, leaves a call on the host's key to the host when the host does not answer the stop: no
/// token is used and nothing goes to the managed service, the closing sentence is shown, and the
/// revocation owed toward the host stands, bounded by when the grant ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_does_not_confirm_a_close_leaves_an_own_key_call_to_the_host_and_sends_nothing_to_kalareach()
 {
    for signed_in in [None, Some(phone_grant(PHONE_TOKEN, 0))] {
        let signed = signed_in.is_some();
        let mut scene = own_scene_signed_in(own_timings(), signed_in).await;
        let prepared = scene.prepared().await;
        let reach = failing_reach(&scene, FailsAt::Pairing, 0);
        let calls = scene.phone.companion.app.state::<Calls>();
        let started = calls
            .start(
                own_request_of(&scene, &prepared),
                Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
                Arc::clone(&scene.tokens),
            )
            .await;
        assert!(
            matches!(started, Ok(companion_tauri::voice::Started::Result(_))),
            "an own-key call starts (signed in: {signed})"
        );
        scene
            .state_where("a running call", |state| state["running"] == true)
            .await;
        // The host revokes the grant, and its answer is lost: the phone cannot say the host closed
        // the call.
        scene.link.lose_the_answer_to(Some(HostMethod::VoiceStop));
        reach.told.store(1, Ordering::SeqCst);

        let ended = scene
            .state_where("the owner's failure", |state| {
                state["ended"]["cause"] == "owner_failed" && state["setting_up"] == false
            })
            .await;
        assert_eq!(
            ended["ended"]["broker"], "left_to_host",
            "(signed in: {signed}) {ended}"
        );
        // The stop was sent and its answer never came, so it may have reached the host: the phone
        // promises nothing of the host's own rule.
        assert_eq!(ended["ended"]["words"], HOST_UNHEARD_WORDS, "{ended}");
        assert!(scene.platform.count("stop") >= 1, "the media is stopped");
        let owed: Vec<&serde_json::Value> = ended["owed"]
            .as_array()
            .map(|owed| owed.iter().collect())
            .unwrap_or_default();
        let kinds: Vec<&str> = owed
            .iter()
            .filter_map(|entry| entry["kind"].as_str())
            .collect();
        assert!(
            kinds.contains(&"revocation"),
            "the revocation owed toward the host is kept: {kinds:?}"
        );
        assert!(
            kinds.contains(&"host_close") && !kinds.contains(&"service_close"),
            "the notice states the host's rule and no voice service's closure: {kinds:?}"
        );
        assert_eq!(
            left_to_host_notice(&ended),
            Some(json!(HOST_UNHEARD_WORDS)),
            "the notice kept says what the shown words say (signed in: {signed}): {ended}"
        );
        let grant_ends = owed
            .iter()
            .find(|entry| entry["kind"] == "revocation")
            .map_or(0, |entry| milliseconds(&entry["until_ms"]));
        assert!(
            grant_ends > now_ms(),
            "the revocation owed stands until the grant ends, not before"
        );
        assert_eq!(
            what_reached_kalareach(&scene),
            (0, 0, 0),
            "the managed service and the account were asked for nothing (signed in: {signed})"
        );
        scene.stop_host().await;
    }
}

/// A change of account does not end a call on the host's key: no account pays for it or controls
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_change_does_not_end_an_own_key_call() {
    let mut scene = own_scene_signed_in(own_timings(), Some(phone_grant(PHONE_TOKEN, 3600))).await;
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    scene
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await
        .expect("the phone signs out")
        .expect("a check that always stands");
    let beating = until_more_heartbeats(&scene, 6).await;

    let state = scene.state();
    assert_eq!(state["running"], true, "the call runs on: {state}");
    assert!(beating, "the phone keeps sending the host its heartbeat");
    assert!(state["ended"].is_null(), "no end: {state}");
    assert_eq!(scene.platform.count("stop"), 0, "the media is not stopped");
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// The person's mute and the hang-up are native code's and the host's own: a control whose answers
/// do not come leaves both working.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_mute_and_closure_survive_a_host_control_failure() {
    let mut scene = own_scene(own_timings()).await;
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    scene
        .link
        .lose_the_answer_to(Some(HostMethod::VoiceControl));
    assert!(
        until_more_heartbeats(&scene, 4).await,
        "the phone goes on sending heartbeats the host does not answer"
    );

    let muted = scene
        .call(
            "voice_set_muted",
            json!({ "what": "microphone", "muted": true }),
        )
        .unwrap_or_default();
    assert_eq!(muted["capture"], "muted_by_person", "{muted}");
    assert!(
        scene
            .platform
            .commands()
            .contains(&"mute:Microphone:true".to_owned())
    );

    scene.link.lose_the_answer_to(None);
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let ended = scene
        .state_where("the end", |state| state["ended"]["cause"] == "requested")
        .await;
    assert_eq!(ended["ended"]["closed_locally"], true, "{ended}");
    assert!(scene.platform.count("stop") >= 1, "the media is stopped");
    assert!(
        scene.link.sent(HostMethod::VoiceStop) >= 1,
        "the host was asked to revoke the grant"
    );
    scene.stop_host().await;
}

/// A host path that is lost: two heartbeats without an answer are told to the person, and a host
/// not heard from for the host's absent bound ends the call on this device, which stops its media.
/// The closing sentence says the call may run on only when the host's answer to the stop does not
/// settle it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_host_path_ends_the_call_by_the_hosts_absent_rule_and_the_device_ends_its_media() {
    // The stop that follows the silence is answered by the host, or refused by it with an error that
    // does not say whether the host holds the call. The answered pass waits until the phone has read
    // the host's answer to the stop: an answer that a lost connection took leaves the stop's outcome
    // unknown, which is neither ending that this case accepts.
    for stop_answered in [true, false] {
        let timings = Timings {
            // The phone's loop reads an answer only inside the miss bound of its beat, so the
            // control turns connected only when the host answers a beat within 8 s; a host that
            // answers no beat inside the miss bound before the absent bound of 10 s passes ends the
            // call before it is connected. These values hold for a host whose first answer comes up
            // to 5 s late: an answer inside the miss bound connects the control. The condition
            // above is what the values make rare and do not remove. The silence that ends the
            // call is made below by losing the answers. The link tells the phone the connection
            // ended after it writes each heartbeat, and the connection stays open, so the
            // heartbeats of the silent ten seconds queue at the host, which closes a connection that
            // has more than 64 frames unread. A beat of 500 ms nominally writes about twenty in that
            // time, fewer when a write is slow.
            host_beat: Some(Duration::from_millis(500)),
            host_miss: Duration::from_secs(8),
            host_silent: Duration::from_secs(10),
            ..own_timings()
        };
        let mut scene = own_scene(timings).await;
        let prepared = scene.prepared().await;
        let answer = scene.call("voice_start", scene.own_start_request(&prepared));
        assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
        scene
            .state_where("an attached control", |state| {
                state["control"] == "connected"
            })
            .await;

        scene.link.refuse_request(if stop_answered {
            None
        } else {
            Some((
                HostMethod::VoiceStop,
                kr_protocol::error::ProtocolError::new(
                    kr_protocol::error::ErrorCode::PermissionDenied,
                    "The host did not look at the call.",
                ),
            ))
        });
        scene
            .link
            .lose_the_answer_to(Some(HostMethod::VoiceControl));
        let told = scene
            .state_where("the notice of two beats unanswered", |state| {
                state["problems"]
                    .as_array()
                    .is_some_and(|problems| problems.iter().any(|each| each["kind"] == "host_path"))
            })
            .await;
        let notice = told["problems"]
            .as_array()
            .and_then(|problems| problems.iter().find(|each| each["kind"] == "host_path"))
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            notice["words"],
            "The host could not be reached. So it is not known whether the host still has the call."
        );
        assert_eq!(told["running"], true, "the call is not ended by two misses");
        assert_ne!(
            told["control"], "unreachable",
            "the host that does not answer is not the voice service: {told}"
        );

        // The host stays silent: the phone ends the call at the host's absent bound and asks the
        // host to stop the call. The host's answer to that stop is read before the ending is judged.
        // The wait is bounded by the case itself, at five times the absent bound, so that a call the
        // absent rule does not end fails here and not in a wait of the shared helpers; five times
        // the absent bound is under the shared watchdog while the absent bound is under 12 s.
        let waited = tokio::time::timeout(timings.host_silent * 5, async {
            if stop_answered {
                scene
                    .link
                    .until_the_host_answers(1, HostMethod::VoiceStop)
                    .await;
            }
            scene
                .state_where("the end", |state| state["ended"]["cause"] == "host_silent")
                .await
        })
        .await;
        let state = scene.state();
        assert_eq!(
            state["ended"]["cause"], "host_silent",
            "the host's silence did not end the call: {state}"
        );
        let ended = waited.unwrap_or(state);
        assert!(scene.platform.count("stop") >= 1, "the media is stopped");
        let owed_kinds: Vec<String> = ended["owed"]
            .as_array()
            .map(|owed| {
                owed.iter()
                    .filter_map(|entry| entry["kind"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if stop_answered {
            // The host revoked the grant and closed the call at OpenAI: nothing is left to it.
            assert_eq!(
                ended["ended"]["words"], HOST_SILENT_SETTLED_WORDS,
                "{ended}"
            );
            assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
            assert!(
                !owed_kinds.iter().any(|kind| kind == "host_close"),
                "a call the host settled is not owed as left to it: {owed_kinds:?}"
            );
        } else {
            assert_eq!(ended["ended"]["words"], HOST_UNHEARD_WORDS, "{ended}");
            assert_eq!(ended["ended"]["broker"], "left_to_host", "{ended}");
            assert!(
                owed_kinds.iter().any(|kind| kind == "host_close"),
                "a call the host did not settle is owed as left to it: {owed_kinds:?}"
            );
            assert_eq!(
                left_to_host_notice(&ended),
                Some(json!(HOST_UNHEARD_WORDS)),
                "the notice kept says what the shown words say: {ended}"
            );
        }
        scene.stop_host().await;
    }
}

/// A grant the host revoked while the provider's hangup failed does not close the call: the phone
/// does not show it closed by the host, however it ended. The call is left to the host with the
/// notice that the host could not confirm the close, the grant's revocation is not owed, and
/// nothing reaches the voice service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_the_host_revoked_without_the_provider_confirming_the_close_leaves_an_own_key_call_to_the_host()
 {
    for by_the_person in [true, false] {
        let mut scene = own_scene(own_timings()).await;
        let openai = scene.openai.clone().expect("an own-key scene");
        let prepared = scene.prepared().await;
        openai.answer_close(false);
        openai.script_hangup(
            kr_client::services::own_voice::stand_in::HangupScript::Answer(500, None),
        );
        let cause = if by_the_person {
            let answer = scene.call("voice_start", scene.own_start_request(&prepared));
            assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
            scene
                .state_where("an attached control", |state| {
                    state["control"] == "connected"
                })
                .await;
            scene
                .call("voice_stop", json!({ "voiceSessionId": null }))
                .expect("the call ends");
            "requested"
        } else {
            let reach = failing_reach(&scene, FailsAt::Pairing, 0);
            let calls = scene.phone.companion.app.state::<Calls>();
            let started = calls
                .start(
                    own_request_of(&scene, &prepared),
                    Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
                    Arc::clone(&scene.tokens),
                )
                .await;
            assert!(
                matches!(started, Ok(companion_tauri::voice::Started::Result(_))),
                "an own-key call starts"
            );
            scene
                .state_where("a running call", |state| state["running"] == true)
                .await;
            reach.told.store(1, Ordering::SeqCst);
            "owner_failed"
        };
        let ended = scene
            .state_where("the end", |state| {
                state["ended"]["cause"] == cause && state["setting_up"] == false
            })
            .await;
        assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
        assert_eq!(
            ended["ended"]["host"]["broker_notified"], false,
            "the host did not confirm the provider's closure ({cause}): {ended}"
        );
        assert_eq!(
            ended["ended"]["broker"], "left_to_host",
            "({cause}) {ended}"
        );
        assert!(
            ended["ended"]["words"]
                .as_str()
                .is_some_and(|words| words.ends_with(HOST_UNCONFIRMED_WORDS)),
            "the call is said to be left to the host, which could not confirm the close ({cause}): {ended}"
        );
        let owed_kinds: Vec<&str> = ended["owed"]
            .as_array()
            .map(|owed| {
                owed.iter()
                    .filter_map(|entry| entry["kind"].as_str())
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            owed_kinds.contains(&"host_close") && !owed_kinds.contains(&"service_close"),
            "the notice that the host could not confirm the close is owed ({cause}): {owed_kinds:?}"
        );
        assert!(
            !owed_kinds.contains(&"revocation"),
            "the grant was revoked, so no revocation is owed ({cause}): {owed_kinds:?}"
        );
        assert_eq!(
            what_reached_kalareach(&scene),
            (0, 0, 0),
            "the managed service and the account were asked for nothing ({cause})"
        );
        scene.stop_host().await;
    }
}

/// The kinds of what a call left owed, as the page reads them.
fn owed_kinds_of(state: &serde_json::Value) -> Vec<String> {
    state["owed"]
        .as_array()
        .map(|owed| {
            owed.iter()
                .filter_map(|entry| entry["kind"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// A call left to the host stays owed past the end of its grant, with the host's rule, until the
/// host says the call is closed: a revoked grant whose closure the provider did not confirm does not
/// say that, and neither does a host that holds no such call, which is what a host answers to a
/// second stop after it took the call out of its list. What is owed to a host that is reached is
/// asked again, as a stop, each time the host is reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_left_to_the_host_stays_owed_past_its_grant_until_the_host_says_it_is_closed() {
    let mut scene = own_scene(own_timings()).await;
    let openai = scene.openai.clone().expect("an own-key scene");
    let prepared = scene.prepared().await;
    let answer = scene
        .call("voice_start", scene.own_start_request(&prepared))
        .expect("an own-key call starts");
    let live: kr_protocol::ids::VoiceSessionId = answer
        .pointer("/value/outcome/started/session/voice_session_id")
        .and_then(serde_json::Value::as_str)
        .expect("a voice session")
        .parse()
        .expect("an identifier");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    let this_host = (host.host_device_id, connection.environment_id());
    let unknown = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let long_past = now_ms().saturating_sub(3_600_000);
    let owed = |kind: &str, id: kr_protocol::ids::VoiceSessionId, until_ms: u64| {
        companion_tauri::voice::OwedView {
            kind: kind.to_owned(),
            words: "The host's rule.".to_owned(),
            action_id: None,
            voice_session_id: Some(id.to_string()),
            until_ms,
            host_reference: "a-host".to_owned(),
            host_name: "A host".to_owned(),
            host: Some(this_host),
            pairing: None,
        }
    };
    let lapsed_revocation = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    // A revocation the host holds no call for is settled by its answer, and it is asked after the
    // calls left to the host: the phone's task asks each in turn, so that its settling is the
    // event that the calls before it were asked and answered.
    let last_asked = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let relaunch = |name: &str, last: kr_protocol::ids::VoiceSessionId| {
        let directory = scene.phone.data.path().join(name);
        Kept::at(&directory)
            .write(&companion_tauri::voice::KeptVoice {
                owed: vec![
                    owed("host_close", live, long_past),
                    owed("host_close", unknown, long_past),
                    owed("revocation", lapsed_revocation, long_past),
                    owed("revocation", last, now_ms() + 3_600_000),
                ],
                note: None,
            })
            .expect("the file is written");
        calls_on_phone(
            ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
            service_at(scene.stand_in.origin()),
            quick(),
            Kept::at(&directory),
        )
    };
    let ids = |calls: &Calls| -> Vec<(String, Option<String>)> {
        calls
            .state(None)
            .owed
            .iter()
            .map(|entry| (entry.kind.clone(), entry.voice_session_id.clone()))
            .collect()
    };
    let stays = [
        ("host_close".to_owned(), Some(live.to_string())),
        ("host_close".to_owned(), Some(unknown.to_string())),
    ];
    let relaunched = relaunch("relaunch-left-to-host", last_asked);
    let asked_last = |calls: &Calls, last: kr_protocol::ids::VoiceSessionId| {
        ids(calls).contains(&("revocation".to_owned(), Some(last.to_string())))
    };
    let held: Vec<_> = ids(&relaunched)
        .into_iter()
        .filter(|(kind, _)| kind == "host_close")
        .collect();
    assert_eq!(
        held, stays,
        "a grant that ended long ago ends the revocation owed and not the call left to the host"
    );

    // The host revokes the live call's grant and the provider does not confirm the closure: that is
    // no word that the call is closed. The host holds no call by the other name, and a host that
    // holds none is no word either.
    openai.answer_close(false);
    openai.script_hangup(kr_client::services::own_voice::stand_in::HangupScript::Answer(500, None));
    relaunched.host_reached(this_host.0, this_host.1, connection.session());
    tokio::time::timeout(WATCHDOG, async {
        while asked_last(&relaunched, last_asked) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host was asked about the calls and settled the revocation asked last");
    assert_eq!(
        ids(&relaunched),
        stays,
        "a revoked grant with the closure unconfirmed, and a host that holds no such call, leave the call to the host"
    );

    // The second reach: the host took the live call out of its list at the first stop, and a stop for
    // it is now answered as a call the host does not hold, which is no word that the call is closed.
    let second_last = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let again = relaunch("second-reach-left-to-host", second_last);
    again.host_reached(this_host.0, this_host.1, connection.session());
    tokio::time::timeout(WATCHDOG, async {
        while asked_last(&again, second_last) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host was asked again and settled the revocation asked last");
    assert_eq!(
        ids(&again),
        stays,
        "a host that holds no such call after the first stop does not say the call is closed"
    );
    scene.stop_host().await;
}

/// Each stop this device asks again of a host it reaches is an action of its own, and one the host
/// does not answer in time is settled in the connection's book: stops asked again and again leave
/// nothing unresolved there, and the call left to the host stays owed through all of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stops_asked_again_of_a_host_that_does_not_answer_leave_nothing_unresolved_on_the_connection()
 {
    let mut scene = own_scene(own_timings()).await;
    let connection = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected");
    let companion_tauri::connection::Standing::Paired { host, .. } = connection.standing() else {
        panic!("the phone is a paired device");
    };
    let this_host = (host.host_device_id, connection.environment_id());
    let session = connection.session();
    let left = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let owed = |kind: &str, id: kr_protocol::ids::VoiceSessionId, until_ms: u64| {
        companion_tauri::voice::OwedView {
            kind: kind.to_owned(),
            words: "The host's rule.".to_owned(),
            action_id: None,
            voice_session_id: Some(id.to_string()),
            until_ms,
            host_reference: "a-host".to_owned(),
            host_name: "A host".to_owned(),
            host: Some(this_host),
            pairing: None,
        }
    };
    let ids = |calls: &Calls| -> Vec<(String, Option<String>)> {
        calls
            .state(None)
            .owed
            .iter()
            .map(|entry| (entry.kind.clone(), entry.voice_session_id.clone()))
            .collect()
    };
    for round in 1..=3 {
        // A revocation is asked after the call left to the host: its being settled is the event that
        // the stop for the call was asked, was not answered, and was given up.
        let revocation = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
        let directory = scene.phone.data.path().join(format!("stops-again-{round}"));
        Kept::at(&directory)
            .write(&companion_tauri::voice::KeptVoice {
                owed: vec![
                    owed("host_close", left, now_ms().saturating_sub(3_600_000)),
                    owed("revocation", revocation, now_ms() + 3_600_000),
                ],
                note: None,
            })
            .expect("the file is written");
        let relaunched = calls_on_phone(
            ScriptedCalls::new() as Arc<dyn companion_platform::call::CallPlatform>,
            service_at(scene.stand_in.origin()),
            Timings {
                host_within: Duration::from_millis(300),
                ..quick()
            },
            Kept::at(&directory),
        );
        let revocation_owed =
            || ids(&relaunched).contains(&("revocation".to_owned(), Some(revocation.to_string())));
        // The revocation is settled only if the host answers it within `host_within`: a host that is
        // slower leaves it owed, and the device asks again when the host is reached again. Each
        // asking is one more go at the same event: a stop that is held and given up, and the
        // revocation asked after it.
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let carried = scene.link.sent(HostMethod::VoiceStop);
                scene.link.hold_next_request(HostMethod::VoiceStop);
                relaunched.host_reached(this_host.0, this_host.1, session.clone());
                scene.link.until_request_held().await;
                assert!(
                    !session.submitted_actions().await.is_empty(),
                    "round {round}: the stop that is held is on the connection's book"
                );
                // The asking is over when the revocation is settled, or when the stop asked after the
                // held one has been carried to the host and given up, leaving nothing on the book.
                loop {
                    if !revocation_owed() {
                        return;
                    }
                    if scene.link.sent(HostMethod::VoiceStop) > carried
                        && session.submitted_actions().await.is_empty()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                scene.link.release_request();
            }
        })
        .await
        .expect("the stop was given up and the revocation asked after it was settled");
        let book = until_the_book(&session, <[_]>::is_empty).await;
        assert!(
            book.is_empty(),
            "round {round}: a stop the host did not answer in time is not left unresolved: {book:?}"
        );
        assert_eq!(
            ids(&relaunched),
            [("host_close".to_owned(), Some(left.to_string()))],
            "round {round}: the call left to the host stays owed"
        );
        scene.link.release_request();
    }
    scene.stop_host().await;
}

/// A start the host accepts shows the calls this device left to it closed: the host makes a call on
/// its own key only when it holds no other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_the_host_accepts_takes_back_the_notice_of_a_call_left_to_it() {
    let mut scene = own_scene(own_timings()).await;
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    // The host acts on the stop and its answer is lost: the call is left to the host.
    scene.link.lose_the_answer_to(Some(HostMethod::VoiceStop));
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let left = scene
        .state_where("the call left to the host", |state| {
            state["ended"]["broker"] == "left_to_host"
        })
        .await;
    assert!(
        owed_kinds_of(&left).contains(&"host_close".to_owned()),
        "{left}"
    );

    scene.link.lose_the_answer_to(None);
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "the host accepts another start: {answer:?}");
    // The call the host accepted runs: the host's word that it made it is what the notice of the call
    // left to it answers to.
    let started = scene
        .state_where("the accepted call running", |state| {
            state["running"] == true
        })
        .await;
    assert!(
        !owed_kinds_of(&started).contains(&"host_close".to_owned()),
        "the notice of a call left to the host is taken back: {started}"
    );
    scene.stop_host().await;
}

/// The host's reply to the request to send the context is lost: the host's news about the send
/// still applies, because the phone knows the send by an identity it made before it asked. The
/// notice that the host did not say whether it took the request is taken back when the news says
/// the send is done, and the end of the call adds nothing of a send that finished.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hosts_news_of_a_context_send_applies_when_its_reply_was_lost() {
    let mut scene = own_scene(own_timings()).await;
    scene
        .link
        .lose_the_answer_to(Some(HostMethod::VoiceContextSend));
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    // The host's sender writes the context whether or not the phone heard its answer.
    until_written(&scene, "session.thinking.append", |_| true).await;
    let opening = |state: &serde_json::Value| -> Vec<(String, bool)> {
        state["problems"]
            .as_array()
            .map(|problems| {
                problems
                    .iter()
                    .filter(|each| each["kind"] == "opening_context")
                    .map(|each| {
                        (
                            each["words"].as_str().unwrap_or_default().to_owned(),
                            each["over"] == true,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    // The host's news of the send comes on the heartbeats that follow the sender's last append.
    assert!(
        until_more_heartbeats(&scene, 3).await,
        "the host's heartbeats go on"
    );
    let done = scene.state();
    assert_eq!(
        done["context"]["state"], "done",
        "the news that the send is done is the phone's, whatever the reply said: {done}"
    );
    assert_eq!(
        opening(&done),
        [(
            "This call may not have been given the host's context for its session: the host did not say whether it accepted the request to send it.".to_owned(),
            true
        )],
        "the notice taken back by the news that the send is done: {done}"
    );
    scene
        .call("voice_stop", json!({ "voiceSessionId": null }))
        .expect("the call ends");
    let ended = scene
        .state_where("the end", |state| state["running"] == false)
        .await;
    assert!(
        opening(&ended).iter().all(|(_, over)| *over),
        "the end adds no notice of a send that finished: {ended}"
    );
    scene.stop_host().await;
}

/// The host's first answer comes after two beats that got none, before any answer attached the
/// control: the notice of the two misses is taken back all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_after_two_misses_before_any_attachment_takes_back_the_notice() {
    let timings = Timings {
        host_miss: Duration::from_millis(150),
        host_silent: Duration::from_secs(30),
        ..own_timings()
    };
    let mut scene = own_scene(timings).await;
    let prepared = scene.prepared().await;
    scene
        .link
        .lose_the_answer_to(Some(HostMethod::VoiceControl));
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("the notice of two beats unanswered", |state| {
            state["problems"]
                .as_array()
                .is_some_and(|problems| problems.iter().any(|each| each["kind"] == "host_path"))
        })
        .await;
    scene.link.lose_the_answer_to(None);
    let back = scene
        .state_where("the control attached", |state| {
            state["control"] == "connected"
        })
        .await;
    assert!(
        back["problems"].as_array().is_some_and(|problems| {
            problems
                .iter()
                .filter(|each| each["kind"] == "host_path")
                .all(|each| each["over"] == true)
        }),
        "the notice of two beats unanswered is taken back: {back}"
    );
    assert_eq!(back["running"], true, "{back}");
    scene.stop_host().await;
}

/// The phone gives up on the answer to a heartbeat held at the writer, not on the write: it stays
/// on the connection's book, and no other heartbeat is written beside it while it is held, though
/// the phone counts a miss for each period. Once it is let go its action leaves the book, whoever
/// waited for it, and the next heartbeat goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_the_phone_gave_up_on_is_settled_in_the_connections_book() {
    let timings = Timings {
        host_miss: Duration::from_millis(200),
        host_silent: Duration::from_secs(30),
        ..own_timings()
    };
    let mut scene = own_scene(timings).await;
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let session = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected")
        .session();
    // The call's attach note is a voice.control write of its own, started with the control's
    // attach and under no beat's gate. It has passed the writer once the host has written its
    // words to the provider; the hold is set after that, so that it takes a heartbeat.
    tokio::time::timeout(WATCHDOG, async {
        while !written_of(&scene, "session.instructions.append")
            .iter()
            .any(|(content, _)| {
                content == VoiceNote::HostActionsAvailable.words()
                    || content == VoiceNote::HostActionsUnavailable.words()
            })
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the host never wrote the attach note before the heartbeat was held: {:?}",
            written(&scene)
        )
    });
    // The next heartbeat is held at the writer, before any of it is written.
    scene.link.hold_next_request(HostMethod::VoiceControl);
    scene.link.until_request_held().await;
    let written = scene.link.sent(HostMethod::VoiceControl);
    // The held write is the heartbeat the link has not sent. On a loaded machine an action it did
    // send, an earlier heartbeat or the call's opening context, can still stand on the book now
    // and leave it on its own while the notice is waited for. The attach note, a voice.control
    // write the link may not have sent yet, is no heartbeat, whatever its place on the book.
    let held: Vec<_> = session
        .submitted_actions()
        .await
        .iter()
        .filter(|action| {
            action.method == HostMethod::VoiceControl
                && matches!(
                    action.params.to_typed::<VoiceControlParams>(),
                    Ok(VoiceControlParams {
                        arm: VoiceControlArm::Heartbeat { .. },
                        ..
                    })
                )
                && !scene
                    .link
                    .sent_actions(action.method)
                    .contains(&action.action_id.to_string())
        })
        .map(|action| action.action_id)
        .collect();
    assert_eq!(
        held.len(),
        1,
        "the heartbeat held at the writer is the one write the link has not sent: {held:?}"
    );
    assert!(
        !held.is_empty(),
        "the held write is on the connection's book"
    );
    // Its time is out and the next period's beat finds the writer taken: two misses, which the
    // phone tells as the notice of two beats unanswered. The wait ends at that notice, or at a
    // heartbeat written beside the held one, which is what the phone must not do.
    let two_beats_unanswered = |state: &serde_json::Value| {
        state["problems"]
            .as_array()
            .is_some_and(|problems| problems.iter().any(|each| each["kind"] == "host_path"))
    };
    let told = tokio::time::timeout(Duration::from_secs(10), async {
        while scene.link.sent(HostMethod::VoiceControl) == written
            && !two_beats_unanswered(&scene.state())
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_eq!(
        scene.link.sent(HostMethod::VoiceControl),
        written,
        "a heartbeat was written beside the held one"
    );
    assert!(
        told.is_ok(),
        "the notice of two beats unanswered was not told: {}",
        scene.state()
    );
    let book: Vec<_> = session
        .submitted_actions()
        .await
        .iter()
        .map(|action| action.action_id)
        .collect();
    assert!(
        held.iter().all(|action| book.contains(action)),
        "the held write left the book while it was held: {held:?} in {book:?}"
    );
    // Let go, the write ends and its action leaves the book, though nobody waits for its answer.
    scene.link.release_request();
    let book = until_the_book(&session, |book| {
        held.iter().all(|action| !book.contains(action))
    })
    .await;
    assert!(
        held.iter().all(|action| !book.contains(action)),
        "the write that was held is still on the book: {held:?} in {book:?}"
    );
    assert!(
        until_more_heartbeats(&scene, 2).await,
        "the phone does not go on writing to the host after the held write ended"
    );
    scene.stop_host().await;
}

/// A call whose owner fails while a heartbeat is held at the writer ends that write in the
/// cleanup the supervisor makes: the cleanup does not wait for the writer, which is let go only
/// after the last assertion, and the write's action leaves the connection's book within the bound
/// the cleanup gives a local step, not later when the heartbeat loop gives up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_that_fails_ends_the_heartbeat_write_it_held_within_the_cleanups_bound() {
    let timings = Timings {
        host_beat: Some(Duration::from_secs(5)),
        host_miss: Duration::from_millis(200),
        host_silent: Duration::from_secs(60),
        local_within: Duration::from_secs(2),
        ..own_timings()
    };
    let bound = timings.local_within;
    let mut scene = own_scene(timings).await;
    let prepared = scene.prepared().await;
    let reach = failing_reach(&scene, FailsAt::Pairing, 0);
    let calls = scene.phone.companion.app.state::<Calls>();
    let started = calls
        .start(
            own_request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await;
    assert!(
        matches!(started, Ok(companion_tauri::voice::Started::Result(_))),
        "an own-key call starts"
    );
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    let session = scene
        .phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .connection()
        .expect("the phone is connected")
        .session();
    // The next heartbeat is held at the writer, before any of it is written, and stays held.
    scene.link.hold_next_request(HostMethod::VoiceControl);
    scene.link.until_request_held().await;
    let held: Vec<_> = session
        .submitted_actions()
        .await
        .iter()
        .map(|action| action.action_id)
        .collect();
    assert!(
        !held.is_empty(),
        "the held write is on the connection's book"
    );

    // The owner fails. Its cleanup ends while the writer is still held.
    reach.told.store(1, Ordering::SeqCst);
    scene
        .state_where("the owner's failure", |state| {
            state["ended"]["cause"] == "owner_failed" && state["setting_up"] == false
        })
        .await;
    // Only the bounded loop sets these two: a wait that ends at its bound leaves `ended` false.
    let mut ended = false;
    let mut last_book = Vec::new();
    let _ = tokio::time::timeout(bound, async {
        loop {
            let book: Vec<_> = session
                .submitted_actions()
                .await
                .iter()
                .map(|action| action.action_id)
                .collect();
            ended = held.iter().all(|action| !book.contains(action));
            last_book = book;
            if ended {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        ended,
        "the write that was held was not ended with the failed owner's cleanup, within {bound:?}: {held:?} in {last_book:?}"
    );
    scene.link.release_request();
    scene.stop_host().await;
}

/// A start the person asked as managed that the host answers with a call on its owner's own key is
/// ended, whatever the host's answer to the stop: the call is cleaned up as the host-controlled call
/// it is, so nothing is asked of the voice service or the account, and the words say the host ran
/// the call on another provider than the one shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_managed_start_the_host_makes_on_its_own_key_is_ended_and_closed_through_the_host() {
    for stop_answered in [true, false] {
        let mut scene =
            own_scene_signed_in(own_timings(), Some(phone_grant(PHONE_TOKEN, 3600))).await;
        let prepared = scene.prepared().await;
        let mut request = scene.own_start_request(&prepared);
        request["params"]["provider"] = json!("managed");
        request["params"]["duration_seconds"] = json!(600);
        if !stop_answered {
            scene.link.lose_the_answer_to(Some(HostMethod::VoiceStop));
        }
        let _ = scene.call("voice_start", request);
        // The setup is over, with the call ended or running: what it came to is for the case to read.
        let ended = scene
            .state_where("the setup over", |state| {
                state["setting_up"] == false
                    && (state["running"] == true || state["ended"].is_object())
            })
            .await;
        assert_eq!(ended["ended"]["cause"], "step_failed", "{ended}");
        let mismatch = "The call could not be set up on this device: the host started the call on another provider than the one this device showed, so the call was ended";
        let words = ended["ended"]["words"].as_str().unwrap_or_default();
        if stop_answered {
            assert_eq!(words, mismatch, "{ended}");
        } else {
            // A stop the host did not answer leaves the call to it, and the sentence says so: the
            // clause that ends the setup is ended by a full stop where the next sentence follows.
            assert_eq!(
                words,
                format!("{mismatch}. {HOST_UNHEARD_WORDS}"),
                "{ended}"
            );
        }
        assert!(scene.platform.count("stop") >= 1, "the media is stopped");
        let kinds = owed_kinds_of(&ended);
        assert!(!kinds.contains(&"service_close".to_owned()), "{kinds:?}");
        if stop_answered {
            assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
            assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
        } else {
            assert_eq!(ended["ended"]["broker"], "left_to_host", "{ended}");
            assert!(kinds.contains(&"host_close".to_owned()), "{kinds:?}");
            assert_eq!(
                left_to_host_notice(&ended),
                Some(json!(HOST_UNHEARD_WORDS)),
                "the notice kept says what the shown words say: {ended}"
            );
        }
        assert_eq!(
            what_reached_kalareach(&scene),
            (0, 0, 0),
            "the voice service and the account were asked for nothing (stop answered: {stop_answered})"
        );
        scene.stop_host().await;
    }
}

/// A call the host swept out of its list before the person's stop reached it, when the phone had not
/// heard the host's news of it, ends as the person ended it: the stop finds no call, the look for the
/// host's final status finds the close confirmed, and nothing is left to the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_person_who_ends_a_call_the_host_swept_unheard_is_not_told_it_is_left_to_the_host() {
    // The host's beats are far apart: its news of the sweep does not reach the phone before the stop.
    let timings = Timings {
        host_beat: Some(Duration::from_secs(60)),
        ..own_timings()
    };
    let mut scene = own_scene(timings).await;
    let openai = scene.openai.clone().expect("an own-key scene");
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    openai.event(&json!({
        "type": "session.closed", "event_id": "e-1", "reason": "expired",
        "session": { "id": "live_1", "model": "gpt-live-1", "status": "active", "expires_at": 1 },
        "usage": { "seconds": 3 },
    }));
    // The host's sweep, run at once in place of at its tick, until the provider's closure is known to it.
    let voice = scene.host().controller().voice();
    tokio::time::timeout(WATCHDOG, async {
        while voice.coordinator().live_sessions() != 0 {
            voice.tick(now_ms()).await;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host's sweep took the call out of its list");

    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let ended = scene
        .state_where("the end the person asked for", |state| {
            state["ended"]["cause"] == "requested"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "not_held", "{ended}");
    assert_eq!(ended["ended"]["words"], "You ended the call.", "{ended}");
    assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
    assert!(
        !owed_kinds_of(&ended).contains(&"host_close".to_owned()),
        "nothing is left to the host: {ended}"
    );
    scene.stop_host().await;
}

/// A call the host ended and swept out of its list before this phone's stop reached it, with the
/// close at the provider not confirmed, is not a closed call: the stop finds no call, the phone asks
/// for the host's final status, hears that the host could not confirm the close, and leaves the call
/// to the host in the host's own words, with the notice kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_finds_no_call_at_a_host_whose_close_was_unconfirmed_leaves_the_call_to_the_host()
 {
    // The host's beats are far apart: its news of the sweep does not reach the phone before the stop.
    let timings = Timings {
        host_beat: Some(Duration::from_secs(60)),
        ..own_timings()
    };
    let mut scene = own_scene(timings).await;
    let openai = scene.openai.clone().expect("an own-key scene");
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    // The host loses its connection to OpenAI and cannot restore it, and its own hang-up is lost.
    for _ in 0..2 {
        openai.script_hangup(kr_client::services::own_voice::stand_in::HangupScript::Lost);
    }
    for _ in 0..200 {
        openai.fail_attach(kr_client::services::own_voice::AttachFault::Unavailable);
    }
    openai.drop_socket();
    // The host's sweep, run at once in place of at its tick, until the call is out of its list.
    let voice = scene.host().controller().voice();
    tokio::time::timeout(WATCHDOG, async {
        while voice.coordinator().live_sessions() != 0 {
            voice.tick(now_ms()).await;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host's sweep took the call out of its list");

    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let ended = scene
        .state_where("the end the person asked for", |state| {
            state["ended"]["cause"] == "requested"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "not_held", "{ended}");
    assert_eq!(
        ended["ended"]["words"],
        format!("You ended the call. {HOST_UNCONFIRMED_WORDS}"),
        "{ended}"
    );
    assert_eq!(ended["ended"]["broker"], "left_to_host", "{ended}");
    assert_eq!(
        ended["owed"]
            .as_array()
            .and_then(|owed| owed.iter().find(|each| each["kind"] == "host_close"))
            .map(|each| each["words"].clone()),
        Some(json!(HOST_UNCONFIRMED_WORDS)),
        "the call is owed to the host with the host's own words: {ended}"
    );
    scene.stop_host().await;
}

/// A call the host ended and swept out of its list before this phone's stop reached it was closed by
/// the host: the phone shows only the host's own words, and nothing about the call running on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_the_host_swept_before_the_phones_stop_reached_it_is_not_left_to_the_host() {
    let mut scene = own_scene(own_timings()).await;
    let openai = scene.openai.clone().expect("an own-key scene");
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;

    // The phone's stop waits until the host's own sweep has taken the call out of its list.
    scene.link.hold_next_request(HostMethod::VoiceStop);
    openai.event(&json!({
        "type": "session.closed", "event_id": "e-1", "reason": "expired",
        "session": { "id": "live_1", "model": "gpt-live-1", "status": "active", "expires_at": 1 },
        "usage": { "seconds": 3 },
    }));
    scene.link.until_request_held().await;
    // The host's sweep, run at once in place of at its tick.
    let voice = scene.host().controller().voice();
    voice.tick(now_ms()).await;
    assert_eq!(
        voice.coordinator().live_sessions(),
        0,
        "the host's sweep took the call out of its list"
    );
    scene.link.release_request();

    let ended = scene
        .state_where("the end the host's news brings", |state| {
            state["ended"]["cause"] == "provider_closed"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "not_held", "{ended}");
    assert_eq!(
        ended["ended"]["words"], "OpenAI closed the call.",
        "{ended}"
    );
    assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
    let owed_kinds: Vec<&str> = ended["owed"]
        .as_array()
        .map(|owed| {
            owed.iter()
                .filter_map(|entry| entry["kind"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        !owed_kinds.contains(&"host_close") && !owed_kinds.contains(&"revocation"),
        "nothing is left to the host: {owed_kinds:?}"
    );
    scene.stop_host().await;
}

/// What the host's news about the context it was sending comes to when the call ends under it, by
/// the cause: the side channel lost and not restored, the call's time limit, and the provider's own
/// closure. The call's native peer looks connected throughout, so only the host's end closes the
/// media; the owner shows that the opening context was cut, whichever cause ended the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owner_ends_its_context_state_on_progress_news_through_recovery_deadline_and_provider_closure_while_the_peer_looks_connected()
 {
    for (cause, word, words) in [
        // The host could not restore the channel and closed the call at OpenAI itself.
        ("recovery", "host_stopped", "The host ended the call."),
        // The host could not restore the channel and could not confirm that it closed the call.
        (
            "recovery_unconfirmed",
            "host_sideband_lost",
            "The host lost its connection to OpenAI and could not restore it, so the call was ended.",
        ),
        ("deadline", "deadline", "The call reached its time limit."),
        (
            "provider_closure",
            "provider_closed",
            "OpenAI closed the call.",
        ),
    ] {
        let mut scene = own_scene(own_timings()).await;
        let openai = scene.openai.clone().expect("an own-key scene");
        // The request for the context is held until the provider has been told to take no command, so
        // that the host's sender is held at its first append.
        scene.link.hold_next_request(HostMethod::VoiceContextSend);
        let prepared = scene.prepared().await;
        let mut request = scene.own_start_request(&prepared);
        if cause == "deadline" {
            request["params"]["duration_seconds"] = json!(8);
        }
        let answer = scene.call("voice_start", request);
        assert!(
            answer.is_ok(),
            "an own-key call starts ({cause}): {answer:?}"
        );
        scene.link.until_request_held().await;
        openai.acknowledge(false);
        scene.link.release_request();
        until_written(&scene, "session.thinking.append", |_| true).await;
        assert_eq!(scene.link.sent(HostMethod::VoiceContextSend), 1, "{cause}");
        assert_eq!(
            scene.platform.count("stop"),
            0,
            "the peer is connected ({cause})"
        );

        match cause {
            "recovery" | "recovery_unconfirmed" => {
                if cause == "recovery_unconfirmed" {
                    // The host's own hang-up and the one the phone's stop asks for are both lost.
                    for _ in 0..2 {
                        openai.script_hangup(
                            kr_client::services::own_voice::stand_in::HangupScript::Lost,
                        );
                    }
                }
                for _ in 0..200 {
                    openai.fail_attach(kr_client::services::own_voice::AttachFault::Unavailable);
                }
                openai.drop_socket();
            }
            "provider_closure" => openai.event(&json!({
                "type": "session.closed", "event_id": "e-1", "reason": "expired",
                "session": {
                    "id": "live_1", "model": "gpt-live-1", "status": "active", "expires_at": 1
                },
                "usage": { "seconds": 3 },
            })),
            _ => {}
        }

        let ended = scene
            .state_where("the end the host's news brings", |state| {
                state["ended"]["cause"] == word
            })
            .await;
        if cause == "deadline" {
            // The phone's own clock may end the call before the host's news of its deadline: the host
            // then revokes the grant while its sender is held and cannot confirm the provider's
            // closure, and the call is left to it in the host's words.
            let shown = ended["ended"]["words"].as_str().unwrap_or_default();
            assert!(
                shown == words || shown == format!("{words} {HOST_UNCONFIRMED_WORDS}"),
                "({cause}) {ended}"
            );
        } else if cause == "recovery_unconfirmed" {
            // The host could not confirm that it closed the call: the end says so, with the charge
            // warning, and the call stays owed to the host.
            assert_eq!(
                ended["ended"]["words"],
                format!("{words} {HOST_UNCONFIRMED_WORDS}"),
                "({cause}) {ended}"
            );
        } else {
            assert_eq!(ended["ended"]["words"], words, "({cause}) {ended}");
        }
        let owes_the_host = owed_kinds_of(&ended).contains(&"host_close".to_owned());
        if cause == "recovery_unconfirmed" {
            assert_eq!(
                ended["ended"]["broker"], "left_to_host",
                "({cause}) {ended}"
            );
            assert!(
                owes_the_host,
                "the call is left to the host ({cause}): {ended}"
            );
            assert_eq!(
                ended["owed"]
                    .as_array()
                    .and_then(|owed| owed.iter().find(|each| each["kind"] == "host_close"))
                    .map(|each| each["words"].clone()),
                Some(json!(HOST_UNCONFIRMED_WORDS)),
                "the notice of the call left to the host does not say the host closes it later ({cause})"
            );
            // The host takes the call out of its list when it is asked to stop, and what it answers
            // to a stop again is no word that the provider closed the call.
            let session = answer
                .as_ref()
                .ok()
                .and_then(|answer| {
                    answer
                        .pointer("/value/outcome/started/session/voice_session_id")
                        .cloned()
                })
                .expect("the voice session of the call");
            for _ in 0..2 {
                let _ = scene.call("voice_stop", json!({ "voiceSessionId": session }));
                let after = scene.state();
                assert_eq!(
                    after["ended"]["broker"], "left_to_host",
                    "({cause}) {after}"
                );
                assert!(
                    owed_kinds_of(&after).contains(&"host_close".to_owned()),
                    "a stop again does not settle the call left to the host ({cause}): {after}"
                );
                assert_eq!(
                    after["ended"]["words"],
                    format!("{words} {HOST_UNCONFIRMED_WORDS}"),
                    "the charge warning stands ({cause}): {after}"
                );
            }
        } else if cause != "deadline" {
            assert_eq!(
                ended["ended"]["broker"], "closed_by_host",
                "({cause}) {ended}"
            );
            assert!(
                !owes_the_host,
                "nothing is left to the host ({cause}): {ended}"
            );
        }
        assert!(
            scene.platform.count("stop") >= 1,
            "the host's end closes the media ({cause})"
        );
        let cut = ended["problems"]
            .as_array()
            .and_then(|problems| {
                problems
                    .iter()
                    .find(|each| each["kind"] == "opening_context")
            })
            .cloned()
            .unwrap_or_default();
        let shown = cut["words"].as_str().unwrap_or_default();
        let given_in_part = shown.starts_with(
            "This call may not have been given all of the host's context for its session: the host sent 0 of its 1 parts and did not learn whether OpenAI took the next.",
        );
        let cut_by_the_end = shown
            == "This call ended while it was being given the host's context for its session, so it was not given all of it.";
        if cause == "deadline" {
            // The phone's own clock holds the call to the host's closing time, so that it may end the
            // call before the host's news of the send reaches it: the send is then cut short by the end.
            assert!(
                given_in_part || cut_by_the_end,
                "the unfinished context send is shown ({cause}): {ended}"
            );
        } else if cause == "provider_closure" {
            // The provider closed the session after the host's sender wrote its one append and
            // before the provider answered it: the host's end counts that append as unconfirmed, so
            // it reports 0 of 1 parts sent and one part unconfirmed.
            assert_eq!(
                shown,
                "This call may not have been given all of the host's context for its session: the host sent 0 of its 1 parts and did not learn whether OpenAI took the next.",
                "({cause}) {ended}"
            );
        } else {
            assert!(
                given_in_part,
                "the send the host stopped is shown with its last part unconfirmed ({cause}): {ended}"
            );
        }
        scene.stop_host().await;
    }
}

/// The unknown-start notice of a call on the host's key names the charge, and the call's end says
/// nothing of a voice service: it holds no call of this kind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_unknown_start_notice_of_an_own_key_call_names_the_charge_and_no_voice_service() {
    let mut scene = own_scene(Timings {
        start_within: Duration::from_millis(400),
        repeat_delays: [Duration::from_millis(50); 3],
        ..own_timings()
    })
    .await;
    let prepared = scene.prepared().await;
    // The host takes the start and its answer is lost on every connection: the start is unknown.
    scene.link.lose_the_answer_to(Some(HostMethod::VoiceStart));
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "the start's end is told: {answer:?}");
    let state = scene
        .state_where("the unknown start owed", |state| {
            state["owed"]
                .as_array()
                .is_some_and(|owed| owed.iter().any(|each| each["kind"] == "start_unknown"))
        })
        .await;
    assert_eq!(
        state["ended"]["broker"], "host_unknown",
        "the voice service is not what may hold the call: {state}"
    );
    let owed = state["owed"]
        .as_array()
        .and_then(|owed| owed.iter().find(|each| each["kind"] == "start_unknown"))
        .cloned()
        .unwrap_or_default();
    let words = owed["words"].as_str().unwrap_or_default();
    assert!(
        words.contains("the call runs on your OpenAI account and OpenAI may charge you"),
        "{owed}"
    );
    assert!(
        !words.contains("voice service"),
        "no voice service is named for an own-key call: {owed}"
    );
    scene.stop_host().await;
}

/// A start on the host's own key asks the host to keep it acceptable for at least 45 seconds: the
/// creation may take 30 and a hang-up 15 more, so an admission that lapsed before the provider
/// answered would leave a call nobody asked for. The case reads the time to live the start asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_own_key_start_asks_a_time_to_live_of_at_least_45_seconds() {
    let mut scene = own_scene(own_timings()).await;
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    let asked = scene
        .phone
        .companion
        .app
        .state::<Calls>()
        .start_ttls_asked();
    assert_eq!(asked.len(), 1, "one start was composed: {asked:?}");
    assert!(
        asked[0] >= 45_000,
        "the start asked to stay acceptable for {} ms",
        asked[0]
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A delegation the data channel delivers before the host's side channel has heard it is not lost:
/// the host is asked again, as a new question, and the delegation is judged once the host has heard
/// it. A phone that asked once would have the delegation refused as one the host did not confirm.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delegation_the_host_has_not_yet_heard_is_asked_about_again_within_its_wait() {
    let timings = Timings {
        host_beat: Some(Duration::from_secs(20)),
        delegation_wait: Duration::from_secs(10),
        ..delegating_timings()
    };
    let mut scene = own_scene(timings).await;
    scene
        .phone
        .companion
        .app
        .state::<Calls>()
        .accept_host_delegations(true);
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    scene.platform.show_progress_age(Some(10));
    speak(&scene, 0, "hello there");

    // The device's data channel delivers the delegation first, and the host has not heard it: the
    // first question is answered "not heard".
    let asked = scene.link.sent(HostMethod::VoiceControl);
    scene.platform.tell_provider(&delegation_event("d-0", 200));
    scene
        .link
        .until_the_host_answers(asked + 1, HostMethod::VoiceControl)
        .await;
    // The host's side channel hears it afterwards, and the second question is answered.
    scene
        .openai
        .clone()
        .expect("an own-key scene")
        .event(&provider_delegation("d-0", 200));
    let row = row_reaching(&scene, "d-0", "refused").await;
    assert_eq!(
        row["cause"], "first_fragment",
        "the delegation was judged as any is, not refused as one the host did not confirm: {row}"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/// A call on the host's own key whose spoken delegation the host's own side channel heard: the phone
/// asks the host whether it heard it, the host answers with the offset, the delegation is judged as
/// any is, and when this device would not hand it over the model is told by a note the host writes
/// for that delegation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_spoken_delegation_on_an_own_key_call_is_heard_by_the_host_and_a_refusal_is_noted_for_it()
{
    let mut scene = own_scene(delegating_timings()).await;
    scene
        .phone
        .companion
        .app
        .state::<Calls>()
        .accept_host_delegations(true);
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    scene.platform.show_progress_age(Some(10));

    // The first sentence of the call comes to nothing: the model delegates it, and it is refused
    // as the first of the call. The host's side channel hears the delegation first, as it does
    // from the provider, and the device's own data channel delivers it after.
    speak(&scene, 0, "hello there");
    let openai = scene.openai.clone().expect("an own-key scene");
    openai.event(&provider_delegation("d-0", 200));
    let heard = scene.phone.companion.app.state::<Calls>();
    tokio::time::timeout(WATCHDOG, async {
        while !heard.has_read_announcement("d-0", 200) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the phone reads the host's news of the delegation");
    scene.platform.tell_provider(&delegation_event("d-0", 200));

    let row = row_reaching(&scene, "d-0", "refused").await;
    assert_eq!(row["cause"], "first_fragment", "{row}");
    until_written(
        &scene,
        "session.commentary.append",
        |(content, delegation)| {
            content == VoiceNote::DelegationRefused.words() && delegation.as_deref() == Some("d-0")
        },
    )
    .await;
    assert_eq!(at_the_host(&scene), 0, "nothing was handed to the host");
    assert!(
        scene.link.sent(HostMethod::VoiceControl) >= 3,
        "the host was asked about the delegation and told its note"
    );
    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    scene.stop_host().await;
}

/* ---------------------------------------------------------------------------------------------- */
/* Spoken requests on a call the host controls                                                    */
/* ---------------------------------------------------------------------------------------------- */
//
// On a call on the host's own key the host writes the model's sentences. The phone hands a spoken
// request to the host as it does on a managed call, and tells the host which sentence the model is
// owed for it; the host writes that sentence, and for a performed request the summary from its own
// record. The cases below read what the host wrote to the provider's side channel, the host being
// the real one.

/// What a phone that manages a host on its own key may do, and what voice may ask: with `close`, a
/// session may be closed by a spoken request after a confirmation on the phone.
fn own_standing(close: bool) -> Standing {
    let mut rights = MANAGER.to_vec();
    let mut voice_actions = serde_json::Value::Null;
    if close {
        rights.push(ActionRight::SessionClose);
        voice_actions = json!([
            "navigate",
            "status",
            "brief",
            "compose_prompt",
            "close_session"
        ]);
    }
    Standing {
        rights,
        voice_actions,
        own_key: Some(OpenAi::new()),
    }
}

/// A scene over one real session whose calls run on the host's own key and hand spoken requests to
/// the host.
async fn own_acting_with(timings: Timings, standing: Standing) -> Scene {
    let scene = scene_replacing(
        timings,
        None,
        None,
        HttpDeadlines::default(),
        1,
        standing,
        |service| service,
    )
    .await;
    scene
        .phone
        .companion
        .app
        .state::<Calls>()
        .accept_host_delegations(true);
    scene
}

/// Starts the call on the host's own key, waits for its control, and has native code show the
/// recorder delivering.
async fn own_calling(scene: &Scene) {
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    scene.platform.show_progress_age(Some(10));
}

/// The delegation the model creates when the last of the words was said: the host's side channel
/// hears it first, as it does from the provider, and the device's data channel delivers it once the
/// phone has read the host's news of it.
async fn own_ask(scene: &Scene, id: &str, offset_ms: u64) {
    scene
        .openai
        .clone()
        .expect("an own-key scene")
        .event(&provider_delegation(id, offset_ms));
    until_announced(scene, id, offset_ms).await;
    scene
        .platform
        .tell_provider(&delegation_event(id, offset_ms));
}

/// A first sentence that comes to nothing, as [`chatter`] makes one on a managed call.
async fn own_chatter(scene: &Scene) {
    speak(scene, 0, "hello there");
    own_ask(scene, "d-0", 200).await;
    let row = row_reaching(scene, "d-0", "refused").await;
    assert_eq!(row["cause"], "first_fragment");
}

/// What the host wrote to the model for the delegation `id`, in the order it wrote it.
fn wrote_for(scene: &Scene, id: &str) -> Vec<String> {
    written_of(scene, "session.commentary.append")
        .into_iter()
        .filter(|(_, delegation)| delegation.as_deref() == Some(id))
        .map(|(content, _)| content)
        .collect()
}

/// Waits until the host has written a sentence for the delegation `id` that is not the one that says
/// the person is being asked, which comes first when a person is asked, and returns everything the
/// host wrote to the model for it. What the host wrote is for the case to assert on: the wait is for
/// an event that happens whatever the sentence of the delegation's end is.
async fn what_the_host_wrote_once_told(scene: &Scene, id: &str) -> Vec<String> {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let wrote = wrote_for(scene, id);
            if wrote
                .iter()
                .any(|words| words != VoiceNote::DelegationConfirmation.words())
            {
                return wrote;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the host wrote no sentence for the end of {id}: {:?}",
            wrote_for(scene, id)
        )
    })
}

/// A status asked for after a pause on a call on the host's own key is handed to the host as on a
/// managed call: the host reads the session, answers performed, and writes the model's sentence
/// for the delegation with its own summary after it. The phone writes nothing to the provider and
/// asks nothing of the voice service or the account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_status_asked_for_on_an_own_key_call_is_performed_by_the_host_and_told_with_its_summary()
{
    let mut scene = own_acting_with(delegating_timings(), own_standing(false)).await;
    own_calling(&scene).await;
    own_chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    own_ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "performed").await;

    assert_eq!(row["offset_ms"], end - 200);
    assert_eq!(at_the_host(&scene), 1, "the host was sent the one request");
    let performed = VoiceNote::DelegationPerformed.words();
    let wrote = what_the_host_wrote_once_told(&scene, "d-1").await;
    assert!(
        wrote.iter().any(|content| content.starts_with(performed)
            && !content[performed.len()..].trim().is_empty()),
        "the host did not write the performed sentence with its summary: {wrote:?}"
    );
    assert_eq!(wrote.len(), 1, "told once: {wrote:?}");
    assert!(!wrote[0].contains("Nothing was done"), "{wrote:?}");
    assert_eq!(
        what_reached_kalareach(&scene),
        (0, 0, 0),
        "the managed service and the account were asked for nothing"
    );
    hang_up(&scene);
    scene.stop_host().await;
}

/// A request the host refuses, on a call on the host's own key, is shown as the host's refusal, and
/// the host writes the sentence that says it refused it. The call is not tainted by it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_the_host_refuses_on_an_own_key_call_is_told_to_the_model_as_the_hosts_refusal() {
    let mut scene = own_acting_with(delegating_timings(), own_standing(false)).await;
    own_calling(&scene).await;
    own_chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status of session seven");
    own_ask(&scene, "d-1", end - 200).await;

    let row = row_reaching(&scene, "d-1", "host_refused").await;

    assert!(row["cause"].is_string(), "{row}");
    assert_eq!(at_the_host(&scene), 1);
    let wrote = what_the_host_wrote_once_told(&scene, "d-1").await;
    assert!(
        wrote
            .iter()
            .any(|words| words == VoiceNote::DelegationHostRefused.words()),
        "the host did not write the sentence of the delegation's end: {wrote:?}"
    );
    let wrote = wrote_for(&scene, "d-1");
    assert_eq!(
        wrote,
        [VoiceNote::DelegationHostRefused.words()],
        "told once, and not as done"
    );
    assert!(!kinds_of(&scene.state()).contains(&"spoken_requests".to_owned()));
    hang_up(&scene);
    scene.stop_host().await;
}

/// A scene over one real session whose calls run on the host's own key, whose phone may close
/// sessions and whose allowance lets voice ask for a close.
async fn own_closing(timings: Timings) -> Scene {
    own_acting_with(timings, own_standing(true)).await
}

/// A call on the host's own key over the session, past the first sentence that never acts, and the
/// close said.
async fn own_closing_asked(scene: &Scene, id: &str) {
    own_calling(scene).await;
    own_chatter(scene).await;
    let end = say_close(scene, 6_000).await;
    own_ask(scene, id, end - 200).await;
}

/// A close said aloud on a call on the host's own key is confirmed on the phone and closes the
/// session, and the host tells the model what the phone owed it: that a confirmation is being asked
/// for, then what the host did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_said_aloud_on_an_own_key_call_is_confirmed_on_the_phone_and_the_host_tells_the_model_each_step()
 {
    let mut scene = own_closing(delegating_timings()).await;
    own_closing_asked(&scene, "d-1").await;

    let row = row_reaching(&scene, "d-1", "performed").await;

    assert_eq!(row["delegation_id"], "d-1");
    scene.until_closed().await;
    assert_eq!(
        at_the_host(&scene),
        2,
        "the delegation, and the same delegation with the confirmation"
    );
    let actions = scene.link.sent_actions(HostMethod::VoiceDelegate);
    assert_eq!(actions[0], actions[1], "under one action: {actions:?}");
    let number = scene.display_number().await;
    let asked = scene.ceremony.asked();
    assert_eq!(asked.len(), 1, "the person was asked once: {asked:?}");
    assert!(
        asked[0].contains(&format!("session {number}")),
        "about the session: {asked:?}"
    );
    let performed = VoiceNote::DelegationPerformed.words();
    let wrote = what_the_host_wrote_once_told(&scene, "d-1").await;
    assert_eq!(
        wrote.first().map(String::as_str),
        Some(VoiceNote::DelegationConfirmation.words()),
        "first, that the person is being asked: {wrote:?}"
    );
    assert!(
        wrote
            .last()
            .is_some_and(|words| words.starts_with(performed)),
        "last, what the host did: {wrote:?}"
    );
    assert!(
        !wrote
            .iter()
            .any(|words| words == VoiceNote::NothingWasDone.words()),
        "{wrote:?}"
    );
    assert_eq!(what_reached_kalareach(&scene), (0, 0, 0));
    hang_up(&scene);
    scene.stop_host().await;
}

/// A person who does not confirm, or whose phone has no ceremony to run, signs nothing on a call on
/// the host's own key: the host was sent the delegation once and no signature, the session is open,
/// and the host writes the sentence for the reason. The same request said again, once the person does
/// confirm, closes the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_person_who_does_not_confirm_on_an_own_key_call_signs_nothing_and_the_host_tells_the_model_why()
 {
    use kr_client::pairing::owner::CeremonyOutcome;

    for (outcome, cause, note) in [
        (
            CeremonyOutcome::NotConfirmed,
            "not_confirmed",
            VoiceNote::DelegationNotConfirmed,
        ),
        (
            CeremonyOutcome::Unavailable,
            "no_ceremony",
            VoiceNote::DelegationNoCeremony,
        ),
    ] {
        let mut scene = own_closing(delegating_timings()).await;
        scene.ceremony.answer_with(outcome);
        own_closing_asked(&scene, "d-1").await;

        let row = row_reaching(&scene, "d-1", "cancelled").await;

        assert_eq!(row["cause"], cause, "{outcome:?}");
        let wrote = what_the_host_wrote_once_told(&scene, "d-1").await;
        assert!(
            wrote.iter().any(|words| words == note.words()),
            "the host did not write the sentence of the delegation's end: {wrote:?}"
        );
        assert_eq!(scene.ceremony.asked().len(), 1, "{outcome:?}");
        assert_eq!(at_the_host(&scene), 1, "no signature was sent: {outcome:?}");
        assert!(!scene.is_closed().await, "{outcome:?}");
        // The control: said again, once the person does confirm, the host closes the session.
        scene.ceremony.answer_with(CeremonyOutcome::Confirmed);
        let again = say_close(&scene, 12_000).await;
        own_ask(&scene, "d-2", again - 200).await;
        row_reaching(&scene, "d-2", "performed").await;
        scene.until_closed().await;
        assert_eq!(at_the_host(&scene), 3, "{outcome:?}");
        hang_up(&scene);
        scene.stop_host().await;
    }
}

/// A challenge that does not agree with the call is put to nobody on a call on the host's own key,
/// and a challenge the phone's own clock says has run out is not put to the person, and one that
/// runs out while the person is asked is not signed: the host writes the sentence for each and is
/// sent no signature.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_challenge_that_does_not_agree_or_ran_out_on_an_own_key_call_is_not_signed_and_the_host_tells_the_model_why()
 {
    const TEN_MINUTES_MS: u64 = 10 * 60 * 1000;

    // A challenge for another action than the one the phone made.
    let mut scene = own_closing(delegating_timings()).await;
    own_calling(&scene).await;
    own_chatter(&scene).await;
    scene.link.change_the_next_challenge(|result, _| {
        challenge_of(result).action_id = kr_protocol::ids::ActionId::new(an_id(0xa1));
    });
    let end = say_close(&scene, 6_000).await;
    own_ask(&scene, "d-1", end - 200).await;
    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "challenge_mismatch");
    let wrote = what_the_host_wrote_once_told(&scene, "d-1").await;
    assert!(
        wrote
            .iter()
            .any(|words| words == VoiceNote::DelegationChallengeMismatch.words()),
        "the host did not write the sentence of the delegation's end: {wrote:?}"
    );
    assert!(scene.ceremony.asked().is_empty(), "nobody was asked");
    assert_eq!(at_the_host(&scene), 1);
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;

    // A clock that says the challenge ran out before the person was asked.
    let mut scene = own_closing(delegating_timings()).await;
    scene
        .phone
        .companion
        .app
        .state::<Calls>()
        .run_the_confirmation_clock_ahead(TEN_MINUTES_MS);
    own_closing_asked(&scene, "d-1").await;
    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "confirmation_expired");
    let wrote = what_the_host_wrote_once_told(&scene, "d-1").await;
    assert!(
        wrote
            .iter()
            .any(|words| words == VoiceNote::DelegationConfirmationExpired.words()),
        "the host did not write the sentence of the delegation's end: {wrote:?}"
    );
    assert!(scene.ceremony.asked().is_empty(), "nobody was asked");
    assert_eq!(at_the_host(&scene), 1);
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;

    // A clock that runs it out while the person is asked.
    let mut scene = own_closing(delegating_timings()).await;
    own_calling(&scene).await;
    own_chatter(&scene).await;
    scene.ceremony.hold();
    let end = say_close(&scene, 6_000).await;
    own_ask(&scene, "d-1", end - 200).await;
    scene.ceremony.until_asked(1).await;
    scene
        .phone
        .companion
        .app
        .state::<Calls>()
        .run_the_confirmation_clock_ahead(TEN_MINUTES_MS);
    scene.ceremony.release();
    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "confirmation_expired");
    let wrote = what_the_host_wrote_once_told(&scene, "d-1").await;
    assert!(
        wrote
            .iter()
            .any(|words| words == VoiceNote::DelegationConfirmationExpired.words()),
        "the host did not write the sentence of the delegation's end: {wrote:?}"
    );
    assert_eq!(at_the_host(&scene), 1);
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/// A confirmation whose session the host does not name to the phone in time asks nobody, and more
/// said that belongs to the request while the person is asked drops the confirmation at once: on a
/// call on the host's own key the host writes the sentence for each, and no signature is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_not_named_or_more_said_on_an_own_key_call_stops_the_confirmation_and_the_host_tells_the_model_why()
 {
    // The session's number is not read in time.
    let timings = Timings {
        session_name_within: Duration::from_millis(100),
        ..delegating_timings()
    };
    let mut scene = own_closing(timings).await;
    own_calling(&scene).await;
    own_chatter(&scene).await;
    scene.link.hold_next_request(HostMethod::SessionRead);
    let end = say_close(&scene, 6_000).await;
    own_ask(&scene, "d-1", end - 200).await;
    scene.link.until_request_held().await;
    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "session_not_named", "{row}");
    let wrote = what_the_host_wrote_once_told(&scene, "d-1").await;
    assert!(
        wrote
            .iter()
            .any(|words| words == VoiceNote::DelegationSessionNotNamed.words()),
        "the host did not write the sentence of the delegation's end: {wrote:?}"
    );
    assert!(scene.ceremony.asked().is_empty(), "nobody was asked");
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!scene.is_closed().await);
    scene.link.release_request();
    hang_up(&scene);
    scene.stop_host().await;

    // More is said while the person is asked.
    let mut scene = own_closing(delegating_timings()).await;
    own_calling(&scene).await;
    own_chatter(&scene).await;
    scene.ceremony.hold();
    let end = say_close(&scene, 6_000).await;
    own_ask(&scene, "d-1", end).await;
    scene.ceremony.until_asked(1).await;
    scene
        .platform
        .tell_provider(&fragment(end, end + 200, " not"));
    let row = row_reaching(&scene, "d-1", "cancelled").await;
    assert_eq!(row["cause"], "late_fragment");
    let wrote = what_the_host_wrote_once_told(&scene, "d-1").await;
    assert!(
        wrote
            .iter()
            .any(|words| words == VoiceNote::DelegationLate.words()),
        "the host did not write the sentence of the delegation's end: {wrote:?}"
    );
    scene.ceremony.release();
    until_the_ceremony_is_handled(&scene, "d-1").await;
    assert_eq!(at_the_host(&scene), 1, "no signature was sent");
    assert!(!scene.is_closed().await);
    hang_up(&scene);
    scene.stop_host().await;
}

/* ---------------------------------------------------------------------------------------------- */
/* The frames of a managed call's control                                                          */
/* ---------------------------------------------------------------------------------------------- */
//
// The sentences the model is told come from one table, and a managed call's control writes each of
// them as a context request. Its frames are what they were when each sentence was written where it
// was made: the command, the delegation, the words, and nothing else.

/// What a call is told on attaching when this phone can ask the host, as the control wrote it
/// before the sentences were kept in one table.
const BASE_ACTIONS_AVAILABLE: &str = "The phone can ask the person's computer to read some things when the person says so clearly. What you are told about each such request is all that is known of it: do not say or imply that anything was done that you were not told was done.";

/// What the model is told of a request that came to nothing as the first thing said in the call.
const BASE_REFUSED: &str = "Nothing was done on the person's computer: what was said could not be used as a request. Say so, and ask the person to say it again.";

/// What the model is told before the summary of a performed request.
const BASE_PERFORMED: &str = "The person's computer read it. Say what it reports:";

/// A frame's command, delegation and content, and the names it carries.
fn frame_shape(frame: &serde_json::Value) -> (String, Option<String>, Option<String>, Vec<String>) {
    let mut names: Vec<String> = frame
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    (
        frame["command"].as_str().unwrap_or_default().to_owned(),
        frame["delegationId"].as_str().map(str::to_owned),
        frame["content"].as_str().map(str::to_owned),
        names,
    )
}

/// Has the host's next performed result say `summary`.
fn the_host_reports(scene: &Scene, summary: String) {
    scene
        .link
        .change_the_next_performed_result(move |result, _| {
            if let VoiceDelegationOutcome::Performed { summary: shown, .. } = &mut result.outcome {
                shown.clone_from(&summary);
            }
        });
}

/// The context frames the control route read from a managed call that said what each sentence says:
/// on attaching, for a first sentence that came to nothing and for a performed status, each with
/// the command, the delegation and the words the control wrote before the sentences were kept in
/// one table.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_managed_control_writes_each_sentence_as_the_frame_it_wrote_before_the_table() {
    let mut scene = delegating().await;
    the_host_reports(&scene, "session one is running".to_owned());
    calling(&scene).await;
    chatter(&scene).await;
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    row_reaching(&scene, "d-1", "performed").await;
    scene
        .stand_in
        .control()
        .until("the service read the frame for the delegation", |report| {
            report.frames.iter().any(|frame| frame.contains("d-1"))
        })
        .await;

    let names = ["command", "content", "delegationId", "id", "type"];
    let shapes: Vec<_> = frames_of(&scene)
        .iter()
        .filter(|frame| frame["type"] == "context" && frame["command"] != "thinking")
        .map(frame_shape)
        .collect();
    let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    let performed = format!("{BASE_PERFORMED} session one is running");
    assert_eq!(
        shapes,
        [
            (
                "instructions".to_owned(),
                None,
                Some(BASE_ACTIONS_AVAILABLE.to_owned()),
                names.clone()
            ),
            (
                "commentary".to_owned(),
                Some("d-0".to_owned()),
                Some(BASE_REFUSED.to_owned()),
                names.clone()
            ),
            (
                "commentary".to_owned(),
                Some("d-1".to_owned()),
                Some(performed),
                names
            ),
        ]
    );
    hang_up(&scene);
    scene.stop_host().await;
}

/// A sentence with its summary is at most 500 UTF-8 bytes on a managed control: one of exactly 500 is
/// written, and one of 501 is refused by this device before anything is written to the socket, and
/// the control goes on taking what follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_managed_sentence_over_500_bytes_is_refused_before_the_socket_and_the_control_goes_on() {
    let mut scene = delegating().await;
    calling(&scene).await;
    chatter(&scene).await;
    let room = 500 - BASE_PERFORMED.len() - 1;
    the_host_reports(&scene, "a".repeat(room));
    let end = speak(&scene, 6_000, "what is the status");
    ask(&scene, "d-1", end - 200).await;
    row_reaching(&scene, "d-1", "performed").await;
    let exactly = format!("{BASE_PERFORMED} {}", "a".repeat(room));
    assert_eq!(exactly.len(), 500);
    scene
        .stand_in
        .control()
        .until("the service read the 500 bytes", |report| {
            report.frames.iter().any(|frame| frame.contains(&exactly))
        })
        .await;

    the_host_reports(&scene, "b".repeat(room + 1));
    let again = speak(&scene, 12_000, "what is the status");
    ask(&scene, "d-2", again - 200).await;
    row_reaching(&scene, "d-2", "performed").await;
    // A request after it is written: the control was not ended by the refusal.
    the_host_reports(&scene, "session two is running".to_owned());
    let third = speak(&scene, 18_000, "what is the status");
    ask(&scene, "d-3", third - 200).await;
    row_reaching(&scene, "d-3", "performed").await;
    scene
        .stand_in
        .control()
        .until("the service read the next sentence", |report| {
            report
                .frames
                .iter()
                .any(|frame| frame.contains("session two is running"))
        })
        .await;

    let frames = frames_of(&scene);
    assert!(
        frames
            .iter()
            .all(|frame| !frame.to_string().contains(&"b".repeat(20))),
        "nothing of the 501 bytes was written: {frames:?}"
    );
    let for_d2 = frames
        .iter()
        .filter(|frame| frame["delegationId"] == "d-2")
        .count();
    assert_eq!(for_d2, 0, "no frame for the refused sentence: {frames:?}");
    assert!(
        told_of(&scene, "d-2").is_empty(),
        "the service was told nothing for it"
    );
    hang_up(&scene);
    scene.stop_host().await;
}

/// The host's deadline reached before this phone's own timer for it: the host's sweep runs at a time
/// past the call's closing time, while the phone's timer has most of the call's length still to run.
/// The host's news of the deadline closes the media, and the end shown is the host's own, with
/// nothing owed to the host and nothing left to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hosts_news_of_its_deadline_ends_an_own_key_call_before_the_phones_own_timer() {
    let mut scene = own_scene(own_timings()).await;
    let prepared = scene.prepared().await;
    let mut request = scene.own_start_request(&prepared);
    request["params"]["duration_seconds"] = json!(100);
    let answer = scene.call("voice_start", request);
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
    assert_eq!(scene.platform.count("stop"), 0, "the call is running");

    // The host reads its clock as one second past the closing time, which is less than the host
    // waits for a phone that is absent: the call is over by its deadline and by nothing else.
    let voice = scene.host().controller().voice();
    voice.tick(now_ms() + 101_000).await;

    let ended = scene
        .state_where("the end the host's news brings", |state| {
            state["ended"]["cause"] == "deadline"
        })
        .await;
    assert_eq!(
        ended["ended"]["words"], "The call reached its time limit.",
        "{ended}"
    );
    assert_eq!(
        ended["ended"]["host"]["kind"], "not_held",
        "the host ended the call: {ended}"
    );
    assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
    assert!(
        scene.platform.count("stop") >= 1,
        "the host's news closes the media: {ended}"
    );
    let kinds = owed_kinds_of(&ended);
    assert!(
        !kinds.contains(&"host_close".to_owned())
            && !kinds.contains(&"revocation".to_owned())
            && !kinds.contains(&"service_close".to_owned()),
        "nothing is owed or left to the host: {kinds:?}"
    );
    scene.stop_host().await;
}

/// What native code's own end of a call says: it came from the notification, the system or the
/// call's time limit.
const NATIVE_ENDED_WORDS: &str =
    "The call ended on this device: from its notification, by the system, or at its time limit.";

/// Starts a call on the host's own key and waits until the phone's control of it is attached.
async fn start_own_call(scene: &Scene) {
    let prepared = scene.prepared().await;
    let answer = scene.call("voice_start", scene.own_start_request(&prepared));
    assert!(answer.is_ok(), "an own-key call starts: {answer:?}");
    scene
        .state_where("an attached control", |state| {
            state["control"] == "connected"
        })
        .await;
}

/// The words of the notice of a call left to the host that an end carries, if it carries one.
fn left_to_host_notice(ended: &serde_json::Value) -> Option<serde_json::Value> {
    ended["owed"]
        .as_array()
        .and_then(|owed| owed.iter().find(|each| each["kind"] == "host_close"))
        .map(|each| each["words"].clone())
}

/// The host loses its connection to OpenAI and cannot restore it, and its own hang-up is lost: its
/// call ends with the provider's close unconfirmed.
fn lose_the_provider(openai: &OpenAi) {
    for _ in 0..2 {
        openai.script_hangup(kr_client::services::own_voice::stand_in::HangupScript::Lost);
    }
    for _ in 0..200 {
        openai.fail_attach(kr_client::services::own_voice::AttachFault::Unavailable);
    }
    openai.drop_socket();
}

/// The host's sweep, run at once in place of at its tick, until its call is out of its list.
async fn sweep_the_hosts_call(scene: &Scene) {
    let voice = scene.host().controller().voice();
    tokio::time::timeout(WATCHDOG, async {
        while voice.coordinator().live_sessions() != 0 {
            voice.tick(now_ms()).await;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host's sweep took the call out of its list");
}

/// The provider tells the host that it closed the call, so the host's own close is confirmed.
fn the_provider_closes_the_call(openai: &OpenAi) {
    openai.event(&json!({
        "type": "session.closed", "event_id": "e-1", "reason": "expired",
        "session": { "id": "live_1", "model": "gpt-live-1", "status": "active", "expires_at": 1 },
        "usage": { "seconds": 3 },
    }));
}

/// Waits until the phone's heartbeat has read the end of the host's call and stopped: the requests
/// of its control to the host stop growing.
async fn until_the_heartbeats_stop(scene: &Scene) {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let before = scene.link.sent(HostMethod::VoiceControl);
            tokio::time::sleep(Duration::from_millis(400)).await;
            if scene.link.sent(HostMethod::VoiceControl) == before {
                return;
            }
        }
    })
    .await
    .expect("the phone's heartbeat read the end of the host's call");
}

/// The close that the host tells while this phone's stop waits is read from the news the phone's
/// control held, whichever word it holds, when the host then refuses the stop: a call the host
/// said OpenAI closed is closed by the host, and one it could not confirm is left to it, in the
/// host's words.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_close_the_host_tells_while_the_phones_stop_waits_is_read_when_the_stop_is_refused() {
    for confirmed in [true, false] {
        let timings = own_timings();
        let mut scene = own_scene(timings).await;
        let openai = scene.openai.clone().expect("an own-key scene");
        start_own_call(&scene).await;

        // Native code ends the call, whose cause says nothing of the host's close, and the stop
        // to the host waits.
        scene.link.hold_next_request(HostMethod::VoiceStop);
        scene.platform.tell(CallEvent::Ended);
        scene.link.until_request_held().await;
        // The host's call ends meanwhile, and the phone's heartbeat reads its end.
        if confirmed {
            the_provider_closes_the_call(&openai);
        } else {
            lose_the_provider(&openai);
            sweep_the_hosts_call(&scene).await;
        }
        // The stop is released after the phone has read an answer to its newest heartbeat that
        // tells the host's call is over and no further request of the control went out in the
        // 400 ms that follow: a heartbeat that goes out after the answer clears the count, and a
        // wait that has returned does not begin again by itself, so the loop looks again. It ends
        // too when the case's own bound ends it: twice the miss bound, since an answer that comes
        // later than the miss bound is not read by the phone's loop. The case then fails at its
        // assertions on the ended words if the phone was not told. The wait for the heartbeats to
        // stop that follows covers the hand-over of the answer inside the process by time and not
        // by a signal.
        let _ = tokio::time::timeout(timings.host_miss * 2, async {
            loop {
                if scene.link.until_the_call_is_told_over().await.is_err() {
                    return;
                }
                let sent = scene.link.sent(HostMethod::VoiceControl);
                if !scene.link.the_call_is_told_over() {
                    continue;
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
                if scene.link.sent(HostMethod::VoiceControl) == sent {
                    return;
                }
            }
        })
        .await;
        until_the_heartbeats_stop(&scene).await;
        scene.link.refuse_request(Some((
            HostMethod::VoiceStop,
            kr_protocol::error::ProtocolError::new(
                kr_protocol::error::ErrorCode::PermissionDenied,
                "The host did not look at the call.",
            ),
        )));
        scene.link.release_request();

        let ended = scene
            .state_where("the end native code brought", |state| {
                state["ended"]["cause"] == "native_ended"
            })
            .await;
        if confirmed {
            assert_eq!(ended["ended"]["words"], NATIVE_ENDED_WORDS, "{ended}");
            assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
            assert_eq!(left_to_host_notice(&ended), None, "{ended}");
        } else {
            assert_eq!(
                ended["ended"]["words"],
                format!("{NATIVE_ENDED_WORDS} {HOST_UNCONFIRMED_WORDS}"),
                "{ended}"
            );
            assert_eq!(ended["ended"]["broker"], "left_to_host", "{ended}");
            assert_eq!(
                left_to_host_notice(&ended),
                Some(json!(HOST_UNCONFIRMED_WORDS)),
                "{ended}"
            );
        }
        scene.stop_host().await;
    }
}

/// A stop whose answer confirms nothing while the host is still closing the call is followed by
/// the host's final status: the call the host then says OpenAI closed is closed by the host, and
/// the person is told only that they ended it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_revokes_the_grant_while_the_host_still_closes_the_call_finds_the_close_confirmed()
 {
    let mut scene = own_scene(own_timings()).await;
    let openai = scene.openai.clone().expect("an own-key scene");
    // OpenAI does not confirm the close on the side channel, and the host's hang-up is held: the
    // host answers the stop with the grant revoked and nothing confirmed, and closes the call
    // when the hang-up goes.
    openai.answer_close(false);
    let release = Arc::new(tokio::sync::Notify::new());
    openai.script_hangup(
        kr_client::services::own_voice::stand_in::HangupScript::Held(
            Arc::clone(&release),
            Box::new(
                kr_client::services::own_voice::stand_in::HangupScript::Answer(
                    200,
                    Some(Vec::new()),
                ),
            ),
        ),
    );
    start_own_call(&scene).await;
    let link = Arc::clone(&scene.link);
    let letting_go = tokio::spawn(async move {
        link.until_the_host_answers(1, HostMethod::VoiceStop).await;
        release.notify_one();
    });

    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let ended = scene
        .state_where("the end the person asked for", |state| {
            state["ended"]["cause"] == "requested"
        })
        .await;
    letting_go.await.expect("the hang-up was let go");
    assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
    assert_eq!(
        ended["ended"]["host"]["broker_notified"], false,
        "the stop's own answer confirmed nothing: {ended}"
    );
    assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
    assert_eq!(ended["ended"]["words"], "You ended the call.", "{ended}");
    assert_eq!(left_to_host_notice(&ended), None, "{ended}");
    scene.stop_host().await;
}

/// The look for the final status ends at the bound the device keeps for it: a host that still
/// closes the call then is not asked any more, and the call is left to the host in its own words,
/// though the host closes it a moment later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_is_still_closing_the_call_at_the_bound_of_the_look_leaves_it_to_the_host() {
    let timings = Timings {
        final_status_beat: Duration::from_millis(100),
        final_status_within: Duration::from_secs(1),
        ..own_timings()
    };
    let mut scene = own_scene(timings).await;
    let openai = scene.openai.clone().expect("an own-key scene");
    openai.answer_close(false);
    let release = Arc::new(tokio::sync::Notify::new());
    openai.script_hangup(
        kr_client::services::own_voice::stand_in::HangupScript::Held(
            Arc::clone(&release),
            Box::new(
                kr_client::services::own_voice::stand_in::HangupScript::Answer(
                    200,
                    Some(Vec::new()),
                ),
            ),
        ),
    );
    start_own_call(&scene).await;
    // The hang-up goes a few seconds after the host has answered the stop, and so after the look's
    // bound of one second.
    let link = Arc::clone(&scene.link);
    let late = tokio::spawn(async move {
        link.until_the_host_answers(1, HostMethod::VoiceStop).await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        release.notify_one();
    });

    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let ended = scene
        .state_where("the end the person asked for", |state| {
            state["ended"]["cause"] == "requested"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
    assert_eq!(ended["ended"]["broker"], "left_to_host", "{ended}");
    assert_eq!(
        ended["ended"]["words"],
        format!("You ended the call. {HOST_UNCONFIRMED_WORDS}"),
        "{ended}"
    );
    assert_eq!(
        left_to_host_notice(&ended),
        Some(json!(HOST_UNCONFIRMED_WORDS)),
        "{ended}"
    );
    late.await.expect("the hang-up was let go");
    scene.stop_host().await;
}

/// What a person is told when the phone could not find the call at the host and the host has since
/// said that OpenAI closed it.
const HOST_FOUND_CLOSED_WORDS: &str = "This phone could not find the call at the host, so the call ended on this phone. The host has since said that OpenAI closed the call.";

/// A call the host ended and told the close of is closed by the host, though the answer to the
/// phone's stop is lost: the word the host's news told stands, and the person is told only the
/// cause.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_the_host_ended_and_told_the_close_of_is_closed_by_the_host_though_its_stop_is_not_answered()
 {
    let mut scene = own_scene(own_timings()).await;
    let openai = scene.openai.clone().expect("an own-key scene");
    start_own_call(&scene).await;
    scene.link.lose_the_answer_to(Some(HostMethod::VoiceStop));
    the_provider_closes_the_call(&openai);

    let ended = scene
        .state_where("the end the host's news brings", |state| {
            state["ended"]["cause"] == "provider_closed"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "not_told", "{ended}");
    assert_eq!(
        ended["ended"]["words"], "OpenAI closed the call.",
        "{ended}"
    );
    assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
    assert_eq!(left_to_host_notice(&ended), None, "{ended}");
    scene.stop_host().await;
}

/// A stop sent after the connection the call began on has dropped, and the look for the final
/// status that follows it, go over the connection that replaces it: the host's call, closed by
/// OpenAI and swept before the stop, is found closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_after_the_connection_dropped_and_the_look_for_the_close_use_the_connection_that_replaced_it()
 {
    let timings = Timings {
        final_status_beat: Duration::from_millis(100),
        final_status_within: Duration::from_secs(3),
        ..own_timings()
    };
    let mut scene = own_scene(timings).await;
    let openai = scene.openai.clone().expect("an own-key scene");
    start_own_call(&scene).await;
    scene.link.end_live_connections();
    the_provider_closes_the_call(&openai);
    sweep_the_hosts_call(&scene).await;

    let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
    let ended = scene
        .state_where("the end the person asked for", |state| {
            state["ended"]["cause"] == "requested"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "not_held", "{ended}");
    assert_eq!(ended["ended"]["words"], "You ended the call.", "{ended}");
    assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
    assert_eq!(left_to_host_notice(&ended), None, "{ended}");
    scene.stop_host().await;
}

/// An owner that fails after the host revoked the grant: the end it records. `closes` says whether
/// the host closes the call within the look's bound.
async fn an_owner_fails_after_the_host_revoked_the_grant(closes: bool) -> serde_json::Value {
    let timings = Timings {
        final_status_beat: Duration::from_millis(100),
        final_status_within: Duration::from_secs(1),
        ..own_timings()
    };
    let mut scene = own_scene(timings).await;
    let openai = scene.openai.clone().expect("an own-key scene");
    // The host's hang-up is held, so its answer to the stop confirms nothing.
    openai.answer_close(false);
    let release = Arc::new(tokio::sync::Notify::new());
    openai.script_hangup(
        kr_client::services::own_voice::stand_in::HangupScript::Held(
            Arc::clone(&release),
            Box::new(
                kr_client::services::own_voice::stand_in::HangupScript::Answer(
                    200,
                    Some(Vec::new()),
                ),
            ),
        ),
    );
    let prepared = scene.prepared().await;
    let reach = failing_reach(&scene, FailsAt::Pairing, 0);
    let calls = scene.phone.companion.app.state::<Calls>();
    let started = calls
        .start(
            own_request_of(&scene, &prepared),
            Arc::clone(&reach) as Arc<dyn companion_tauri::voice::HostReach>,
            Arc::clone(&scene.tokens),
        )
        .await;
    assert!(
        matches!(started, Ok(companion_tauri::voice::Started::Result(_))),
        "an own-key call starts"
    );
    scene
        .state_where("a running call", |state| state["running"] == true)
        .await;
    // The hang-up goes when the host has answered the stop, or only after the look's bound.
    let link = Arc::clone(&scene.link);
    let letting_go = tokio::spawn(async move {
        link.until_the_host_answers(1, HostMethod::VoiceStop).await;
        if !closes {
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
        release.notify_one();
    });
    reach.told.store(1, Ordering::SeqCst);

    let ended = scene
        .state_where("the owner's failure", |state| {
            state["ended"]["cause"] == "owner_failed" && state["setting_up"] == false
        })
        .await;
    letting_go.await.expect("the hang-up was let go");
    scene.stop_host().await;
    ended
}

/// An owner that fails after the host revoked the grant asks the host for the final status of the
/// call: a call the host then closes is closed by the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_that_fails_after_the_host_revoked_the_grant_finds_the_close_the_host_then_confirms()
 {
    let ended = an_owner_fails_after_the_host_revoked_the_grant(true).await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
    assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
    assert_eq!(left_to_host_notice(&ended), None, "{ended}");
}

/// A call the host has not closed within the look's bound is left to the host by the failed owner,
/// in the host's words and with the notice kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_that_fails_after_the_host_revoked_the_grant_leaves_the_call_to_the_host_that_does_not_close_it_in_time()
 {
    let ended = an_owner_fails_after_the_host_revoked_the_grant(false).await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
    assert_eq!(ended["ended"]["broker"], "left_to_host", "{ended}");
    assert_eq!(ended["ended"]["words"], HOST_UNCONFIRMED_WORDS, "{ended}");
    assert_eq!(
        left_to_host_notice(&ended),
        Some(json!(HOST_UNCONFIRMED_WORDS)),
        "{ended}"
    );
}

/// A host that does not know the call for one heartbeat but still holds it ends the phone's control
/// of the call; the phone's stop then reaches the call and the host confirms it closed: the call is
/// closed by the host, and the person is told that the phone could not find it and the host has
/// since said that OpenAI closed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_did_not_know_the_call_for_one_heartbeat_and_then_confirms_the_stop_is_found_to_have_closed_it()
 {
    let mut scene = own_scene(own_timings()).await;
    start_own_call(&scene).await;
    scene.link.answer_the_next_control_as_unknown_call();

    let ended = scene
        .state_where("the end the lost call brings", |state| {
            state["ended"]["cause"] == "host_lost_call"
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "revoked", "{ended}");
    assert_eq!(
        ended["ended"]["host"]["broker_notified"], true,
        "the host's own answer to the stop confirmed the close: {ended}"
    );
    assert_eq!(ended["ended"]["words"], HOST_FOUND_CLOSED_WORDS, "{ended}");
    assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
    assert_eq!(left_to_host_notice(&ended), None, "{ended}");
    scene.stop_host().await;
}

/// A call given up while native code has not yet accepted it, after the host closed and swept it,
/// is ended through the owner: the stop finds no call at the host, the look for the final status
/// finds the close, and the person is told by its word.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_given_up_in_its_setup_looks_for_the_close_of_the_call_the_host_swept() {
    for confirmed in [true, false] {
        let mut scene = own_scene(own_timings()).await;
        let openai = scene.openai.clone().expect("an own-key scene");
        scene.platform.hold("accept");
        let _holding = scene.platform.release_when_done("accept");
        let prepared = scene.prepared().await;
        let starting = scene
            .phone
            .companion
            .start_call("voice_start", scene.own_start_request(&prepared));
        tokio::time::timeout(WATCHDOG, async {
            while scene.platform.count("accept") == 0 {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("native code was asked to accept the call");
        // The host closes the call, and sweeps it, before the call is up.
        if confirmed {
            the_provider_closes_the_call(&openai);
        } else {
            lose_the_provider(&openai);
        }
        sweep_the_hosts_call(&scene).await;

        let _ = scene.call("voice_stop", json!({ "voiceSessionId": null }));
        scene.platform.release("accept");
        let _ = starting.await;
        let ended = scene
            .state_where("the end of the call given up", |state| {
                state["setting_up"] == false && !state["ended"].is_null()
            })
            .await;
        assert_eq!(ended["ended"]["cause"], "requested", "{ended}");
        assert_eq!(ended["ended"]["host"]["kind"], "not_held", "{ended}");
        if confirmed {
            assert_eq!(ended["ended"]["words"], "You ended the call.", "{ended}");
            assert_eq!(ended["ended"]["broker"], "closed_by_host", "{ended}");
            assert_eq!(left_to_host_notice(&ended), None, "{ended}");
        } else {
            assert_eq!(
                ended["ended"]["words"],
                format!("You ended the call. {HOST_UNCONFIRMED_WORDS}"),
                "{ended}"
            );
            assert_eq!(ended["ended"]["broker"], "left_to_host", "{ended}");
            assert_eq!(
                left_to_host_notice(&ended),
                Some(json!(HOST_UNCONFIRMED_WORDS)),
                "{ended}"
            );
        }
        scene.stop_host().await;
    }
}

/// A host the person forgets while a call on its key runs is not asked to stop the call: the call
/// ends on this phone, all the phone can say is the host's own rule, and the notice of it is kept
/// with the revocation the host is owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forgetting_the_host_of_an_own_key_call_leaves_the_call_to_the_hosts_own_rule_and_keeps_the_notice()
 {
    let timings = Timings {
        host_within: Duration::from_secs(3),
        ..own_timings()
    };
    let mut scene = own_scene(timings).await;
    start_own_call(&scene).await;
    let reference = scene
        .call("pairing_view", json!({}))
        .expect("the pairing screen")["hosts"][0]["reference"]
        .clone();
    scene.stop_host().await;
    scene
        .state_where("a host that is lost", |state| state["host"] == "lost")
        .await;
    scene
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the host is forgotten");

    let ended = scene
        .state_where("the end", |state| {
            state["ended"]["cause"] == "host_forgotten" && state["setting_up"] == false
        })
        .await;
    assert_eq!(ended["ended"]["host"]["kind"], "not_told", "{ended}");
    assert_eq!(ended["ended"]["broker"], "left_to_host", "{ended}");
    assert_eq!(
        ended["ended"]["words"],
        format!(
            "This device no longer holds the pairing with the host the call belongs to, so the call was ended. {LEFT_TO_HOST_WORDS}"
        ),
        "{ended}"
    );
    assert_eq!(
        left_to_host_notice(&ended),
        Some(json!(LEFT_TO_HOST_WORDS)),
        "{ended}"
    );
    assert_eq!(ended["owed"][0]["kind"], "revocation", "{ended}");
}
