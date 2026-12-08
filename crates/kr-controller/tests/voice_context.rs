//! The default context of a voice call, whole: what the daemon holds of a session and what the
//! session's worker holds of it, under one selection.
//!
//! The daemon is the real one, on a real worker it adopted (`net_support::worker`), and a voice
//! module over the same stores as `voice.rs` builds, with a provider that makes no network call.
//! The device's `voice.context` frame is the one the daemon's dispatch hands the voice module, so
//! what is read here is what a paired phone is answered. No case here starts a live call, and
//! none proves that a model receives the answer: that is the phone's half
//! (`apps/companion/src-tauri/tests/voice_call.rs`).
//!
//! No case waits on a time. The moments an entry is stamped with are chosen against the moment the
//! session was created, which the grant's history bound is also set at.

#![cfg(unix)]

mod net_support;
mod voice_provider;

use std::sync::Arc;

use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Request};
use kr_protocol::ids::{ApplicationInstanceId, DeviceId, RequestId, SessionId, VoiceSessionId};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::U64;
use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs};
use kr_protocol::voice::{
    FragmentText, TranscriptFragment, VoiceContextClass, VoiceContextParams, VoiceContextResult,
    VoiceDelegateParams, VoiceDelegationId, VoiceDelegationOutcome, VoiceGrantParams,
    VoicePrepareParams, VoiceStartOutcome, VoiceStartParams,
};
use net_support::worker::{Adopted, Upstream};
use voice_provider::OfflineProvider;

/// How long a case waits for the daemon or a worker to reach a state it reads.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(60);

/// What the cap is stated against: the reason the selection reports.
const OVER_CAP: &str = "beyond the 8,000-token context cap";

/// A daemon with one session, a paired device that may be told about it, and a call that device
/// started over it.
struct World {
    voice: Arc<kr_controller::voice::VoiceModule>,
    device_id: DeviceId,
    voice_session_id: VoiceSessionId,
    session_id: SessionId,
    /// The moment the session was created, which the device's history bound is set at: what the
    /// daemon holds of the session is produced then, and an entry stamped earlier is outside it.
    started_ms: u64,
    // Declared last: the directory is removed after every field above has let go of its files.
    adopted: Adopted,
}

impl World {
    async fn start() -> Self {
        Self::start_over(Adopted::start(1).await).await
    }

    async fn start_over(adopted: Adopted) -> Self {
        let controller = Arc::clone(adopted.host.controller());
        let session_id = adopted.workers[0].session_id;
        let environment_id = adopted.environment_id();
        let started_ms = {
            let read: kr_protocol::session::SessionReadResult = adopted
                .host
                .client()
                .await
                .request(
                    Method::SessionRead,
                    &kr_protocol::session::SessionReadParams { session_id },
                )
                .await
                .expect("the call reaches the daemon")
                .expect("the session reads")
                .to_typed()
                .expect("decodes");
            read.session.created_at_ms.get()
        };

        // A device paired with the right to view, whose history begins when the session did.
        let device = net_support::Device::create().await;
        let mut ordinary = net_support::proposal(&[ActionRight::SessionView]);
        ordinary.history.lower_bound_ms = Nullable::some(TimestampMs::new(started_ms));
        let device_id = net_support::pair_with(&adopted.host, &device, &adopted.owner, ordinary)
            .await
            .device_id;

        let voice = Arc::new(kr_controller::voice::VoiceModule::new(
            Arc::new(kr_controller::voice::ControllerFacts::new(Arc::downgrade(
                &controller,
            ))),
            Arc::new(kr_controller::voice::GrantAuthority::new(
                Arc::clone(controller.sharing()),
                Arc::clone(controller.devices()),
                controller.sharing().host_device_id(),
                Arc::downgrade(&controller),
            )),
            Arc::new(kr_controller::voice::ControllerDispatch::new(
                Arc::downgrade(&controller),
            )),
            Some(Arc::new(OfflineProvider::default())),
            controller.sharing().host_device_id(),
            environment_id,
            "https://reach.example".to_owned(),
        ));
        let revision = controller.policy().authority_revision();
        voice
            .coordinator()
            .grant(
                &VoiceGrantParams {
                    device_id,
                    session_ids: [session_id].into_iter().collect(),
                    actions: Nullable(None),
                },
                revision,
                kr_ipc::now_ms().get(),
                &kr_voice::Unbounded,
            )
            .await
            .expect("a standing voice grant");
        let prepared = voice
            .coordinator()
            .prepare(
                device_id,
                &VoicePrepareParams {
                    session_ids: [session_id].into_iter().collect(),
                    selected: CanonicalSet::from_iter([]),
                },
            )
            .await
            .expect("a preparation")
            .prepared;
        let started = voice
            .coordinator()
            .start(
                device_id,
                kr_protocol::ids::ActionId::new(kr_protocol::scalars::Uuid::from_bytes([9; 16])),
                &VoiceStartParams {
                    session_ids: [session_id].into_iter().collect(),
                    offer_sdp: "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n".to_owned(),
                    duration_seconds: 600,
                    reasoning_budget_minor: Nullable::null(),
                    prepared,
                    expected_rate_version: Nullable::some("2026-09".to_owned()),
                },
                revision,
                kr_ipc::now_ms().get(),
                &kr_voice::Unbounded,
            )
            .await
            .expect("a call");
        let VoiceStartOutcome::Started { session } = started.outcome else {
            panic!("the call runs");
        };
        Self {
            adopted,
            voice,
            device_id,
            voice_session_id: session.voice_session_id,
            session_id,
            started_ms,
        }
    }

    fn worker(&self) -> &net_support::worker::Worker {
        &self.adopted.workers[0]
    }

    /// Registers an agent on the session's worker and returns its instance.
    fn agent(&self) -> ApplicationInstanceId {
        self.worker().register_agent(Arc::new(Upstream::default()))
    }

    /// What the agent `instance` was observed to say, stamped at `at`.
    fn said(&self, instance: ApplicationInstanceId, text: &str, at: u64) {
        self.worker()
            .service
            .broker()
            .observe(
                instance,
                kr_worker::broker::HistoryKind::Notification,
                text,
                TimestampMs::new(at),
            )
            .expect("the agent has said something");
    }

    /// What `voice.context` answered, as the device that asked reads it.
    async fn context_of(&self, selected: &[VoiceContextClass]) -> Outcome {
        let request = Request {
            request_id: RequestId::new(1),
            method: Method::VoiceContext.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&VoiceContextParams {
                voice_session_id: self.voice_session_id,
                session_id: self.session_id,
                selected: selected.iter().copied().collect(),
                delegation_id: Nullable::null(),
            })
            .expect("encodes"),
        };
        let ControlFrame::Response(response) =
            self.voice.read_frame(self.device_id, &request).await
        else {
            panic!("a read is answered with a response");
        };
        response.outcome
    }

    async fn context(&self) -> VoiceContextResult {
        self.context_selecting(&[]).await
    }

    async fn context_selecting(&self, selected: &[VoiceContextClass]) -> VoiceContextResult {
        let Outcome::Ok(value) = self.context_of(selected).await else {
            panic!("the read was refused");
        };
        value.to_typed().expect("decodes")
    }

    /// Cancels `question` from the answering surface, so that it is no longer pending.
    fn cancel(&self, question: &kr_protocol::question::Question) {
        self.worker()
            .service
            .questions()
            .cancel(
                &kr_protocol::question::QuestionCancelParams {
                    session_id: self.session_id,
                    question_id: question.question_id,
                    expected_revision: question.revision,
                },
                kr_worker::questions::Now {
                    utc_ms: kr_ipc::now_ms(),
                    boot_ms: kr_ipc::clock::boot_elapsed_ms(),
                },
            )
            .expect("the question is cancelled");
    }

    /// Has the upstream withdraw the approval `resource_id`, so that it is no longer pending. The
    /// worker's broker keeps a settled resource while its connection is open, so the snapshot the
    /// daemon reads still lists this one.
    fn withdraw(&self, resource_id: kr_protocol::ids::PendingResourceId) {
        let broker = self.worker().service.broker();
        let resource = broker
            .pending(resource_id)
            .expect("the broker holds the approval");
        broker
            .upstream_resolved(&resource.request, kr_ipc::now_ms())
            .expect("the upstream withdraws its own request");
    }

    /// Pins `name` on the session, as the person at this machine does.
    async fn pin(&self, name: &str) {
        self.adopted
            .host
            .client()
            .await
            .mutate(
                Method::SessionRename,
                kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
                self.worker().target(self.adopted.environment_id()),
                &kr_protocol::describe::SessionRenameParams {
                    session_id: self.session_id,
                    title: Nullable::some(name.to_owned()),
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the session is renamed");
    }

    /// What the host says to a device that asks for the session's status: the summary of the
    /// receipt of the read it performs.
    async fn status_receipt(&self) -> String {
        let answered = self
            .voice
            .coordinator()
            .delegate(
                self.device_id,
                kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
                &VoiceDelegateParams {
                    voice_session_id: self.voice_session_id,
                    delegation_id: VoiceDelegationId::new("item_status").expect("an identifier"),
                    offset_ms: U64::new(0),
                    fragments: vec![TranscriptFragment {
                        start_ms: U64::new(0),
                        end_ms: U64::new(0),
                        text: FragmentText::new("What's the status?").expect("a fragment"),
                    }],
                    confirmation: Nullable::null(),
                },
                kr_ipc::now_ms().get(),
                &(Arc::new(kr_voice::Unbounded) as Arc<dyn kr_voice::Admission>),
            )
            .await
            .expect("the words are read as the status of the session");
        let VoiceDelegationOutcome::Performed { summary, .. } = answered.outcome else {
            panic!("the host performs the read: {:?}", answered.outcome);
        };
        summary
    }

    /// Waits until the session's retained terminal output holds `marker`, read at the worker.
    async fn until_the_output_holds(&self, marker: &str) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let page: kr_protocol::recovery::HistoryPageResult = self
                .worker()
                .client()
                .await
                .request(
                    Method::HistoryPage,
                    &kr_protocol::recovery::HistoryPageParams {
                        session_id: self.session_id,
                        from_cursor: U64::new(0),
                        max_bytes: U64::new(65_536),
                    },
                )
                .await
                .expect("the call reaches the worker")
                .expect("the output is paged")
                .to_typed()
                .expect("decodes");
            if String::from_utf8_lossy(page.bytes.as_slice()).contains(marker) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the output never held {marker}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// When privacy mode last took effect, on the host's clock, as the record stores it with the
    /// generation it took effect at.
    fn privacy_took_effect_at(&self) -> u64 {
        let record = rusqlite::Connection::open(self.adopted.host.privacy_database())
            .expect("the privacy record");
        let moment: i64 = record
            .query_row(
                "SELECT effective_at_ms FROM privacy_record WHERE id = 0",
                [],
                |row| row.get(0),
            )
            .expect("the record holds the moment the change took effect");
        u64::try_from(moment).expect("a moment")
    }

    /// Leaves the record as a build that did not store when a change took effect left it, which
    /// a record migrated from that build still is until it changes.
    fn forget_when_privacy_took_effect(&self) {
        rusqlite::Connection::open(self.adopted.host.privacy_database())
            .expect("the privacy record")
            .execute_batch(
                "UPDATE privacy_record SET effective_at_ms = NULL, effective_generation = NULL",
            )
            .expect("the record has no evidence");
    }

    /// When privacy mode last changed, on the host's clock.
    async fn privacy_changed_at(&self) -> u64 {
        let report: kr_protocol::privacy::PrivacyReport = self
            .adopted
            .host
            .client()
            .await
            .request(
                Method::PrivacyStatus,
                &kr_protocol::privacy::PrivacyStatusParams {},
            )
            .await
            .expect("the call reaches the daemon")
            .expect("privacy mode's report")
            .to_typed()
            .expect("decodes");
        report.changed_at_ms.get()
    }

    /// The same daemon after a restart, with a call a device starts over it: the worker is the one
    /// the first daemon adopted, still holding what it held.
    async fn restarted(self) -> Self {
        let Self { adopted, voice, .. } = self;
        drop(voice);
        Self::start_over(adopted.restart().await).await
    }

    async fn stop(self) {
        self.adopted.stop().await;
    }
}

/// Waits until the host's clock reads later than `moment`.
async fn until_the_clock_passes(moment: u64) {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while kr_ipc::now_ms().get() <= moment {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the clock never passed {moment}"
        );
        tokio::task::yield_now().await;
    }
}

/// Waits until the file the session's shell wrote holds `marker`.
async fn until_the_file_holds(path: &std::path::Path, marker: &str) {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !std::fs::read_to_string(path).is_ok_and(|text| text.contains(marker)) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} never held {marker}",
            path.display()
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Every string a selection carries, as a model is given them.
fn texts(result: &VoiceContextResult) -> Vec<&str> {
    let selection = &result.selection;
    let mut all = vec![
        selection.session_description.as_str(),
        selection.working_directory.as_str(),
        selection.active_application.as_str(),
    ];
    all.extend(selection.pending_decisions.iter().map(String::as_str));
    all.extend(selection.recent_messages.iter().map(String::as_str));
    all.extend(selection.selected.iter().map(|chosen| chosen.text.as_str()));
    all
}

fn withheld(result: &VoiceContextResult, reason: &str) -> Option<u64> {
    result
        .withheld
        .iter()
        .find(|run| run.reason == reason)
        .map(|run| run.count.get())
}

/// KR-REQ-15.20: the default context carries both halves of a session through one selection: what
/// the daemon holds of it (its description and its directory) and what its worker holds (the last
/// twenty semantic messages of its agents, oldest first, and the decisions waiting on a person),
/// under the requesting device's own history bound, which the shared filter applies and does not
/// count: what lies before the bound is kept out without a number. The bound is for history: the
/// decisions waiting on a person are current state and are carried whatever their age, which
/// `a_pending_decision_older_than_the_grants_bound_is_in_the_context` shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_default_context_carries_both_halves_of_a_session_under_the_devices_bound() {
    let world = World::start().await;
    let (first, second) = (
        world.agent(),
        world
            .worker()
            .register_agent_numbered(3, Arc::new(Upstream::default())),
    );
    let started = world.started_ms;

    // Thirty entries across two agents. The six oldest are stamped before the device's bound.
    for i in 0..30u64 {
        let agent = if i % 2 == 0 { first } else { second };
        let at = if i < 6 {
            started - 1_000 + i
        } else {
            started + 1 + i
        };
        world.said(agent, &format!("note {i:02}"), at);
    }
    let question = world.worker().ask("r1");
    world.worker().offer_approval_at(
        first,
        Arc::new(Upstream::default()),
        None,
        TimestampMs::new(started + 100),
    );

    let result = world.context().await;
    let selection = &result.selection;

    // The daemon's half.
    assert!(
        selection.session_description.contains("session 1"),
        "{selection:?}"
    );
    assert!(!selection.working_directory.is_empty(), "{selection:?}");

    // The worker's half: the last twenty of the twenty-four the bound admits, oldest first, and
    // the decisions waiting.
    let expected: Vec<String> = (10..30)
        .map(|i| format!("notification: note {i:02}"))
        .collect();
    assert_eq!(selection.recent_messages, expected);
    assert_eq!(selection.pending_decisions.len(), 2, "{selection:?}");
    assert!(
        selection
            .pending_decisions
            .iter()
            .any(|decision| decision.contains(&question.question)),
        "{selection:?}"
    );
    assert!(
        selection
            .pending_decisions
            .iter()
            .any(|decision| decision.contains("session/request_permission")),
        "{selection:?}"
    );

    // The six entries before the bound were kept out by the shared filter, which does not say how
    // many: that number would say how much history there is from before the bound. The selection's
    // own second check had nothing left to drop, and it counts nothing either way.
    assert!(
        !result
            .withheld
            .iter()
            .any(|run| run.reason.contains("bound")),
        "the run the bound withheld is not told: {result:?}"
    );
    assert!(result.provenance.from_ms.get() >= started, "{result:?}");
    world.stop().await;
}

/// KR-REQ-15.20: a pending decision is current state and not history, so its summary is in the
/// default context whatever its age. A question and an approval asked before the device's history
/// bound are carried beside one asked after it. What is history is still held to the bound: a
/// message from before it is kept back by the shared filter, which does not count it, and the
/// selection's own second check has nothing to drop. The selection's interval names where its
/// content came from, so it reaches back to the oldest decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pending_decision_older_than_the_grants_bound_is_in_the_context() {
    let world = World::start().await;
    let agent = world.agent();
    let started = world.started_ms;

    world.worker().ask_at("old", started - 5_000);
    world.worker().offer_approval_at(
        agent,
        Arc::new(Upstream::default()),
        None,
        TimestampMs::new(started - 4_000),
    );
    world.worker().ask("fresh");
    world.said(agent, "old note", started - 1_000);
    world.said(agent, "new note", started + 10);

    let result = world.context().await;
    let selection = &result.selection;
    let decisions = &selection.pending_decisions;
    assert_eq!(decisions.len(), 3, "{result:?}");
    assert!(decisions[0].contains("(old)"), "{result:?}");
    assert!(
        decisions[1].contains("session/request_permission"),
        "{result:?}"
    );
    assert!(decisions[2].contains("(fresh)"), "{result:?}");

    // The message from before the bound is history, and the bound keeps it back.
    assert_eq!(
        selection.recent_messages,
        vec!["notification: new note".to_owned()],
        "{result:?}"
    );
    // The shared filter kept it out and does not say how many: that number would say how much
    // history there is from before the bound. The selection's own second check had nothing left to
    // drop, and it counts nothing either way.
    assert!(
        !result
            .withheld
            .iter()
            .any(|run| run.reason.contains("bound")),
        "the run the bound withheld is not told: {result:?}"
    );
    assert_eq!(
        result.provenance.from_ms.get(),
        started - 5_000,
        "{result:?}"
    );
    world.stop().await;
}

/// KR-REQ-15.20 and KR-REQ-24.27: privacy mode's cutoff still holds for a decision older than the
/// bound. A decision that stayed pending through a change of privacy mode was produced before the
/// change, so it is kept out; the caller's history reaches neither old decision, so no run counts
/// them (a privacy run is counted only for a moment the history reaches); a decision asked after
/// the change is carried. The control is the same read before the change, which carries both old
/// decisions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_pending_decision_across_a_privacy_change_stays_out() {
    let world = World::start().await;
    let agent = world.agent();
    let started = world.started_ms;
    world.worker().ask_at("old", started - 5_000);
    world.worker().offer_approval_at(
        agent,
        Arc::new(Upstream::default()),
        None,
        TimestampMs::new(started - 4_000),
    );

    let control = world.context().await;
    assert_eq!(control.selection.pending_decisions.len(), 2, "{control:?}");

    world.adopted.set_privacy(true).await;
    world.adopted.set_privacy(false).await;
    world.worker().ask_at("after", kr_ipc::now_ms().get() + 5);

    let result = world.context().await;
    assert_eq!(result.selection.pending_decisions.len(), 1, "{result:?}");
    assert!(
        result.selection.pending_decisions[0].contains("(after)"),
        "{result:?}"
    );
    assert_eq!(
        withheld(&result, kr_controller::voice::AT_OR_BEFORE_PRIVACY_CHANGE),
        None,
        "the caller's history reaches neither old decision, so no run counts them: {result:?}"
    );
    assert!(
        result
            .withheld
            .iter()
            .all(|run| !run.reason.contains("bound")),
        "nothing is counted as outside the bound: {result:?}"
    );
    world.stop().await;
}

/// KR-REQ-15.20: the cap still holds when the decisions are old. Four hundred approvals from before
/// the bound are more than eight thousand tokens as the client writes them, so the selection keeps
/// whole decisions to the cap, counts the rest as over it, and what the phone sends stays within
/// it. Every approval the worker held is either carried or counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_old_pending_decisions_still_fit_the_cap() {
    let world = World::start().await;
    let agent = world.agent();
    let started = world.started_ms;
    world.worker().offer_approvals_at(
        agent,
        Arc::new(Upstream::default()),
        None,
        TimestampMs::new(started - 5_000),
        400,
    );

    let result = world.context().await;
    let selection = &result.selection;
    assert!(selection.truncated, "{result:?}");
    assert!(selection.pending_decisions.len() > 20, "{result:?}");
    let dropped = withheld(&result, OVER_CAP).unwrap_or(0);
    assert_eq!(
        selection.pending_decisions.len() as u64 + dropped,
        400,
        "{result:?}"
    );
    assert!(
        result
            .withheld
            .iter()
            .all(|run| !run.reason.contains("bound")),
        "nothing is counted as outside the bound: {result:?}"
    );
    assert!(
        selection.text_tokens <= kr_protocol::voice::VOICE_CONTEXT_TOKEN_CAP,
        "{result:?}"
    );
    let sent: usize = kr_client::services::voice_pacing::call_start_appends(selection)
        .iter()
        .map(String::len)
        .sum();
    assert!(
        sent <= kr_protocol::voice::VOICE_CONTEXT_TOKEN_CAP as usize,
        "{sent} bytes go out"
    );
    world.stop().await;
}

/// KR-REQ-15.20: only a decision that is still pending is current state. A question that was
/// cancelled is not a decision waiting on a person, whatever its age: neither the old one nor the
/// recent one is carried, and the pending old one beside them is. An approval the upstream
/// withdrew from before the bound is not carried either, though the worker's snapshot still lists
/// it while its connection is open; the control is the same read before it was withdrawn, which
/// carries it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decision_that_is_no_longer_pending_is_not_carried_whatever_its_age() {
    let world = World::start().await;
    let agent = world.agent();
    let started = world.started_ms;
    let old_gone = world.worker().ask_at("old-gone", started - 5_000);
    let recent_gone = world.worker().ask_at("recent-gone", started + 50);
    world.worker().ask_at("old-open", started - 4_000);
    let ended = world.worker().offer_approval_at(
        agent,
        Arc::new(Upstream::default()),
        None,
        TimestampMs::new(started - 3_000),
    );
    world.cancel(&old_gone);
    world.cancel(&recent_gone);

    let control = world.context().await;
    assert!(
        texts(&control)
            .iter()
            .any(|text| text.contains("session/request_permission")),
        "the approval is carried while it is pending: {control:?}"
    );
    world.withdraw(ended);

    let result = world.context().await;
    assert_eq!(result.selection.pending_decisions.len(), 1, "{result:?}");
    assert!(
        result.selection.pending_decisions[0].contains("(old-open)"),
        "{result:?}"
    );
    assert!(
        texts(&result).iter().all(|text| !text.contains("old-gone")
            && !text.contains("recent-gone")
            && !text.contains("session/request_permission")),
        "{result:?}"
    );
    world.stop().await;
}

/// KR-REQ-15.20: one cap covers the whole default context, and it is the cap on what is sent. Each
/// half fits the cap alone and together they do not; the selection keeps whole items to the cap,
/// each charged its text and what the client writes around it, says what it dropped, and its count
/// of tokens is exactly what the text of the items it carries costs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cap_covers_both_halves_together() {
    use kr_voice::{ITEM_FRAMING_BYTES, OPENING_FRAMING_BYTES};

    let world = World::start().await;
    let agent = world.agent();
    let started = world.started_ms;

    // The daemon's half alone.
    let base = world.context().await;
    let base_tokens = u64::from(base.selection.text_tokens);
    assert!(base_tokens > 0 && base_tokens < 400, "{base:?}");
    let base_items = texts(&base).iter().filter(|text| !text.is_empty()).count() as u64;

    // Twenty messages of four hundred bytes each as the selection renders them, with the label of
    // the entry's kind in front: eight thousand between them, which fits alone and does not fit
    // beside the daemon's half.
    let label = "notification: ";
    for i in 0..20u64 {
        let body = format!("{i:02}-{}", "x".repeat(400 - label.len() - 3));
        world.said(agent, &body, started + 1 + i);
    }
    let result = world.context().await;
    let selection = &result.selection;

    // What is left of the cap after the daemon's half and the framing the client writes around the
    // selection, in messages that cost their text and their own framing.
    let framing = u64::from(ITEM_FRAMING_BYTES);
    let room = 8_000 - u64::from(OPENING_FRAMING_BYTES) - (base_tokens + base_items * framing);
    let fits = (room / (400 + framing)) as usize;
    assert!(fits > 0 && fits < 20, "{fits}");

    assert_eq!(selection.recent_messages.len(), fits, "{selection:?}");
    assert!(
        selection
            .recent_messages
            .iter()
            .enumerate()
            .all(|(i, text)| text.starts_with(&format!("notification: {i:02}-"))),
        "the oldest are kept, whole: the next did not fit"
    );
    assert_eq!(
        withheld(&result, OVER_CAP),
        Some(20 - fits as u64),
        "{result:?}"
    );
    assert!(selection.truncated);
    let costed: u64 = texts(&result)
        .iter()
        .map(|text| u64::from(kr_voice::token_bound(text)))
        .sum();
    assert_eq!(costed, u64::from(selection.text_tokens), "{result:?}");
    assert_eq!(
        u64::from(selection.text_tokens),
        base_tokens + fits as u64 * 400,
        "{result:?}"
    );
    world.stop().await;
}

/// KR-REQ-15.20: what the phone sends as the call's opening context is within the cap. The cap is
/// on the text the provider receives, which holds a line and a label around every item as well as
/// the items, so a selection of many short decisions, each costing little as text and a good deal
/// as a line, goes out in no more than eight thousand bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_selection_at_the_cap_is_sent_within_it() {
    let world = World::start().await;
    let agent = world.agent();
    let started = world.started_ms;
    for i in 0..30u64 {
        world.said(agent, &format!("m{i:02}"), started + 1 + i);
    }
    world.worker().offer_approvals_at(
        agent,
        Arc::new(Upstream::default()),
        None,
        TimestampMs::new(started + 100),
        400,
    );

    let result = world.context().await;
    assert!(result.selection.truncated, "{result:?}");
    assert!(
        result.selection.pending_decisions.len() > 20,
        "many short decisions were kept: {result:?}"
    );
    let sent: usize = kr_client::services::voice_pacing::call_start_appends(&result.selection)
        .iter()
        .map(String::len)
        .sum();
    assert!(
        sent <= kr_protocol::voice::VOICE_CONTEXT_TOKEN_CAP as usize,
        "{sent} bytes go out"
    );
    world.stop().await;
}

/// KR-REQ-15.20: the approvals a worker holds are read in full when there are more of them than one
/// page holds, whatever else reads the session's context at the same time. The worker keeps one
/// snapshot of its pending resources for each link and replaces it when a first page is asked for
/// again, so a read that took the link for each page would find another reader's first page
/// between its own and be refused the rest, and would carry none of the worker's half. Every read
/// here carries the same decisions and none reports the worker unreadable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reads_at_the_same_time_each_carry_every_page_of_the_workers_approvals() {
    let world = World::start().await;
    let agent = world.agent();
    world.worker().offer_approvals_at(
        agent,
        Arc::new(Upstream::default()),
        None,
        TimestampMs::new(world.started_ms + 100),
        300,
    );

    let reads = futures_util::future::join_all((0..8).map(|_| world.context())).await;
    let first = &reads[0].selection.pending_decisions;
    assert!(first.len() > 20, "{:?}", reads[0]);
    for read in &reads {
        assert_eq!(&read.selection.pending_decisions, first, "{read:?}");
        assert!(
            read.withheld
                .iter()
                .all(|run| !run.reason.contains("could not be read")),
            "the worker is healthy: {read:?}"
        );
    }
    // Every approval the worker held was read: those the selection kept and those the cap dropped.
    let dropped = withheld(&reads[0], OVER_CAP).unwrap_or(0);
    assert_eq!(first.len() as u64 + dropped, 300, "{:?}", reads[0]);
    world.stop().await;
}

/// KR-REQ-15.20: a secret in either half is replaced and counted, whichever half it came from: a
/// recognised credential in what an agent said, in a question's context and in a name a person
/// pinned. The built-in patterns do it; the note beside every selection says that stripping is a
/// secondary measure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_secret_in_either_half_is_replaced_and_counted() {
    let world = World::start().await;
    let agent = world.agent();
    let started = world.started_ms;
    let (token, pinned, key) = (
        concat!("gh", "p_", "Zr8Qm3Kd9Lw2Xv7Nb5Tc1Hs"),
        "AKIAZR8QM3KD9LW2XV7N",
        "api_key=Qm3Kd9Lw2Xv7Nb5Tc",
    );

    world.said(agent, &format!("deploy with {token}"), started + 1);
    world
        .worker()
        .ask_with_context("r1", &format!("the release uses {key}"));
    world.pin(pinned).await;

    let result = world.context().await;
    let carried = texts(&result).join("\n");
    for secret in [token, pinned, "Qm3Kd9Lw2Xv7Nb5Tc"] {
        assert!(
            !carried.contains(secret),
            "{secret} reached the model: {carried}"
        );
    }
    assert_eq!(
        carried.matches("[redacted]").count(),
        3,
        "each of the three is replaced: {carried}"
    );
    assert_eq!(result.selection.secrets_stripped, 3, "{result:?}");
    assert!(
        carried.contains("deploy with") && carried.contains("the release uses"),
        "what surrounds a secret stays: {carried}"
    );
    assert!(
        result.selection.stripping_note.contains("does not prove"),
        "{result:?}"
    );
    world.stop().await;
}

/// KR-REQ-15.20: the receipt of a voice read of a session is stripped with the same patterns a
/// selection is: a secret in the name a person pinned is replaced there too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_receipt_of_a_voice_read_passes_the_same_stripping() {
    let world = World::start().await;
    world.pin("AKIAZR8QM3KD9LW2XV7N").await;

    let summary = world.status_receipt().await;
    assert!(!summary.contains("AKIAZR8QM3KD9LW2XV7N"), "{summary}");
    assert!(summary.contains("[redacted]"), "{summary}");
    assert!(summary.contains("session 1"), "{summary}");
    world.stop().await;
}

/// A session whose shell plants one marker in each place the default context leaves out: its
/// environment, a file in its directory, and its terminal output.
fn planted_in(directory: &std::path::Path) -> String {
    format!(
        "export KR_VOICE_ENV_MARKER=env-marker-5c1e; \
         cd '{}' && printf 'file-marker-9d2a\\n' > notes.txt; \
         printf '%s\\n' \"$KR_VOICE_ENV_MARKER\" > environment.txt; \
         printf 'scrollback-marker-3b7f\\n'; \
         exec cat",
        directory.display()
    )
}

/// KR-REQ-15.20: what the default leaves out (file contents, environment variables, raw terminal
/// scrollback) never reaches the context, whether nothing is selected or both classes a person may
/// select are. The control is a marker in what an agent said, which does.
///
/// What this shows, and what it does not. Each marker is first shown at its source: the file in
/// the session's directory, the environment variable's value (the shell writes it to a file), and
/// the terminal's retained output. The daemon has no read of any of them for a call, so these legs
/// guard against a route being added; only the scrollback leg is proved by a mutation that adds
/// one. The loop that selects both classes records that no collector stands behind a class a
/// person may select: it is not a test of a rule. Attachment bytes are not planted: this host
/// holds no store of them for a call, and the class cannot be selected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_default_leaves_out_never_reaches_the_context_selected_or_not() {
    let directory = tempfile::tempdir().expect("a directory");
    let world =
        World::start_over(Adopted::start_running(&planted_in(directory.path())).await).await;
    // The markers are where they were planted: in the file and in the terminal's retained output.
    until_the_file_holds(&directory.path().join("notes.txt"), "file-marker-9d2a").await;
    until_the_file_holds(&directory.path().join("environment.txt"), "env-marker-5c1e").await;
    world.until_the_output_holds("scrollback-marker-3b7f").await;

    let agent = world.agent();
    world.said(agent, "control-marker-entry", world.started_ms + 1);

    let markers = [
        "env-marker-5c1e",
        "file-marker-9d2a",
        "scrollback-marker-3b7f",
    ];

    for selected in [
        Vec::new(),
        vec![
            VoiceContextClass::EnvironmentVariables,
            VoiceContextClass::TerminalScrollback,
        ],
    ] {
        let result = world.context_selecting(&selected).await;
        let carried = texts(&result).join("\n");
        assert!(
            carried.contains("control-marker-entry"),
            "{selected:?}: {carried}"
        );
        for marker in markers {
            assert!(
                !carried.contains(marker),
                "{selected:?}: {marker} reached the model: {carried}"
            );
        }
    }

    // The receipt of a voice read of the same session is made of its description, directory and
    // state, so it holds none of them either. Like the legs above it guards against a route being
    // added, and no mutation adds one.
    let receipt = world.status_receipt().await;
    assert!(receipt.contains("session 1"), "{receipt}");
    for marker in markers {
        assert!(
            !receipt.contains(marker),
            "{marker} reached the model in the receipt: {receipt}"
        );
    }
    world.stop().await;
}

/// How many of the three reads that gather the worker's half the worker has been sent.
fn worker_half_reads(world: &World) -> usize {
    world
        .worker()
        .service
        .received()
        .iter()
        .filter(|(method, _)| {
            matches!(
                method.method(),
                Some(Method::AgentInstances | Method::AgentSnapshot | Method::QuestionRead)
            )
        })
        .count()
}

/// KR-REQ-15.20 and KR-REQ-24.27: the worker's half follows privacy mode. While it is on the
/// context carries none of it and the worker is asked for none; what was retained before is gone
/// when it is turned off, what happened while it was on is not brought back, and what happens
/// after is carried. The control is the same read before the change.
///
/// The clause about what happened while privacy mode was on shows neither mechanism alone: the
/// entry is stamped before the moment privacy mode took effect, so the daemon's cutoff would keep
/// it out, and the worker records none while it is on. The worker's is shown by
/// `semantic_privacy.rs`, which reads the worker's own history across a cycle, and the cutoff's by
/// `nothing_produced_before_privacy_mode_last_changed_is_carried_after_it`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_workers_half_follows_privacy_mode() {
    let world = World::start().await;
    let agent = world.agent();
    let started = world.started_ms;
    world.said(agent, "before the change", started + 1);

    let control = world.context().await;
    assert_eq!(
        control.selection.recent_messages,
        vec!["notification: before the change".to_owned()]
    );

    world.adopted.set_privacy(true).await;
    let asked = worker_half_reads(&world);
    let private = world.context().await;
    assert!(
        private.selection.recent_messages.is_empty()
            && private.selection.pending_decisions.is_empty(),
        "{private:?}"
    );
    assert_eq!(
        worker_half_reads(&world),
        asked,
        "the worker is asked for none of it while privacy mode is on"
    );
    world.said(agent, "during privacy mode", started + 2);

    world.adopted.set_privacy(false).await;
    world.said(agent, "after the change", kr_ipc::now_ms().get() + 5);

    let after = world.context().await;
    assert_eq!(
        after.selection.recent_messages,
        vec!["notification: after the change".to_owned()],
        "{after:?}"
    );
    world.stop().await;
}

/// KR-REQ-15.20 and KR-REQ-24.27: nothing produced before privacy mode last changed is carried
/// after it, whatever the worker still holds. The worker removes its history when privacy mode is
/// enabled, but a worker of an earlier release keeps it, and a decision that was pending across the
/// change is not a body to export as history: so the daemon carries only what was produced after
/// the change. What it kept out is counted, and what is produced after is carried.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_produced_before_privacy_mode_last_changed_is_carried_after_it() {
    let world = World::start().await;
    let agent = world.agent();
    world.worker().ask("before");

    world.adopted.set_privacy(true).await;
    world.adopted.set_privacy(false).await;
    let changed = world.privacy_changed_at().await;

    // What a worker that kept its history through the change would still hold: an entry stamped
    // before it.
    world.said(agent, "kept from before the change", changed - 1);
    let after = kr_ipc::now_ms().get() + 5;
    world.said(agent, "after the change", after);
    world.worker().ask_at("after", after);

    let result = world.context().await;
    assert_eq!(
        result.selection.recent_messages,
        vec!["notification: after the change".to_owned()],
        "{result:?}"
    );
    assert_eq!(result.selection.pending_decisions.len(), 1, "{result:?}");
    assert!(
        result.selection.pending_decisions[0].contains("(after)"),
        "{result:?}"
    );
    assert_eq!(
        withheld(&result, kr_controller::voice::AT_OR_BEFORE_PRIVACY_CHANGE),
        Some(2),
        "the entry and the decision from before are counted: {result:?}"
    );
    world.stop().await;
}

/// KR-REQ-15.20 and KR-REQ-24.27: after a restart over a host that has changed privacy mode, the
/// context carries what was produced after the moment the change took effect, and keeps out what
/// was produced at or before it, whatever the worker still holds. The record keeps that moment, so
/// the restart is not a privacy change of its own and what the worker produced between the change
/// and the start is carried; what is kept out is counted with the change's reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_carries_what_came_after_the_change_and_keeps_out_what_came_at_or_before_it() {
    let world = World::start().await;
    let agent = world.agent();
    world.worker().ask("before");

    world.adopted.set_privacy(true).await;
    world.adopted.set_privacy(false).await;
    let took_effect = world.privacy_took_effect_at();

    // What the worker holds after the change and before the restart: entries stamped before the
    // change and at its moment, which a worker that kept its history would still hold, and an
    // entry and a decision stamped after it. The restart comes later than all of them.
    world.said(agent, "kept from before the change", took_effect - 1);
    world.said(agent, "stamped at the change", took_effect);
    world.said(agent, "after the change", took_effect + 1);
    world.worker().ask_at("between", took_effect + 1);
    until_the_clock_passes(took_effect + 1).await;

    let world = world.restarted().await;
    assert_eq!(
        world.privacy_took_effect_at(),
        took_effect,
        "the record keeps the moment the change took effect, and a restart reads it back as it is"
    );
    let after_the_restart = world.context().await;
    assert_eq!(
        after_the_restart.selection.recent_messages,
        vec!["notification: after the change".to_owned()],
        "{after_the_restart:?}"
    );
    assert_eq!(
        after_the_restart.selection.pending_decisions.len(),
        1,
        "{after_the_restart:?}"
    );
    assert!(
        after_the_restart.selection.pending_decisions[0].contains("(between)"),
        "{after_the_restart:?}"
    );
    assert_eq!(
        withheld(
            &after_the_restart,
            kr_controller::voice::AT_OR_BEFORE_PRIVACY_CHANGE
        ),
        Some(3),
        "the two entries and the decision at or before the change are counted: {after_the_restart:?}"
    );
    assert_eq!(
        withheld(
            &after_the_restart,
            kr_controller::voice::BEFORE_PRIVACY_CHANGE_OR_START
        ),
        None,
        "none is counted as the start's: {after_the_restart:?}"
    );
    world.stop().await;
}

/// KR-REQ-15.20 and KR-REQ-24.27: after a restart over a record that holds no evidence of when the
/// change took effect, as a record migrated from an earlier build does, the context carries only
/// what is produced after the daemon's start. The record keeps the moment the last change was
/// asked for, so what the worker produced between that moment and the start is kept out and
/// counted with the start's reason, whatever the worker still holds, and what it produces after
/// the start is carried.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_over_a_record_with_no_evidence_keeps_out_what_came_before_the_start() {
    let world = World::start().await;
    let agent = world.agent();
    world.worker().ask("before");

    world.adopted.set_privacy(true).await;
    world.adopted.set_privacy(false).await;
    let changed = world.privacy_changed_at().await;

    // What the worker holds after the change and before the restart: an entry stamped before the
    // change, which a worker that kept its history would still hold, and an entry and a decision
    // stamped after it. The restart comes later than all of them.
    world.said(agent, "kept from before the change", changed - 1);
    world.said(agent, "after the change", changed + 1);
    world.worker().ask_at("between", changed + 1);
    until_the_clock_passes(changed + 1).await;

    world.forget_when_privacy_took_effect();
    let world = world.restarted().await;
    assert_eq!(
        world.privacy_changed_at().await,
        changed,
        "the record keeps the moment the change was asked for, and a restart reads it back as it is"
    );
    let before_the_start = world.context().await;
    assert!(
        before_the_start.selection.recent_messages.is_empty()
            && before_the_start.selection.pending_decisions.is_empty(),
        "{before_the_start:?}"
    );
    assert_eq!(
        withheld(
            &before_the_start,
            kr_controller::voice::BEFORE_PRIVACY_CHANGE_OR_START
        ),
        Some(4),
        "the two entries and the two decisions from before the start are counted: {before_the_start:?}"
    );
    assert_eq!(
        withheld(
            &before_the_start,
            kr_controller::voice::AT_OR_BEFORE_PRIVACY_CHANGE
        ),
        None,
        "none is counted as the change's: {before_the_start:?}"
    );

    let later = kr_ipc::now_ms().get() + 5;
    world.said(agent, "after the start", later);
    world.worker().ask_at("later", later);
    let after_the_start = world.context().await;
    assert_eq!(
        after_the_start.selection.recent_messages,
        vec!["notification: after the start".to_owned()],
        "{after_the_start:?}"
    );
    assert_eq!(
        after_the_start.selection.pending_decisions.len(),
        1,
        "{after_the_start:?}"
    );
    assert!(
        after_the_start.selection.pending_decisions[0].contains("(later)"),
        "{after_the_start:?}"
    );
    assert_eq!(
        withheld(
            &after_the_start,
            kr_controller::voice::BEFORE_PRIVACY_CHANGE_OR_START
        ),
        Some(4),
        "what came before the start stays counted: {after_the_start:?}"
    );
    world.stop().await;
}
