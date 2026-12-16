//! A member's device gets the lease its organisation signs for it, presents it to the host it is
//! paired with, and keeps it.
//!
//! The host is kr-controller's in-process daemon, enrolled in an organisation on clocks the test
//! moves, and the device is this crate's own backend on the mock runtime, paired under a grant that
//! answers to the organisation. The organisation's service is the stand-in on loopback: it checks
//! the account's bearer token and signs with the test's organisation, which holds real keys. The
//! account is signed in on the device before it connects. The one thing the test holds is the
//! device's waits: a refresh asks to wait the interval the service advised, and the test says when
//! that interval has passed.
//!
//! | Row | What proves it |
//! | --- | --- |
//! | KR-REQ-17.53 | `a_member_connects_by_presenting_its_lease_first_and_keeps_it_on_the_advised_interval` |
//! | KR-REQ-17.53 | `a_member_whose_host_restarted_presents_first_again_and_is_served` |
//! | KR-REQ-10.37 | `a_stranded_member_recovers_as_the_device_it_became_and_presents_its_lease_first` |
//! | KR-REQ-10.37 | `a_member_that_moved_to_another_connection_before_the_approval_recovers_and_is_served` |
//! | KR-REQ-10.37 | `a_stranded_member_whose_host_restarted_presents_again_and_is_served` |
//! | KR-REQ-17.53 | `a_lease_signed_by_a_key_the_host_has_not_followed_travels_with_the_chain` |
//! | KR-REQ-17.53 | `a_member_the_organisation_removes_is_told_so` |
//! | KR-REQ-17.53 | `a_host_the_person_forgets_is_no_longer_kept` |
//! | KR-REQ-17.53 | `a_device_that_is_signed_out_is_told_to_sign_in` |
//! | KR-REQ-17.53 | `a_stop_that_needs_a_person_is_not_asked_again_by_every_connection` |
//! | KR-REQ-17.53 | `a_service_that_asks_for_a_long_wait_is_not_waited_out_in_a_connection` |
//! | KR-REQ-17.53 | `a_lease_is_asked_for_no_oftener_than_the_shortest_refresh` |
//! | KR-REQ-17.53 | `a_chain_the_host_will_not_take_ends_the_keeper_after_a_few_tries` |
//! | KR-REQ-17.53 | `a_second_connection_presents_the_lease_the_device_holds_and_asks_only_when_the_host_refuses_it` |
//! | KR-REQ-17.53 | `a_visit_to_a_host_that_holds_no_lease_presents_one_first` |
//! | KR-REQ-17.53 | `a_token_the_service_turns_back_is_replaced_once_and_the_keeper_goes_on` |
//! | KR-REQ-17.53 | `a_lease_and_a_stop_belong_to_the_account_that_asked` |
//! | KR-REQ-17.53 | `a_delay_the_service_names_binds_every_connection_until_it_is_over` |
//! | KR-REQ-17.53 | `a_lease_the_host_refuses_as_ended_the_moment_it_is_signed_is_not_asked_for_again_and_again` |
//! | KR-REQ-17.53 | `a_lease_that_arrives_after_the_account_changed_is_not_presented` |
//! | KR-REQ-17.53 | `a_sign_out_ends_the_member_connection_at_once` |
//! | KR-REQ-17.53 | `a_kept_visit_is_given_the_lease_again_when_the_one_it_holds_has_ended` |
//! | KR-REQ-17.53 | `a_kept_visit_goes_on_when_the_chain_for_its_new_lease_cannot_be_read` |
//! | KR-REQ-17.53 | `a_kept_visit_goes_on_when_the_host_finds_its_new_lease_not_yet_valid` |
//! | KR-REQ-17.53 | `a_kept_visit_presents_a_lease_the_host_refused_no_oftener_than_it_asks_the_service` |
//! | KR-REQ-17.53 | `a_kept_visit_goes_on_when_the_host_finds_its_new_lease_issued_before_its_key_took_over` |
//! | KR-REQ-17.53 | `a_kept_visit_goes_on_when_the_host_distrusts_its_clock_at_the_new_lease` |
//! | KR-REQ-17.53 | `a_visit_that_cannot_get_a_lease_says_why_and_is_not_out_of_contact` |
//! | KR-REQ-17.53 | `a_sign_in_made_since_clears_what_was_held_against_the_account` |
//! | KR-REQ-17.48 | `a_kept_visit_the_service_asks_to_wait_is_sent_with_its_own_wait_and_no_action_beside_it` |
//! | KR-REQ-17.48 | `a_new_visit_the_service_asks_to_wait_is_sent_with_its_own_wait_and_no_action_beside_it` |
//! | KR-REQ-17.48 | `each_stop_of_the_lease_is_sent_to_the_inbox_as_its_own_words_and_its_own_action` |
//! | KR-REQ-17.48 | `a_session_read_after_a_wait_stop_is_sent_with_its_own_wait_and_no_action_beside_it` |
//! | KR-REQ-17.48 | `a_session_read_after_a_sign_out_is_sent_with_the_sign_in_words_and_no_action_beside_them` |
//! | KR-REQ-17.53 | `a_visit_does_not_ask_for_the_chain_of_keys_while_the_service_asks_for_a_wait` |
//! | KR-REQ-17.53 | `a_reused_lease_lasts_until_the_first_refresh_of_the_connection_that_keeps_it` |
//! | KR-REQ-17.53 | `a_presentation_its_caller_cuts_off_while_the_service_is_silent_holds_the_service_off` |
//! | KR-REQ-17.53 | `a_connection_ends_when_another_account_signs_in_after_it_presented_and_before_it_is_kept` |
//! | KR-REQ-17.53 | `a_visit_that_presented_for_one_account_reads_nothing_when_another_has_signed_in` |
//! | KR-REQ-17.53 | `many_passes_on_a_kept_visit_write_no_row_each_on_the_host` |
//! | KR-REQ-17.53 | `a_connection_that_ends_under_a_refresh_does_not_stop_the_next_from_presenting_the_lease_the_device_holds` |
//! | KR-REQ-17.53 | `a_request_given_up_on_holds_back_the_chain_request_of_a_presentation_already_under_way` |
//! | KR-REQ-17.53 | `an_owner_that_cannot_get_its_lease_is_shown_why_and_is_not_out_of_contact` |
//! | KR-REQ-17.53 | `a_push_run_sends_its_changes_only_under_the_account_its_connection_was_opened_under` |
//! | KR-REQ-17.53 | `a_session_link_to_a_member_host_closes_at_a_sign_out` |
//! | KR-REQ-17.53 | `an_ambient_link_to_a_member_host_is_not_used_after_a_sign_out` |
//! | KR-REQ-17.53 | `a_terminal_view_of_a_member_host_ends_at_a_sign_out_and_takes_no_more_input` |
//! | KR-REQ-17.53 | `a_link_does_not_open_again_for_a_switch_to_an_account_the_host_refuses` |
//! | KR-REQ-17.53 | `an_owner_watcher_lets_its_session_go_when_the_account_signs_out` |
//! | KR-REQ-17.53 | `a_confirmation_in_the_ceremony_when_the_account_signs_out_is_not_completed` |
//! | KR-REQ-17.53 | `an_inbox_pass_whose_account_leaves_while_the_host_is_asked_publishes_nothing` |
//! | KR-REQ-17.53 | `an_inbox_pass_whose_account_leaves_while_the_sessions_are_listed_publishes_nothing` |
//! | KR-REQ-17.53 | `a_kept_visit_whose_account_leaves_before_its_session_list_publishes_nothing` |
//! | KR-REQ-17.53 | `a_token_the_service_turns_back_is_not_replaced_during_the_hold_a_cancelled_request_left` |

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
#[path = "../../../../crates/kr-controller/tests/organisation_fixture/mod.rs"]
mod organisation_fixture;
#[path = "../../../../crates/kr-controller/tests/organisation_support/mod.rs"]
mod organisation_support;
mod support;

use std::collections::{BTreeSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use companion_tauri::account::carrier::{Boxed, Carrier, Ending, Plan, Unavailable};
use companion_tauri::account::{Account, AccountSlot};
use companion_tauri::acquisition::Rates;
use companion_tauri::device::usefile::{Mark, UseState};
use companion_tauri::inbox::testing::HostInboxState;
use companion_tauri::inbox::{HostInbox, InboxDesk};
use companion_tauri::lease::LeaseDesk;
use companion_tauri::owner::Owner;
use kr_client::Session;
use kr_client::organisation::{LeaseStop, LeaseTimer};
use kr_client::pairing::BoxFuture;
use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::link::LinkError;
use kr_client::pairing::owner::{Ceremony, CeremonyKind, CeremonyOutcome, ReviewOutcome};
use kr_client::pairing::paired::PairedHost;
use kr_client::services::account::{
    AccountService, AccountToken, Client, IssuedGrant, PendingAuthorisation, RefreshToken,
    SignedInAccount,
};
use kr_client::services::{
    HttpDeadlines, HttpService, ManagedAccountService, managed_response_limits,
};
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::MemoryStore;
use kr_protocol::account::{MembershipLease, PolicyAuthority};
use kr_protocol::confirmation::ConfirmationSubject;
use kr_protocol::error::ErrorCode;
use kr_protocol::grant::OrganisationRequirement;
use kr_protocol::ids::SessionId;
use kr_protocol::invitation::{InviteGrantKind, InviteModeKind};
use kr_protocol::method::Method;
use kr_protocol::pairing::ProposedGrant;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{AuthorisationKey, Nullable};
use kr_service_stand_in::{Moment, OrganisationAuthority, Served, serve};
use net_support::worker::{Adopted, Worker};
use net_support::{Host, proposal};
use organisation_fixture::{Fixture, SERVED};
use organisation_support::{MINUTE_MS, Organisation, member};
use serde_json::json;
use support::{
    Awaiting, Companion, LinkControl, NoOwner, Phone, StubIntake, WATCHDOG, awaiting_under, govern,
    pair_under, parts,
};
use tauri::Manager as _;
use tokio::sync::{oneshot, watch};

/// The account the device is signed in as, and the token it holds for the organisation's service.
const ACCOUNT: &str = "ada";
const TOKEN: &str = "ada-access-token";
const SCOPES: [&str; 2] = ["openid", "organisation.lease"];

/// The sign-in grant of `account` in the account system, and the tokens it holds for it.
fn grant_of(account: &str) -> IssuedGrant {
    IssuedGrant {
        client: Client::Mobile,
        access_token: AccountToken::new(format!("{account}-access-token")).expect("a token"),
        expires_in_seconds: 3600,
        refresh_token: RefreshToken::new(format!("{account}-refresh-token")).expect("a token"),
        scopes: SCOPES.map(str::to_owned).to_vec(),
        subject: account.to_owned(),
    }
}

/// The account system knows `account`'s grant: its token, and the refresh token that replaces it.
fn account_system_knows(served: &Served, account: &str) {
    let grant = format!("{account}-grant");
    served
        .web()
        .issue_grant_token(&format!("{account}-access-token"), account, &grant, &SCOPES);
    served
        .web()
        .issue_grant_refresh(&format!("{account}-refresh-token"), &grant);
}

/// A device that carries no sign-in: the account is signed in before the test begins.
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

/// What the organisation signs: its keys, the members it has, and every lease it has issued.
///
/// The leases are issued on the host's wall clock, which the test moves, so what a lease says of
/// when it was issued is what the host reads.
struct Signing {
    organisation: Mutex<Organisation>,
    moved: Arc<AtomicI64>,
    members: Mutex<BTreeSet<String>>,
    issued: Mutex<Vec<MembershipLease>>,
    /// Another organisation, whose chain the service hands out in place of this one's while
    /// `foreign_chain` is set: a chain the host cannot take beside this organisation's lease.
    other: Organisation,
    foreign_chain: AtomicBool,
    /// How far behind the host's wall clock the service's runs, in milliseconds.
    behind_ms: AtomicU64,
    /// How far ahead of the host's wall clock the service's runs, in milliseconds.
    ahead_ms: AtomicU64,
    /// The rights every lease the organisation signs carries.
    rights: Vec<ActionRight>,
}

impl std::fmt::Debug for Signing {
    /// What the organisation has done, and none of its keys.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Signing")
            .field("issued", &self.issued().len())
            .finish_non_exhaustive()
    }
}

impl Signing {
    fn now(&self) -> u64 {
        kr_ipc::now_ms()
            .get()
            .saturating_add_signed(self.moved.load(Ordering::SeqCst))
            .saturating_sub(self.behind_ms.load(Ordering::SeqCst))
            .saturating_add(self.ahead_ms.load(Ordering::SeqCst))
    }

    /// From now on the service's clock is `by` behind the host's.
    fn runs_behind(&self, by: Duration) {
        self.behind_ms.store(
            u64::try_from(by.as_millis()).expect("a short time"),
            Ordering::SeqCst,
        );
    }

    /// From now on the service's clock is `by` ahead of the host's.
    fn runs_ahead(&self, by: Duration) {
        self.ahead_ms.store(
            u64::try_from(by.as_millis()).expect("a short time"),
            Ordering::SeqCst,
        );
    }

    /// The directory has `account` as a member.
    fn admits(&self, account: &str) {
        self.members
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(account.to_owned());
    }

    fn issued(&self) -> Vec<MembershipLease> {
        self.issued
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The organisation rotates its policy-signing key, which takes over now.
    fn rotates(&self) -> u64 {
        self.organisation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .rotate(self.now())
    }

    /// From now on the service gives out another organisation's chain as this one's.
    fn gives_a_chain_the_host_cannot_take(&self) {
        self.foreign_chain.store(true, Ordering::SeqCst);
    }

    /// The directory removes the member.
    fn removes(&self, account: &str) {
        self.members
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(account);
    }
}

impl OrganisationAuthority for Signing {
    fn lease(&self, account: &str, device_key: &AuthorisationKey) -> Option<MembershipLease> {
        if !self.is_member(account) {
            return None;
        }
        let organisation = self
            .organisation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let lease = organisation.lease(
            organisation.current(),
            &member(account),
            *device_key,
            self.now(),
            &self.rights,
        );
        self.issued
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(lease.clone());
        Some(lease)
    }

    fn authority(&self) -> PolicyAuthority {
        if self.foreign_chain.load(Ordering::SeqCst) {
            return self.other.authority(self.now() - 1_000);
        }
        self.organisation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .authority(self.now() - 1_000)
    }

    fn is_member(&self, account: &str) -> bool {
        self.members
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(account)
    }
}

/// A wait the device asked for: how long, and the end that lets it go.
type Wait = (Duration, oneshot::Sender<()>);

/// The time the device keeps: its waits, held until the test says they have passed, and the clock
/// that moves on as each does.
#[derive(Debug)]
struct HeldWaits {
    held: Mutex<(Vec<Duration>, VecDeque<Wait>)>,
    asked: watch::Sender<usize>,
    /// How many waits were dropped before they passed.
    abandoned: watch::Sender<usize>,
    /// What the device reads as the time, in UTC milliseconds.
    now_ms: AtomicU64,
}

/// Counts a wait that is dropped before it has passed.
struct Abandoning<'a>(Option<&'a watch::Sender<usize>>);

impl Drop for Abandoning<'_> {
    fn drop(&mut self) {
        if let Some(abandoned) = self.0 {
            abandoned.send_modify(|count| *count += 1);
        }
    }
}

impl HeldWaits {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            held: Mutex::default(),
            asked: watch::channel(0).0,
            abandoned: watch::channel(0).0,
            now_ms: AtomicU64::new(kr_ipc::now_ms().get()),
        })
    }

    /// Returns when `count` waits in all have been dropped before they passed: whatever was
    /// waiting on them is gone.
    async fn until_abandoned(&self, count: usize) {
        let mut abandoned = self.abandoned.subscribe();
        tokio::time::timeout(
            WATCHDOG,
            abandoned.wait_for(|abandoned| *abandoned >= count),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{} waits were dropped, not {count}",
                *self.abandoned.borrow()
            )
        })
        .expect("the drops are still counted");
    }

    /// Returns when the device has asked for `count` waits in all.
    async fn until_asked(&self, count: usize) {
        let mut asked = self.asked.subscribe();
        tokio::time::timeout(WATCHDOG, asked.wait_for(|asked| *asked >= count))
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "the device asked for {} waits, not {count}",
                    *self.asked.borrow()
                )
            })
            .expect("the waits are still counted");
    }

    fn asked_for(&self) -> Vec<Duration> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .clone()
    }

    /// Time passes for the device, though none of its waits is over.
    fn time_passes(&self, by: Duration) {
        self.now_ms.fetch_add(
            u64::try_from(by.as_millis()).expect("a short time"),
            Ordering::SeqCst,
        );
    }

    /// The oldest wait the device still holds has passed, and the device's clock is that much
    /// later. A wait whose connection ended is not one the device holds.
    fn passes(&self) {
        loop {
            let oldest = self
                .held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .1
                .pop_front();
            let Some((waited, oldest)) = oldest else {
                return;
            };
            if oldest.is_closed() {
                continue;
            }
            self.now_ms.fetch_add(
                u64::try_from(waited.as_millis()).expect("a short wait"),
                Ordering::SeqCst,
            );
            let _ = oldest.send(());
            return;
        }
    }
}

impl LeaseTimer for HeldWaits {
    fn wait(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let (passed, waiting) = oneshot::channel();
        {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            held.0.push(duration);
            held.1.push_back((duration, passed));
        }
        self.asked.send_modify(|asked| *asked += 1);
        Box::pin(async move {
            let mut abandoning = Abandoning(Some(&self.abandoned));
            let _ = waiting.await;
            abandoning.0 = None;
        })
    }

    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}

/// Everything one test holds.
struct Rig {
    served: Served,
    signing: Arc<Signing>,
    waits: Arc<HeldWaits>,
    phone: Phone,
    /// The account the device is signed in as.
    tokens: Arc<SignedInAccount>,
    /// What the test does to the application's connections to the host.
    control: Arc<LinkControl>,
    /// The sessions the host serves, which stop with the rig.
    workers: Vec<Worker>,
    fixture: Fixture,
}

/// The path the device asks the organisation's service for a lease on.
fn lease_path(fixture: &Fixture) -> String {
    format!(
        "/api/account/organisations/{}/lease",
        fixture.organisation.organisation_id
    )
}

impl Rig {
    async fn stop(self) {
        let Self {
            fixture,
            workers,
            phone,
            ..
        } = self;
        drop(phone);
        net_support::worker::stop_with_workers(fixture.host, workers).await;
    }

    /// A host enrolled in an organisation, the organisation's service, and a device signed in as a
    /// member that has paired with the host under a grant that answers to the organisation.
    async fn start() -> Self {
        Self::start_with(SERVED, 0).await
    }

    /// As [`Self::start`], for a member whose grant and leases carry `rights`, and with a host that
    /// serves `sessions` sessions.
    async fn start_with(rights: &[ActionRight], sessions: u64) -> Self {
        let (rig, awaiting) = Self::awaiting_with(rights, sessions).await;
        awaiting
            .approved(&rig.phone, &rig.fixture.host, &rig.fixture.owner)
            .await;
        rig
    }

    /// As [`Self::start_with`], up to the owner's approval of the device's pairing, which is not
    /// given yet.
    async fn awaiting_with(rights: &[ActionRight], sessions: u64) -> (Self, Awaiting) {
        // The host binds a port the system gives it, and keeps that address from here on, so no
        // port is chosen first and left for another socket to take before the host binds it.
        let settings = kr_controller::service::net::config::NetworkSettings {
            endpoint: net_support::loopback(),
            ..kr_controller::service::net::config::NetworkSettings::default()
        };
        let mut fixture = Fixture::start_on(settings).await;
        let mut workers = Vec::new();
        if sessions > 0 {
            // The daemon is stopped, the sessions' workers are started on its tree, and it is
            // started again on the same address and adopts them, as `Adopted` does.
            let stopped = fixture.host.shut_down().await;
            for display in 1..=sessions {
                workers.push(Worker::start_reserved(stopped.tree(), display).await);
            }
            let settings = stopped.settings().clone();
            let adopted = Adopted {
                host: stopped.start(settings).await,
                owner: fixture.owner.clone(),
                workers,
            };
            for worker in &adopted.workers {
                adopted.until_adopted(worker).await;
            }
            let Adopted {
                host,
                workers: kept,
                ..
            } = adopted;
            fixture.host = host;
            workers = kept;
        }
        // Nothing has met the host yet, so the address it has now is the one the device is paired
        // with and the one it comes back at.
        fixture.host.comes_back_at_its_address();
        let served = serve().await;
        account_system_knows(&served, ACCOUNT);
        let signing = Arc::new(Signing {
            organisation: Mutex::new(fixture.organisation.clone()),
            moved: Arc::clone(&fixture.moved),
            members: Mutex::new(BTreeSet::from([ACCOUNT.to_owned()])),
            issued: Mutex::default(),
            other: Organisation::new(0x66, kr_ipc::now_ms().get()),
            foreign_chain: AtomicBool::new(false),
            behind_ms: AtomicU64::new(0),
            ahead_ms: AtomicU64::new(0),
            rights: rights.to_vec(),
        });
        served.web().serve_organisation(
            &fixture.organisation.organisation_id.to_string(),
            Arc::clone(&signing) as Arc<dyn OrganisationAuthority>,
        );
        let waits = HeldWaits::new();
        let control = LinkControl::new();
        let (phone, tokens) =
            signed_in_phone(&fixture, &served, &waits, &control, None, Arc::new(NoOwner)).await;
        let grant = ProposedGrant {
            organisation: Nullable::some(OrganisationRequirement {
                organisation_id: fixture.organisation.organisation_id,
                policy_revision: fixture.revision,
            }),
            ..proposal(rights)
        };
        let awaiting = awaiting_under(&phone, &fixture.host, &fixture.owner, grant).await;
        let rig = Self {
            fixture,
            served,
            signing,
            waits,
            phone,
            tokens,
            control,
            workers,
        };
        (rig, awaiting)
    }

    /// The session the host serves.
    fn session(&self) -> SessionId {
        self.workers
            .first()
            .expect("the rig serves a session")
            .session_id
    }

    fn companion(&self) -> &Companion {
        &self.phone.companion
    }

    /// Waits until the application's connection state is one `wanted` accepts, and returns it.
    async fn connection_where(
        &self,
        wanted: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let told = self.companion().connection.len();
                let state = self
                    .companion()
                    .call("connection_state", json!({}))
                    .expect("the connection's state");
                if wanted(&state) {
                    return state;
                }
                self.companion().connection.kept_beyond(told).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the connection did not come to be what was waited for"))
    }

    /// Waits until `connection_state` says `connected`, and returns it.
    async fn connection(&self, connected: bool) -> serde_json::Value {
        self.connection_where(|state| state["connected"] == connected)
            .await
    }

    /// Waits until the connection is down and says why in words that include `said`.
    async fn down_because(&self, said: &str) -> serde_json::Value {
        self.connection_where(|state| {
            state["connected"] == false
                && state["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains(said))
        })
        .await
    }

    /// The host's own reading of the lease it holds for the member, from the owner's list.
    async fn host_holds(&self) -> Option<(u64, u64)> {
        let listed = self.fixture.listed().await;
        let member = listed.enrolments.first()?.members.first()?;
        let lease = member.lease.as_ref()?;
        Some((lease.issued_at_ms.get(), lease.expires_at_ms.get()))
    }

    /// The host holds the lease the organisation signed last.
    async fn host_holds_the_newest_lease(&self) {
        let issued = self.signing.issued();
        let newest = issued.last().expect("a lease");
        assert_eq!(
            self.host_holds().await,
            Some((
                newest.payload.issued_at_ms.get(),
                newest.payload.expires_at_ms.get()
            )),
            "the host holds the lease the organisation signed last"
        );
    }

    /// How many lease requests have reached the organisation's service.
    fn lease_requests(&self) -> usize {
        self.served.web().requests_to(&lease_path(&self.fixture))
    }

    /// How many reads of the organisation's chain of keys have reached the service.
    fn authority_requests(&self) -> usize {
        self.served.web().requests_to(&format!(
            "/api/account/organisations/{}/policy-authority",
            self.fixture.organisation.organisation_id
        ))
    }

    /// Returns when the organisation's service has had `count` lease requests in all.
    async fn until_lease_requests(&self, count: usize) {
        tokio::time::timeout(
            WATCHDOG,
            self.served
                .web()
                .requests_reach(&lease_path(&self.fixture), count),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the service had {} lease requests, not {count}",
                self.lease_requests()
            )
        });
    }

    /// The next lease request the service gets is refused as `moment` says.
    fn refuses_the_next_lease(&self, moment: Moment) {
        self.refuses_the_lease_request(1, moment);
    }

    /// The `nth` lease request the service gets from now on is refused as `moment` says.
    fn refuses_the_lease_request(&self, nth: u32, moment: Moment) {
        let path: &'static str = Box::leak(lease_path(&self.fixture).into_boxed_str());
        self.served.web().fail(path, nth, moment);
    }

    /// How many routes the host has recorded for the actions it was asked to take: one row for each
    /// mutation that reached it, a presentation of a lease included, which the host never removes.
    fn recorded_actions(&self) -> usize {
        let registry = rusqlite::Connection::open_with_flags(
            self.fixture.host.registry_database(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("opens the registry");
        let rows: i64 = registry
            .query_row("SELECT COUNT(*) FROM network_actions", [], |row| row.get(0))
            .expect("counts the routes");
        usize::try_from(rows).expect("a count")
    }

    /// The next read of the organisation's chain of keys the service gets is refused as `moment`
    /// says.
    fn refuses_the_next_chain(&self, moment: Moment) {
        let path: &'static str = Box::leak(
            format!(
                "/api/account/organisations/{}/policy-authority",
                self.fixture.organisation.organisation_id
            )
            .into_boxed_str(),
        );
        self.served.web().fail(path, 1, moment);
    }

    /// A plain host this device pairs with now, returned to be kept running.
    async fn pairs_another_host(&self) -> Host {
        let owner = DeviceKeys::generate().expect("keys");
        let other = Host::start(&owner).await;
        pair_under(&self.phone, &other, &owner, proposal(SERVED)).await;
        other
    }

    /// The application is told to use another host, a plain one this device pairs with now, so that
    /// the member host is one it only visits. The other host is returned to be kept running.
    async fn uses_another_host(&self) -> Host {
        let other = self.pairs_another_host().await;
        let listed = self
            .companion()
            .call("pairing_view", json!({}))
            .expect("the pairing screen");
        let environment = other.environment_id.to_string();
        // The rows carry no environment, so the other host is found by choosing each and asking
        // where the connection went.
        for row in listed["hosts"].as_array().expect("the paired hosts") {
            let used = self
                .companion()
                .call(
                    "hosts_use",
                    json!({ "reference": row["reference"].as_str().expect("a reference") }),
                )
                .expect("the application uses the host");
            if used["environment_id"] == environment.as_str() {
                assert_eq!(used["connected"], true, "{used}");
                return other;
            }
        }
        panic!("the other host is among the hosts paired");
    }

    /// The reference the inbox names the member host by.
    fn member_reference(&self) -> String {
        let device = self.companion().device();
        let member = device
            .pairing()
            .hosts
            .list()
            .expect("the paired hosts")
            .into_iter()
            .find(|host| host.proposed_grant.organisation.as_ref().is_some())
            .expect("the member host is paired");
        companion_tauri::device::hosts::reference_of(&member)
    }

    /// The row the inbox shows for the member host when the device visits it, as it does a host it
    /// is not using.
    async fn inbox_of(&self, desk: &Arc<InboxDesk>) -> Found {
        let device = self.companion().device();
        let mut rows = desk.visit(&device).await.expect("the lists are read").hosts;
        assert_eq!(rows.len(), 1, "the member host is the one host visited");
        Found::of(desk, rows.remove(0))
    }

    /// The device reads the host, as a page does.
    fn reads(&self) -> Result<serde_json::Value, serde_json::Value> {
        self.companion().call("host_info", json!({}))
    }

    /// The device makes a connection to the host of its own, beside the application's, as the
    /// settings listing and the owner's confirmations do.
    async fn dials(&self) -> Result<Session, LinkError> {
        let device = self.companion().device();
        let pairing = device.pairing();
        let host = pairing
            .hosts
            .list()
            .expect("the paired hosts")
            .into_iter()
            .next()
            .expect("a paired host");
        let identity = pairing.paired_identity_for(&host);
        tokio::time::timeout(
            WATCHDOG,
            pairing.link.connect_paired(&host.credentials(), &identity),
        )
        .await
        .expect("the connection ends one way or the other")
    }

    /// The device visits the host, as it does a host it is not using: a connection of its own, which
    /// a hold on the application's own connections lets through.
    async fn visits(&self) -> Result<Session, LinkError> {
        let device = self.companion().device();
        let pairing = device.pairing();
        let host = pairing
            .hosts
            .list()
            .expect("the paired hosts")
            .into_iter()
            .next()
            .expect("a paired host");
        let identity = pairing.paired_identity_for(&host);
        tokio::time::timeout(
            WATCHDOG,
            support::as_a_visit(pairing.link.connect_paired(&host.credentials(), &identity)),
        )
        .await
        .expect("the visit ends one way or the other")
    }

    /// The application stops reconnecting to the host: its attempts are held at the link from now
    /// on, and this returns once one is held, so that none is under way. The application reconnects
    /// on a backoff of its own, and an attempt of its that falls inside a connection of the case's
    /// presents beside it and asks the service for a lease beside it, so a case that counts what the
    /// service is asked makes its connections as visits after this, which are not held.
    async fn holds_the_application_back(&self) {
        self.control.hold_own();
        tokio::time::timeout(WATCHDOG, async {
            while self.control.held() == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the application's next attempt to reconnect is held");
    }

    /// The reference the pairing screen lists the host under.
    fn the_host(&self) -> String {
        self.companion()
            .call("pairing_view", json!({}))
            .expect("the pairing screen")["hosts"][0]["reference"]
            .as_str()
            .expect("a reference to the host")
            .to_owned()
    }

    /// The person signs out and signs in as `account`, a member the account system knows.
    async fn signs_in_as(&self, account: &str) {
        account_system_knows(&self.served, account);
        self.signing.admits(account);
        let _ = self
            .tokens
            .sign_out(|| Ok::<(), std::convert::Infallible>(()))
            .await;
        self.tokens
            .keep(grant_of(account), "a-nonce", || Some(()))
            .await
            .answer
            .expect("the person signs in");
    }

    /// The person signs in as `account`, a member the account system knows, over the sign-in that
    /// is held: one change from the first account to the second, with no sign-out between.
    async fn switches_to(&self, account: &str) {
        account_system_knows(&self.served, account);
        self.signing.admits(account);
        self.tokens
            .keep(grant_of(account), "a-nonce", || Some(()))
            .await
            .answer
            .expect("the person switches accounts");
    }

    /// Waits until a standing event for `opening` that `wanted` accepts has reached the page, and
    /// returns what it says.
    async fn standing_where(
        &self,
        opening: &str,
        wanted: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let standing_of =
            |text: &str| -> serde_json::Value { serde_json::from_str(text).expect("an event") };
        tokio::time::timeout(WATCHDOG, async {
            let text = self
                .companion()
                .standing
                .text_where(|text| {
                    let event = standing_of(text);
                    event["opening"] == opening && wanted(&event["standing"])
                })
                .await;
            standing_of(&text)["standing"].clone()
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the page was not told what was waited for of {opening}: {:?}",
                self.companion().standing.texts()
            )
        })
    }

    /// The device asked the host a question on a fresh connection and was not answered.
    async fn until_a_question_goes_unanswered(&self) {
        tokio::time::timeout(WATCHDOG, async {
            while self.control.statuses_failed() == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the device asks on a fresh connection after the approval");
    }

    /// Waits until a connection to the host has presented a lease or a second connection to it has
    /// been asked for. A device that recovers as the device it became presents the lease on the
    /// connection it recovers with, which is the first it makes to the host.
    async fn until_the_recovery_has_connected(&self) {
        tokio::time::timeout(WATCHDOG, async {
            while self.control.presented() == 0 && self.control.asked() < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the device connects to the host as the device it became");
    }

    /// The host stops and starts again on its tree, where it was.
    async fn restarted(self) -> Self {
        Self {
            fixture: self.fixture.restart().await,
            ..self
        }
    }
}

/// A device that is signed in as the account `ACCOUNT`, whose waits are held.
async fn signed_in_phone(
    fixture: &Fixture,
    served: &Served,
    waits: &Arc<HeldWaits>,
    control: &Arc<LinkControl>,
    keys: Option<&DeviceKeys>,
    ceremony: Arc<dyn Ceremony>,
) -> (Phone, Arc<SignedInAccount>) {
    let origin = kr_protocol::service::GatewayOrigin::new(served.origin()).expect("an origin");
    let http = HttpService::with(
        origin.clone(),
        HttpDeadlines::default(),
        managed_response_limits(),
    )
    .expect("a transport to the account system");
    let service: Arc<dyn AccountService> = Arc::new(ManagedAccountService::at_origin(
        served.origin(),
        Arc::new(http),
    ));
    let tokens = Arc::new(SignedInAccount::at_origin(
        served.origin(),
        Arc::clone(&service),
        Arc::new(MemoryStore::new()),
        Client::Mobile,
    ));
    tokens
        .keep(grant_of(ACCOUNT), "a-nonce", || Some(()))
        .await
        .answer
        .expect("the device signs in");
    let deletion = companion_tauri::account::deletion::never_deleting(&origin, &tokens);
    let account = Arc::new(Account::new(
        Arc::clone(&tokens),
        service,
        origin,
        Arc::new(NoCarrier),
        Arc::new(|_| {}),
        deletion,
        Arc::new(companion_tauri::machines::Undescribed),
    ));
    let desk = {
        let account = Arc::clone(&account);
        LeaseDesk::new(
            Arc::new(move || {
                let account = Arc::clone(&account);
                Box::pin(async move { Some(account) })
            }),
            Arc::clone(waits) as Arc<dyn LeaseTimer>,
        )
    };
    let data = tempfile::tempdir().expect("a directory");
    let secrets: Arc<dyn kr_crypto::store::SecretStore> = Arc::new(MemoryStore::new());
    if let Some(keys) = keys {
        kr_crypto::store::store_device_keys(&*secrets, "device", keys)
            .expect("the owner's keys are kept");
    }
    let room: Arc<dyn kr_client::pairing::candidate::CandidateRoom> =
        Arc::new(fixture.host.room.clone());
    let paste = StubIntake::holding("", false);
    let mut device = parts(Arc::clone(&secrets), Arc::clone(&room));
    device.leases = Some(desk);
    govern(&mut device, control);
    let companion = Companion::start_with_voice(
        data.path(),
        device,
        ceremony,
        Arc::clone(&paste) as Arc<dyn companion_tauri::pairing::IntakePlatform>,
        companion_tauri::voice::Calls::absent(),
        AccountSlot::ready(account),
    );
    let phone = Phone {
        companion,
        paste,
        secrets,
        room,
        data,
    };
    (phone, tokens)
}

/// KR-REQ-17.53: a device whose grant answers to an organisation is refused everything until the
/// host holds the lease its organisation signed for it, so it presents the lease before it reads
/// anything of the host, and the host then serves it. It asks for the next lease on the interval
/// the service advised, five minutes, and the host holds the newer one each time, so the device is
/// served for longer than any one lease lasts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_connects_by_presenting_its_lease_first_and_keeps_it_on_the_advised_interval() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.reads()
        .expect("the host serves the device under its lease");

    // The device presented a lease to confirm its pairing and presented it again to open its
    // connection, each before it asked the host anything, and the host holds the newest.
    let connected = rig.signing.issued();
    let newest = connected.last().expect("a lease was asked for to connect");
    assert_eq!(
        rig.host_holds().await,
        Some((
            newest.payload.issued_at_ms.get(),
            newest.payload.expires_at_ms.get()
        )),
        "the host holds the lease the organisation signed"
    );

    // The device asks to wait the interval the service advised before it asks again.
    rig.waits.until_asked(1).await;
    assert_eq!(rig.waits.asked_for(), [Duration::from_secs(300)]);

    // Four intervals of five minutes pass. Each time the wait is over, the device has asked again
    // and the host holds a lease issued after the one before it.
    for round in 1..=4_usize {
        rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
        rig.waits.passes();
        rig.waits.until_asked(round + 1).await;
        let issued = rig.signing.issued();
        assert_eq!(issued.len(), connected.len() + round, "round {round}");
        let newest = issued.last().expect("a lease");
        assert_eq!(
            rig.host_holds().await,
            Some((
                newest.payload.issued_at_ms.get(),
                newest.payload.expires_at_ms.get()
            )),
            "round {round}: the host holds the newest lease"
        );
    }
    assert_eq!(rig.lease_requests(), connected.len() + 4);
    assert!(
        newest_of(&connected) < rig.fixture.now(),
        "the lease the device connected with ended on the host's clock long ago"
    );
    rig.reads()
        .expect("the device is served after the lease it connected with ended");
}

/// When the newest of these leases ends, in UTC milliseconds.
fn newest_of(leases: &[MembershipLease]) -> u64 {
    leases
        .iter()
        .map(|lease| lease.payload.expires_at_ms.get())
        .max()
        .expect("a lease")
}

/// KR-REQ-17.53: no lease survives a host's restart, so a device that connects again presents
/// first, before the host will say anything to it, and is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_whose_host_restarted_presents_first_again_and_is_served() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let before = rig.signing.issued().len();

    let rig = rig.restarted().await;
    rig.until_lease_requests(before + 1).await;
    rig.connection(true).await;
    rig.reads().expect("the restarted host serves the device");
    let issued = rig.signing.issued();
    let newest = issued.last().expect("a lease");
    assert_eq!(
        rig.host_holds().await,
        Some((
            newest.payload.issued_at_ms.get(),
            newest.payload.expires_at_ms.get()
        )),
        "the restarted host holds the lease the device presented"
    );
}

/// KR-REQ-17.53: a lease signed by a key revision the host has not followed is accepted with the
/// chain that brings the revision in, so the device carries the chain beside the lease when the
/// organisation rotated its key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_signed_by_a_key_the_host_has_not_followed_travels_with_the_chain() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let before = rig.signing.issued().len();

    // The organisation rotates after the lease the host holds was issued, so nothing the host
    // holds is signed by a key that has been retired.
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    assert_eq!(rig.signing.rotates(), 3);
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    rig.waits.passes();
    rig.waits.until_asked(2).await;

    let issued = rig.signing.issued();
    assert_eq!(issued.len(), before + 1);
    let newest = issued.last().expect("a lease");
    assert_eq!(newest.payload.key_revision.get(), 3);
    assert_eq!(
        rig.host_holds().await,
        Some((
            newest.payload.issued_at_ms.get(),
            newest.payload.expires_at_ms.get()
        )),
        "the host holds a lease signed by a key it learned of from the chain beside it"
    );
    rig.reads().expect("the device is served under the new key");
}

/// KR-REQ-17.53: an organisation that removes a member issues it no more leases, and the device is
/// told that its account is not a member rather than retried at the service: the connection ends
/// with that reason, and the application then reaches nothing of the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_the_organisation_removes_is_told_so() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;

    rig.signing.removes(ACCOUNT);
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.waits.passes();
    let ended = rig.connection(false).await;
    assert!(
        ended["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("not a member")),
        "the device says why: {ended}"
    );
    let refused = rig
        .reads()
        .expect_err("a connection that ended answers nothing");
    assert_eq!(
        refused["code"], "HOST_NOT_CONFIGURED",
        "the application has no connection to read the host through: {refused}"
    );
}

/// KR-REQ-17.53: the lease is kept for as long as the application's connection to the host is, and
/// no longer. A person who forgets the host, or chooses another, ends the connection, and the
/// device then asks the organisation's service for nothing more for that host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_the_person_forgets_is_no_longer_kept() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();

    rig.companion()
        .call("hosts_forget", json!({ "reference": rig.the_host() }))
        .expect("the person forgets the host");
    rig.waits.until_abandoned(1).await;

    assert_eq!(
        rig.lease_requests(),
        requests,
        "nothing asks for a lease for a host the person forgot"
    );
}

/// KR-REQ-17.53: a device that is not signed in cannot ask for a lease, and the person is told to
/// sign in, not that the app will try again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_is_signed_out_is_told_to_sign_in() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;

    let _ = rig
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;
    rig.waits.passes();

    let ended = rig.down_because("sign in").await;
    assert!(
        ended["reason"]
            .as_str()
            .is_some_and(|reason| !reason.contains("asks again")),
        "the device does not promise to try again: {ended}"
    );
}

/// KR-REQ-17.53: a stop that only a person or an administrator can mend is not asked about again by
/// every connection the device makes, until the time it is held for has passed. The application reconnects every few seconds, and the
/// organisation's service allows an account a hundred and twenty lease requests an hour, so a
/// device the organisation removed would otherwise use the allowance of its account's other
/// devices. The application's own reconnect is held once the stop is told, and the case's
/// connections are visits, so that the connections that ask are the case's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_needs_a_person_is_not_asked_again_by_every_connection() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;

    rig.signing.removes(ACCOUNT);
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.waits.passes();
    rig.down_because("not a member").await;
    rig.holds_the_application_back().await;
    let requests = rig.lease_requests();

    let mut said = Vec::new();
    for _ in 0..3 {
        let refused = rig
            .visits()
            .await
            .expect_err("a device the organisation removed gets no connection");
        said.push(refused.to_string());
    }
    assert_eq!(
        rig.lease_requests(),
        requests,
        "no connection asks the service again after it said the account is not a member"
    );
    for said in said {
        assert!(said.contains("not a member"), "{said}");
        assert!(
            !said.contains("the host refused"),
            "the organisation's word is not the host's: {said}"
        );
    }

    // Once the time it is held for has passed, a connection asks again, in case the organisation
    // took the member back.
    rig.signing.admits(ACCOUNT);
    rig.waits.time_passes(Duration::from_secs(5 * 60 + 1));
    rig.visits().await.expect("the member is a member again");
    assert!(rig.lease_requests() > requests, "the service was asked");
}

/// KR-REQ-17.53: a service that asks the device to wait an hour is not waited out inside a
/// connection that is given twenty seconds: the connection says what the service asked for, at
/// once, and the device asks no sooner than it was told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_asks_for_a_long_wait_is_not_waited_out_in_a_connection() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    // The host forgets the lease when it restarts, so the next connection needs the service, which
    // asks for an hour.
    rig.refuses_the_next_lease(Moment::Refuse {
        status: 429,
        code: "RATE_LIMITED",
        retry_after_seconds: Some(3600),
    });
    let rig = rig.restarted().await;

    let told = rig.down_because("wait").await;
    let requests = rig.lease_requests();
    let refused = rig.dials().await.expect_err("no connection is made");
    assert!(refused.to_string().contains("wait"), "{told}");
    assert_eq!(
        rig.lease_requests(),
        requests,
        "no connection asks before the hour is over"
    );
    assert_eq!(
        rig.waits.asked_for(),
        [Duration::from_secs(300)],
        "no connection holds an hour-long wait"
    );
}

/// KR-REQ-17.53: whatever a failure is, the device asks for a lease no oftener than once a minute
/// while it keeps one: a service that names no delay, or names none worth waiting, does not make
/// the device a loop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_is_asked_for_no_oftener_than_the_shortest_refresh() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;

    rig.refuses_the_next_lease(Moment::Refuse {
        status: 429,
        code: "RATE_LIMITED",
        retry_after_seconds: Some(0),
    });
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.waits.passes();
    rig.waits.until_asked(2).await;
    rig.refuses_the_next_lease(Moment::Refuse {
        status: 503,
        code: "SERVICE_UNAVAILABLE",
        retry_after_seconds: None,
    });
    rig.waits.passes();
    rig.waits.until_asked(3).await;
    rig.waits.passes();
    rig.waits.until_asked(4).await;

    let asked = rig.waits.asked_for();
    for (round, wait) in asked[1..3].iter().enumerate() {
        assert!(
            *wait >= Duration::from_secs(60),
            "wait {} was {wait:?}",
            round + 1
        );
    }
    assert_eq!(
        asked[3],
        Duration::from_secs(300),
        "a lease was got in the end"
    );
}

/// KR-REQ-17.53: a chain the host will not take is not asked about for ever. The device tries a few
/// times, in case the cause is time, and then stops and says the host refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chain_the_host_will_not_take_ends_the_keeper_after_a_few_tries() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();
    let chains = rig.authority_requests();

    // A newer key makes the next lease travel with the chain, and the chain is not this
    // organisation's.
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    assert_eq!(rig.signing.rotates(), 3);
    rig.signing.gives_a_chain_the_host_cannot_take();
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    rig.waits.passes();
    for tried in 2..=3 {
        rig.waits.until_asked(tried).await;
        rig.waits.passes();
    }

    rig.down_because("refused").await;
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "the lease the host would not take with that chain was presented again, not asked for again"
    );
    assert_eq!(
        rig.authority_requests(),
        chains + 3,
        "the device read the chain three times and stopped"
    );
}

/// KR-REQ-17.53: a connection made beside the application's own presents the lease the device
/// already holds, and the device asks the organisation's service for another only when the host
/// refuses the one it holds, as it does once the lease has ended on the host's clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_connection_presents_the_lease_the_device_holds_and_asks_only_when_the_host_refuses_it()
 {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();

    let beside = rig
        .dials()
        .await
        .expect("a connection beside the application's");
    read_host_info(&beside)
        .await
        .expect("the host serves the connection under the lease the device holds");
    assert_eq!(
        rig.lease_requests(),
        requests,
        "the lease it holds is presented again"
    );

    // The lease ends on the host's clock while the application's refresh is still waiting.
    rig.fixture.pass_wall(Duration::from_millis(20 * MINUTE_MS));
    let after = rig
        .dials()
        .await
        .expect("a connection once the lease has ended");
    read_host_info(&after)
        .await
        .expect("the host serves the connection under the lease it was given in its place");
    assert!(rig.lease_requests() > requests, "a new lease was asked for");
}

/// KR-REQ-17.53: the service can turn back a token the device thinks is good, since a token ends in
/// transit or on a clock that runs behind, and the person has done nothing wrong. The device
/// replaces the token once and asks again, and goes on keeping the lease without a word to anyone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_the_service_turns_back_is_replaced_once_and_the_keeper_goes_on() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let refreshed = rig.served.web().token_refreshes();

    rig.served.web().expire_token(TOKEN);
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.waits.passes();
    rig.waits.until_asked(2).await;

    assert_eq!(rig.served.web().token_refreshes(), refreshed + 1);
    assert_eq!(
        rig.waits.asked_for()[1],
        Duration::from_secs(300),
        "the lease was got and the next refresh is five minutes off"
    );
    rig.connection(true).await;
    rig.reads().expect("the host serves the device");
}

/// KR-REQ-17.53: the lease the device holds, and a stop it remembers, are the account's that asked.
/// The application keeps one account object, whoever is signed in to it, so a person who signs in
/// as another member is not served under the lease of the one before, and is not told what the one
/// before was told. The application's own reconnect is held once the first account's stop is told,
/// and the case's connections are visits, so that the connections that ask are the case's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_and_a_stop_belong_to_the_account_that_asked() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;

    // The first account is removed: its stop is remembered.
    rig.signing.removes(ACCOUNT);
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.waits.passes();
    rig.down_because("not a member").await;
    rig.holds_the_application_back().await;
    let removed = rig
        .visits()
        .await
        .expect_err("the removed account is not served");
    assert!(removed.to_string().contains("not a member"), "{removed}");
    let requests = rig.lease_requests();

    // Another member signs in. The host has bound this device to the first account, and says so.
    rig.signs_in_as("bea").await;
    let other = rig
        .visits()
        .await
        .expect_err("the host binds the device to the first");
    assert!(
        other.to_string().contains("account_mismatch"),
        "the second account was asked about afresh, and the host's rule is named: {other}"
    );
    assert_eq!(rig.lease_requests(), requests + 1);
}

/// KR-REQ-17.53: a delay the service names holds every connection, the application's own refresh
/// and the ones made beside it, until it is over. A lease the host refuses after a restart is not
/// asked for in the meantime.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delay_the_service_names_binds_every_connection_until_it_is_over() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;

    // The refresh is told to wait an hour.
    rig.refuses_the_next_lease(Moment::Refuse {
        status: 429,
        code: "RATE_LIMITED",
        retry_after_seconds: Some(3600),
    });
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.waits.passes();
    rig.waits.until_asked(2).await;
    let requests = rig.lease_requests();

    // The host restarts and forgets the lease it held; a connection beside the application's needs
    // a new one, and the service has said when it may be asked.
    let rig = rig.restarted().await;
    let told = rig
        .dials()
        .await
        .expect_err("the service asked this device to wait");
    assert!(told.to_string().contains("wait"), "{told}");
    assert_eq!(
        rig.lease_requests(),
        requests,
        "nothing was sent before the hour was over"
    );
}

/// KR-REQ-17.53: a lease the service has just signed that the host refuses as ended is not a lease
/// to ask for again at once: the host's clock and the service's differ, and every new lease is
/// refused the same way. The device tries a few times, says which rule the host named, and sends the
/// service nothing more for a while, however many connections ask.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_the_host_refuses_as_ended_the_moment_it_is_signed_is_not_asked_for_again_and_again()
 {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();

    rig.signing
        .runs_behind(Duration::from_millis(30 * MINUTE_MS));
    let rig = rig.restarted().await;
    for tried in 2..=3 {
        rig.waits.until_asked(tried).await;
        rig.waits.passes();
    }
    rig.down_because("expired").await;
    assert_eq!(
        rig.lease_requests(),
        requests + 3,
        "three leases were asked for, each refused, and the device stopped"
    );

    let refused = rig.dials().await.expect_err("the host refuses every lease");
    assert!(refused.to_string().contains("expired"), "{refused}");
    assert_eq!(
        rig.lease_requests(),
        requests + 3,
        "a stop that is held sends nothing"
    );
}

/// KR-REQ-19.08: a member's host that holds as many connections from the device as it allows
/// refuses the new one at admission, before the lease is presented, and that refusal is what the
/// connection not being opened says: the host cannot take another connection for now. It is not
/// told as the organisation's service failing to give the device a lease, which it is not, and it
/// does not wait out the presentation's own retries.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_host_at_its_bound_is_told_as_full_and_not_as_a_failed_lease() {
    use companion_tauri::connection::Unopened;

    let rig = Rig::start().await;
    rig.connection(true).await;
    let requests = rig.lease_requests();

    rig.control
        .refuse_the_connection(Some(ErrorCode::ResourceUnavailable));
    let refused = rig
        .dials()
        .await
        .expect_err("the host refused the connection");
    let cause = Unopened::of_link(refused);
    assert!(
        matches!(cause, Unopened::HostFull),
        "the host's bound, and not a lease that could not be given: {cause:?}"
    );
    assert_eq!(
        rig.lease_requests(),
        requests,
        "the lease was not asked for again on a connection the host refused"
    );

    // The host refuses the connection for another reason: not its bound, so the connection is as
    // good as lost, with the host's own words as the reason.
    rig.control
        .refuse_the_connection(Some(ErrorCode::PermissionDenied));
    let refused = rig
        .dials()
        .await
        .expect_err("the host refused the connection");
    let cause = Unopened::of_link(refused);
    assert!(
        cause.for_now() && !matches!(cause, Unopened::HostFull),
        "a refusal of the connection at admission for another reason is a connection lost: {cause:?}"
    );
    assert_eq!(cause.into_error().code, ErrorCode::ResourceUnavailable);
}

/// KR-REQ-19.08: a member's host that refuses the connection at admission is told as that refusal
/// whichever way the lease's keeper stops, and not only when it stops after it has asked the host to
/// take the lease. A device with no lease that the host can take asks the organisation's service for
/// one, and the service answers nothing: the keeper stops, having asked the host nothing, and the
/// refusal that the connection holds is what the connection not being opened says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_host_at_its_bound_is_told_as_full_when_the_keeper_stops_before_it_presents() {
    use companion_tauri::connection::Unopened;

    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();

    // The lease the device holds is too short to present again, so a lease is asked for, and the
    // service answers nothing, while the host refuses the connection for its bound.
    rig.waits.time_passes(Duration::from_secs(14 * 60 + 30));
    rig.refuses_the_next_lease(Moment::Hold);
    rig.control
        .refuse_the_connection(Some(ErrorCode::ResourceUnavailable));
    let refused = rig
        .dials()
        .await
        .expect_err("the host refused the connection");
    let cause = Unopened::of_link(refused);
    assert!(
        matches!(cause, Unopened::HostFull),
        "the host's bound, and not a lease that could not be given: {cause:?}"
    );
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "the service was asked once"
    );
    rig.served.web().release_held();
}

/// KR-REQ-17.53: a visit to a paired host, which the application makes to read a host it is not
/// using, is a connection of the device like any other, and the host refuses it every method until
/// it holds the device's lease. So a visit presents the lease first, and is served. The
/// application's own connections to the host are held, so that nothing but the visit can have
/// presented one after the host restarted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visit_to_a_host_that_holds_no_lease_presents_one_first() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();

    rig.control.hold_own();
    let rig = rig.restarted().await;

    let visit = rig.visits().await.expect("a visit to the host");
    read_host_info(&visit)
        .await
        .expect("the host serves a visit that presented the device's lease");
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "the visit asked for the lease the host had forgotten"
    );
}

/// KR-REQ-17.53: a lease the service signs for one account is not presented for another. A lease
/// that arrives after another member signed in on the device is the first member's, and the host
/// binds the device to the first member and would take it: it is not presented, and the connection
/// asks again as the member who is signed in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_that_arrives_after_the_account_changed_is_not_presented() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();

    // The host forgets its lease when it restarts, so the application asks the organisation's
    // service for one as it reconnects, and the service takes its time over the answer.
    let held_before = rig.host_holds().await;
    rig.refuses_the_next_lease(Moment::Gate);
    let rig = rig.restarted().await;
    rig.until_lease_requests(requests + 1).await;
    rig.signs_in_as("bea").await;
    rig.served.web().release_held();

    // The device is Ada's to the host, which refuses Bea's lease by name, and that is what is told.
    let told = rig.down_because("account_mismatch").await;
    assert_eq!(told["connected"], false, "{told}");
    assert_eq!(
        rig.host_holds().await,
        held_before,
        "the lease that arrived was Ada's, and nothing presented it"
    );
}

/// KR-REQ-17.53: a member who signs out is out of the host at once. The connection that keeps the
/// member's lease ends when the account signs out, whatever the keeper is doing, and says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_out_ends_the_member_connection_at_once() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();

    // The refresh asks the service for a lease, which takes its time.
    rig.refuses_the_next_lease(Moment::Gate);
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.waits.passes();
    rig.until_lease_requests(requests + 1).await;

    let _ = rig
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;
    let ended = rig.down_because("sign in").await;
    assert_eq!(ended["connected"], false, "{ended}");
    rig.served.web().release_held();
}

/// KR-REQ-13.12: the connection state the page reads says that the host it is connected to is one
/// whose grant answers to an organisation. The account signed in decides whose uploads and drafts the
/// device shows on such a host and on no other, so the page follows the account's changes there only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_to_a_member_host_tells_the_page_so() {
    let rig = Rig::start().await;
    let state = rig.connection(true).await;
    assert_eq!(state["paired"], true, "{state}");
    assert_eq!(state["organisation"], true, "{state}");
}

/// KR-REQ-13.12: on a member host a command the page made under an account's mark is refused at its
/// entry once another account is signed in, before the page is told of the change, and so is a
/// command that carries no mark. The refusal is in the sign-in words, no file is made of the bytes
/// and the host is asked for nothing; a command under the account in force is not refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_stamped_with_an_earlier_account_or_with_none_is_refused_at_its_entry_on_a_member_host()
 {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let state = rig.companion().app.state::<companion_tauri::AppState>();
    let ada = state
        .account_of(true)
        .await
        .expect("an account is signed in")
        .expect("a mark")
        .to_hex();
    // The person signs in as another member. The connection to the host ends with the change, and
    // the page has not been told, so its commands still carry the earlier account's mark.
    rig.signs_in_as("grace").await;
    let grace = tokio::time::timeout(WATCHDOG, async {
        loop {
            if let Ok(Some(mark)) = state.account_of(true).await
                && mark.to_hex() != ada
            {
                return mark.to_hex();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the account in force is the new one");

    let key = kr_ipc::new_uuid().to_string();
    let bytes = vec![7_u8; 1000];
    let stamped = [
        ("kr-file-name", "a.bin"),
        ("kr-transfer-key", key.as_str()),
        ("kr-mark", ada.as_str()),
    ];
    let unstamped = [("kr-file-name", "a.bin"), ("kr-transfer-key", key.as_str())];
    let companion = rig.companion();
    let answers = [
        (
            "the bytes of a file under the earlier account's mark",
            companion.call_bytes("attachment_upload_bytes", bytes.clone(), &stamped),
        ),
        (
            "the bytes of a file with no mark",
            companion.call_bytes("attachment_upload_bytes", bytes.clone(), &unstamped),
        ),
        (
            "the open uploads under the earlier account's mark",
            companion.call("uploads_open", json!({ "mark": ada })),
        ),
        (
            "the open uploads with no mark",
            companion.call("uploads_open", json!({})),
        ),
        (
            "a cancel under the earlier account's mark",
            companion.call("upload_cancel", json!({ "transferKey": key, "mark": ada })),
        ),
        (
            "a cancel with no mark",
            companion.call("upload_cancel", json!({ "transferKey": key })),
        ),
    ];
    for (what, answer) in answers {
        let said = answer.err();
        assert!(
            said.as_ref().is_some_and(asks_to_sign_in),
            "{what} is refused in the sign-in words: {said:?}"
        );
    }
    assert_eq!(
        rig.control.sent(Method::UploadBegin),
        0,
        "the host was asked for nothing"
    );
    let kept = companion_tauri::open_transfers::kept_in(rig.phone.data.path());
    assert_eq!(
        std::fs::read_dir(&kept).map_or(0, Iterator::count),
        0,
        "no file was made of the bytes"
    );

    // A command under the account now in force is not refused as a sign-out.
    let read = companion.call("uploads_open", json!({ "mark": grace }));
    assert!(read.is_ok(), "the open uploads are read: {read:?}");
    let own = [
        ("kr-file-name", "a.bin"),
        ("kr-transfer-key", key.as_str()),
        ("kr-mark", grace.as_str()),
    ];
    let sent = companion.call_bytes("attachment_upload_bytes", bytes, &own);
    assert!(
        !sent.as_ref().err().is_some_and(asks_to_sign_in),
        "a file under the account in force is not refused as a sign-out: {sent:?}"
    );
}

/// KR-REQ-17.53: the inbox keeps its connection to a host that is not in use between passes, and
/// nothing keeps the lease of that host fresh. When the lease the host holds has ended, the next
/// pass presents the device's lease again over the connection it kept, asks the organisation's
/// service for a new one when the host refuses it, and reads the inbox, instead of showing a host
/// that is reachable as having refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_visit_is_given_the_lease_again_when_the_one_it_holds_has_ended() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _elsewhere = rig.uses_another_host().await;
    let desk = Arc::new(InboxDesk::default());
    let first = rig.inbox_of(&desk).await;
    assert_eq!(first.state, HostInboxState::Read, "{:?}", first.refusal);
    let requests = rig.lease_requests();

    // The lease the host holds ends on its clock, long before anything asks for another.
    rig.fixture.pass_wall(Duration::from_millis(20 * MINUTE_MS));
    let again = rig.inbox_of(&desk).await;
    assert_eq!(again.state, HostInboxState::Read, "{:?}", again.refusal);
    assert!(rig.lease_requests() > requests, "a new lease was asked for");
}

/// A member host the inbox keeps a visit to, read once. Five minutes have passed by the device's
/// clock, which is when the lease the host holds is due to be replaced, and by that clock the lease
/// has ten minutes left; the host's clock has not moved. The host in use, which the application was
/// told to use so that the member host is only visited, is returned to be kept running.
async fn visit_kept_with_its_lease_due() -> (Rig, Host, Arc<InboxDesk>) {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let elsewhere = rig.uses_another_host().await;
    let desk = Arc::new(InboxDesk::default());
    let first = rig.inbox_of(&desk).await;
    assert_eq!(first.state, HostInboxState::Read, "{:?}", first.refusal);
    rig.waits.time_passes(Duration::from_secs(5 * 60 + 1));
    (rig, elsewhere, desk)
}

/// KR-REQ-17.53: a kept visit that cannot replace its lease goes on while the lease the host holds
/// lasts, and the lease the service gave is presented once what stopped it has passed. The
/// organisation has rotated its key, so the new lease needs the chain of keys, and the request for
/// the chain fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_visit_goes_on_when_the_chain_for_its_new_lease_cannot_be_read() {
    let (rig, _elsewhere, desk) = visit_kept_with_its_lease_due().await;
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    assert_eq!(rig.signing.rotates(), 3);
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    let (held, requests, chains) = (
        rig.host_holds().await,
        rig.lease_requests(),
        rig.authority_requests(),
    );
    rig.refuses_the_next_chain(Moment::Refuse {
        status: 503,
        code: "SERVICE_UNAVAILABLE",
        retry_after_seconds: None,
    });

    let renewing = rig.inbox_of(&desk).await;
    assert_eq!(
        renewing.state,
        HostInboxState::Read,
        "{:?}",
        renewing.refusal
    );
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "a new lease was asked for"
    );
    assert_eq!(
        rig.authority_requests(),
        chains + 1,
        "its chain was refused"
    );
    assert_eq!(
        rig.host_holds().await,
        held,
        "the host holds the lease it held"
    );

    // What is held against the service ends, and the chain is read: the lease that was got is
    // presented and not asked for again.
    rig.waits.time_passes(Duration::from_secs(61));
    let renewed = rig.inbox_of(&desk).await;
    assert_eq!(renewed.state, HostInboxState::Read, "{:?}", renewed.refusal);
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "nothing more was asked for"
    );
    rig.host_holds_the_newest_lease().await;
}

/// KR-REQ-17.53: a kept visit goes on when the host refuses its new lease as not yet valid, which
/// time mends: the service's clock runs ahead of the host's. The host's clock reaches the moment the
/// lease was issued, and the lease that was got is presented.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_visit_goes_on_when_the_host_finds_its_new_lease_not_yet_valid() {
    let (rig, _elsewhere, desk) = visit_kept_with_its_lease_due().await;
    rig.signing.runs_ahead(Duration::from_secs(2 * 60));
    let (held, requests) = (rig.host_holds().await, rig.lease_requests());

    let renewing = rig.inbox_of(&desk).await;
    assert_eq!(
        renewing.state,
        HostInboxState::Read,
        "{:?}",
        renewing.refusal
    );
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "a new lease was asked for"
    );
    assert_eq!(
        rig.host_holds().await,
        held,
        "the host holds the lease it held"
    );

    rig.fixture.pass_wall(Duration::from_secs(3 * 60));
    rig.waits.time_passes(Duration::from_secs(61));
    let renewed = rig.inbox_of(&desk).await;
    assert_eq!(renewed.state, HostInboxState::Read, "{:?}", renewed.refusal);
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "nothing more was asked for"
    );
    rig.host_holds_the_newest_lease().await;
}

/// KR-REQ-17.53: a kept visit does not present again a new lease the host refused until what is
/// held against the service is over, however often the inbox passes: the host records each
/// presentation, refused or not, and never removes the row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_visit_presents_a_lease_the_host_refused_no_oftener_than_it_asks_the_service() {
    let (rig, _elsewhere, desk) = visit_kept_with_its_lease_due().await;
    rig.signing.runs_ahead(Duration::from_secs(2 * 60));
    let renewing = rig.inbox_of(&desk).await;
    assert_eq!(
        renewing.state,
        HostInboxState::Read,
        "{:?}",
        renewing.refusal
    );
    let (rows, requests) = (rig.recorded_actions(), rig.lease_requests());

    for _ in 0..4 {
        let pass = rig.inbox_of(&desk).await;
        assert_eq!(pass.state, HostInboxState::Read, "{:?}", pass.refusal);
    }
    assert_eq!(
        rig.recorded_actions(),
        rows,
        "a pass while the renewal is waited out writes no row"
    );
    assert_eq!(rig.lease_requests(), requests);
}

/// KR-REQ-17.53: a kept visit goes on when the host refuses its new lease as issued before the
/// signing key took over, which the service's clock being right again mends: the lease is dropped
/// and another is asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_visit_goes_on_when_the_host_finds_its_new_lease_issued_before_its_key_took_over() {
    let (rig, _elsewhere, desk) = visit_kept_with_its_lease_due().await;
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    assert_eq!(rig.signing.rotates(), 3);
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    // The first renewal brings the new key in, with its chain.
    let first = rig.inbox_of(&desk).await;
    assert_eq!(first.state, HostInboxState::Read, "{:?}", first.refusal);
    rig.host_holds_the_newest_lease().await;

    // Five minutes on, the service's clock runs behind the moment the key took over.
    rig.waits.time_passes(Duration::from_secs(5 * 60 + 1));
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.signing.runs_behind(Duration::from_secs(7 * 60));
    let (held, requests) = (rig.host_holds().await, rig.lease_requests());

    let renewing = rig.inbox_of(&desk).await;
    assert_eq!(
        renewing.state,
        HostInboxState::Read,
        "{:?}",
        renewing.refusal
    );
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "a new lease was asked for"
    );
    assert_eq!(
        rig.host_holds().await,
        held,
        "the host holds the lease it held"
    );

    rig.signing.runs_behind(Duration::ZERO);
    rig.waits.time_passes(Duration::from_secs(61));
    let renewed = rig.inbox_of(&desk).await;
    assert_eq!(renewed.state, HostInboxState::Read, "{:?}", renewed.refusal);
    assert_eq!(
        rig.lease_requests(),
        requests + 2,
        "the lease the host refused was dropped and another asked for"
    );
    rig.host_holds_the_newest_lease().await;
}

/// KR-REQ-17.53: a kept visit goes on when the host refuses its new lease because it distrusts its
/// clock, and the host still serves the lease it holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_visit_goes_on_when_the_host_distrusts_its_clock_at_the_new_lease() {
    let (rig, _elsewhere, desk) = visit_kept_with_its_lease_due().await;
    // The host's wall clock goes back by more than it allows, and the host finds out.
    rig.fixture.pass_wall(Duration::from_millis(2 * MINUTE_MS));
    assert!(rig.fixture.listed().await.clock_trusted);
    rig.fixture.moved.fetch_sub(10_000, Ordering::SeqCst);
    assert!(!rig.fixture.listed().await.clock_trusted);
    let (held, requests) = (rig.host_holds().await, rig.lease_requests());

    let renewing = rig.inbox_of(&desk).await;
    assert_eq!(
        renewing.state,
        HostInboxState::Read,
        "{:?}",
        renewing.refusal
    );
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "a new lease was asked for"
    );
    assert_eq!(
        rig.host_holds().await,
        held,
        "the host holds the lease it held"
    );
}

/// What native code sent the page for the `kind` of refusal on `surface`, from the golden file the
/// page's own cases read, so that both sides hold the same whole text.
fn golden_sent(surface: &str, kind: &str) -> serde_json::Value {
    let all: serde_json::Value =
        serde_json::from_str(include_str!("../../test/fixtures/capacity-refusals.json"))
            .expect("the golden file reads");
    all[surface][kind].clone()
}

/// What native code sent the page for the inbox's refusal `kind`.
fn inbox_sent(kind: &str) -> serde_json::Value {
    golden_sent("inbox", kind)
}

/// A row a pass answered with, and where the desk's owner says the contact with its host stands.
#[derive(Debug)]
struct Found {
    row: HostInbox,
    state: HostInboxState,
    refusal: Option<companion_tauri::error::CommandError>,
    since_ms: Option<u64>,
}

impl Found {
    fn of(desk: &InboxDesk, row: HostInbox) -> Self {
        let seen = desk.seen(&row);
        Self {
            row,
            state: seen.state,
            refusal: seen.refusal,
            since_ms: seen.since_ms,
        }
    }
}

impl std::ops::Deref for Found {
    type Target = HostInbox;

    fn deref(&self) -> &HostInbox {
        &self.row
    }
}

/// The failure the inbox's row holds, as the page is sent it: its code, its words and its action.
fn as_sent(row: &Found) -> serde_json::Value {
    let refusal = serde_json::to_value(row.refusal.as_ref().expect("the reason")).expect("a value");
    json!({
        "code": refusal["code"],
        "message": refusal["message"],
        "user_action": refusal["user_action"],
    })
}

/// The part of the golden file native code sends, without the page's text.
fn native_part(sent: &serde_json::Value) -> serde_json::Value {
    json!({
        "code": sent["code"],
        "message": sent["message"],
        "user_action": sent["user_action"],
    })
}

/// KR-REQ-17.53 and KR-REQ-17.48: a kept visit whose lease is due, which the service asks to wait
/// an hour for the next, is sent to the page as one sentence that says how long this device waits,
/// and asks nothing more of the page: the person never reads a second wait chosen by the code after
/// the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_visit_the_service_asks_to_wait_is_sent_with_its_own_wait_and_no_action_beside_it() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _elsewhere = rig.uses_another_host().await;
    let desk = Arc::new(InboxDesk::default());
    let first = rig.inbox_of(&desk).await;
    assert_eq!(first.state, HostInboxState::Read, "{:?}", first.refusal);

    // Less than the margin is left on the lease the host holds, so a wait the service asks for is
    // no longer one the lease lasts out.
    rig.waits.time_passes(Duration::from_secs(14 * 60 + 45));
    rig.refuses_the_next_lease(Moment::Refuse {
        status: 429,
        code: "RATE_LIMITED",
        retry_after_seconds: Some(3600),
    });
    let row = rig.inbox_of(&desk).await;
    assert_eq!(row.state, HostInboxState::Refused, "{row:?}");
    assert_eq!(as_sent(&row), native_part(&inbox_sent("lease_wait")));
}

/// KR-REQ-17.53 and KR-REQ-17.48: a visit that opens its own connection to a host whose service
/// has asked this device to wait an hour says that wait once, as a kept visit does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_visit_the_service_asks_to_wait_is_sent_with_its_own_wait_and_no_action_beside_it() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    rig.refuses_the_next_lease(Moment::Refuse {
        status: 429,
        code: "RATE_LIMITED",
        retry_after_seconds: Some(3600),
    });
    let rig = rig.restarted().await;
    // The application's own connection asks first and is told to wait; the visit then finds the
    // same stop held against the service.
    let _ = rig.down_because("wait").await;
    let _elsewhere = rig.uses_another_host().await;

    let row = rig.inbox_of(&Arc::new(InboxDesk::default())).await;
    assert_eq!(row.state, HostInboxState::Refused, "{row:?}");
    assert_eq!(as_sent(&row), native_part(&inbox_sent("lease_wait")));
}

/// KR-REQ-17.53 and KR-REQ-17.48: every stop of the lease reaches the page, by both routes of the
/// inbox (a kept visit presents again, a new visit opens its own connection), as its own words and
/// the one action it says: a stop whose words say their own next step asks nothing more, so the
/// person reads one instruction and never the same one twice. The golden file holds the whole
/// text of each stop's refusal; the page's own case reads the same file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_stop_of_the_lease_is_sent_to_the_inbox_as_its_own_words_and_its_own_action() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _elsewhere = rig.uses_another_host().await;
    let stops = [
        ("sign_in", LeaseStop::SignIn),
        ("token_refused", LeaseStop::TokenRefused),
        ("not_a_member", LeaseStop::NotAMember),
        ("refused", LeaseStop::Refused("bad_signature")),
        ("unusable", LeaseStop::Unusable),
        ("lease_wait", LeaseStop::Later(Duration::from_secs(3600))),
        ("unreachable", LeaseStop::Unreachable),
        ("account_changed", LeaseStop::AccountChanged),
        ("presenting", LeaseStop::Presenting),
    ];
    for (key, stop) in stops {
        let sent = native_part(&inbox_sent(key));

        // A new visit opens its own connection.
        rig.control.fail_presentation(Some(stop.clone()));
        let fresh = rig.inbox_of(&Arc::new(InboxDesk::default())).await;
        assert_eq!(fresh.state, HostInboxState::Refused, "{key}: {fresh:?}");
        assert_eq!(as_sent(&fresh), sent, "{key}: a new visit");

        // A kept visit presents again over the connection it keeps.
        rig.control.fail_presentation(None);
        let desk = Arc::new(InboxDesk::default());
        let first = rig.inbox_of(&desk).await;
        assert_eq!(
            first.state,
            HostInboxState::Read,
            "{key}: {:?}",
            first.refusal
        );
        rig.control.fail_presentation(Some(stop));
        let kept = rig.inbox_of(&desk).await;
        assert_eq!(kept.state, HostInboxState::Refused, "{key}: {kept:?}");
        assert_eq!(as_sent(&kept), sent, "{key}: a kept visit");
    }
    rig.control.fail_presentation(None);
}

/// KR-REQ-17.53 and KR-REQ-17.48: a session read after a sign-out is refused on the dial's route,
/// with the sentence that says to sign in again and with no line of the code's after it: the one
/// conversion of the stop carries the stop's action, and nothing falls back to the wait of a host
/// that did not answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_read_after_a_sign_out_is_sent_with_the_sign_in_words_and_no_action_beside_them()
{
    let rig = Rig::start_with(SERVED, 1).await;
    rig.connection(true).await;
    let _ = rig
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;

    let refused = rig
        .companion()
        .call(
            "session_agents",
            json!({ "sessionId": rig.session().to_string(), "opening": null }),
        )
        .expect_err("the read is refused");
    let sent = golden_sent("agent_page", "sign_in");
    assert_eq!(
        json!({
            "code": refused["code"],
            "message": refused["message"],
            "user_action": refused["user_action"],
        }),
        native_part(&sent)
    );
    rig.stop().await;
}

/// KR-REQ-17.53 and KR-REQ-17.48: a session read over a link of its own, which sends its first
/// request with no presentation of its own, is ended by the keeper's stop when the service has
/// asked this device to wait, and the page is sent the stop's words and the stop's action: one
/// sentence that says how long, and no wait of the code's after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_read_after_a_wait_stop_is_sent_with_its_own_wait_and_no_action_beside_it() {
    let rig = Rig::start_with(SERVED, 1).await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    // Another account signs in. Its keeper has taken no lease, and the service asks it to wait an
    // hour for the first.
    rig.refuses_the_next_lease(Moment::Refuse {
        status: 429,
        code: "RATE_LIMITED",
        retry_after_seconds: Some(3600),
    });
    rig.switches_to("bea").await;
    // The application's own connection asks first and is told to wait; the read then finds the same
    // stop held against the service.
    let _ = rig.down_because("wait").await;

    let refused = rig
        .companion()
        .call(
            "session_agents",
            json!({ "sessionId": rig.session().to_string(), "opening": null }),
        )
        .expect_err("the read is refused");
    let sent = golden_sent("agent_page", "lease_wait");
    assert_eq!(
        json!({
            "code": refused["code"],
            "message": refused["message"],
            "user_action": refused["user_action"],
        }),
        native_part(&sent)
    );
    rig.stop().await;
}

/// KR-REQ-17.53: a visit that cannot give the host the device's lease says why. A host that is
/// reachable is not out of contact because this device is signed out: the row shows the reason in
/// words, and no loss of contact is noted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visit_that_cannot_get_a_lease_says_why_and_is_not_out_of_contact() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _elsewhere = rig.uses_another_host().await;
    let _ = rig
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;

    let row = rig.inbox_of(&Arc::new(InboxDesk::default())).await;
    assert_eq!(row.state, HostInboxState::Refused, "{row:?}");
    assert_eq!(row.since_ms, None);
    let said = row.refusal.expect("the reason").message;
    assert!(said.contains("sign in"), "{said}");
}

/// KR-REQ-17.53: what was held against a sign-in is not held against the next one. The service
/// turns the device's sign-in back, which the device is told to mend and is not asked about again
/// meanwhile; the person signs in again, as the same account, and the next visit asks and is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_made_since_clears_what_was_held_against_the_account() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _elsewhere = rig.uses_another_host().await;
    let desk = Arc::new(InboxDesk::default());
    let first = rig.inbox_of(&desk).await;
    assert_eq!(first.state, HostInboxState::Read, "{:?}", first.refusal);

    // The lease the device holds is about to end by its own clock, and the service turns its token
    // back, even renewed.
    rig.waits.time_passes(Duration::from_secs(14 * 60));
    rig.refuses_the_next_lease(Moment::Refuse {
        status: 403,
        code: "REAUTHENTICATION_REQUIRED",
        retry_after_seconds: None,
    });
    let turned_back = rig.inbox_of(&desk).await;
    assert_eq!(turned_back.state, HostInboxState::Refused);
    let said = turned_back.refusal.expect("the reason").message;
    assert!(said.contains("does not take the sign-in"), "{said}");
    let requests = rig.lease_requests();
    let held = rig.inbox_of(&desk).await;
    assert_eq!(held.state, HostInboxState::Refused);
    assert_eq!(
        rig.lease_requests(),
        requests,
        "a stop that is held asks nothing"
    );

    rig.signs_in_as(ACCOUNT).await;
    let served = rig.inbox_of(&desk).await;
    assert_eq!(served.state, HostInboxState::Read, "{:?}", served.refusal);
    assert!(rig.lease_requests() > requests, "the new sign-in asked");
}

/// KR-REQ-17.53: the service's delay binds the request for the chain of keys as it binds the request
/// for a lease. A refresh that got a new lease and was told to wait an hour for the chain leaves
/// the lease cached, and a connection that reuses it asks the service for the chain no sooner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visit_does_not_ask_for_the_chain_of_keys_while_the_service_asks_for_a_wait() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let chains = rig.authority_requests();

    // The organisation rotates its key, so the next lease needs the chain, and the service refuses
    // the chain for an hour.
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    assert_eq!(rig.signing.rotates(), 3);
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    rig.refuses_the_next_chain(Moment::Refuse {
        status: 429,
        code: "RATE_LIMITED",
        retry_after_seconds: Some(3600),
    });
    rig.waits.passes();
    rig.waits.until_asked(2).await;
    assert_eq!(
        rig.authority_requests(),
        chains + 1,
        "the chain was refused"
    );

    let told = rig.dials().await.expect_err("the service asked for a wait");
    assert!(told.to_string().contains("wait"), "{told}");
    assert_eq!(
        rig.authority_requests(),
        chains + 1,
        "nothing asked for the chain while the hour ran"
    );
}

/// KR-REQ-17.53: a lease that is reused lasts until the first refresh of the connection that keeps
/// it. One with less left than that, and the margin, is replaced, so that a connection that
/// presents it is not left without a lease between its presentation and its first refresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reused_lease_lasts_until_the_first_refresh_of_the_connection_that_keeps_it() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();

    // By the device's clock the lease it holds has a minute left, which is the shortest a refresh
    // waits and so too little.
    rig.waits.time_passes(Duration::from_secs(14 * 60));
    let session = rig
        .dials()
        .await
        .expect("a connection beside the application's");
    read_host_info(&session)
        .await
        .expect("the host serves the connection");
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "a new lease was asked for"
    );
}

/// KR-REQ-17.53: a caller that cuts a presentation off while the service has not answered has not
/// been answered either, and the next presentation does not ask again at once: a service that
/// answers nothing is not sent a request from every pass of every caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_presentation_its_caller_cuts_off_while_the_service_is_silent_holds_the_service_off() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();

    // The lease the device holds is too short to present again, so a lease is asked for, and the
    // service answers nothing. The caller gives up on it the moment the request has arrived.
    rig.waits.time_passes(Duration::from_secs(14 * 60 + 30));
    rig.refuses_the_next_lease(Moment::Hold);
    tokio::select! {
        _ = rig.dials() => panic!("the service answered nothing"),
        () = rig.until_lease_requests(requests + 1) => {}
    }

    let told = rig.dials().await.expect_err("the service is held off");
    assert!(
        told.to_string().contains("did not give this device"),
        "{told}"
    );
    assert_eq!(rig.lease_requests(), requests + 1, "nothing asked again");
    rig.served.web().release_held();
}

/// KR-REQ-17.53: a connection lives only under the account it was opened under. When another
/// account signs in after the connection has presented its lease and before the application keeps
/// it, the connection ends at once and says so, and does not go on under the first account's lease
/// while the second account's keeper waits for its first request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_ends_when_another_account_signs_in_after_it_presented_and_before_it_is_kept()
{
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;

    // The host restarts, so the application presents the lease again as it reconnects, and the
    // connection is held the moment that is done.
    let presented = rig.control.presented();
    rig.control.hold_after_presenting();
    let rig = rig.restarted().await;
    rig.control.until_presented(presented + 1).await;
    rig.switches_to("bea").await;
    rig.control.hold_own();
    rig.control.release_presented();

    let ended = rig.down_because("changed").await;
    assert_eq!(ended["connected"], false, "{ended}");
}

/// KR-REQ-17.53: a visit reads a host only under the account it presented the lease for. When another
/// account signs in after the visit has presented and before it reads, the inbox shows the host as
/// having refused, in words, and reads nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visit_that_presented_for_one_account_reads_nothing_when_another_has_signed_in() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _elsewhere = rig.uses_another_host().await;
    let desk = Arc::new(InboxDesk::default());

    let presented = rig.control.presented();
    rig.control.hold_after_presenting();
    let (row, ()) = tokio::join!(rig.inbox_of(&desk), async {
        rig.control.until_presented(presented + 1).await;
        rig.switches_to("bea").await;
        rig.control.release_presented();
    });
    assert_eq!(row.state, HostInboxState::Refused, "{row:?}");
    assert!(
        row.result().is_none(),
        "nothing was read under the first account"
    );
    let said = row.refusal.expect("the reason").message;
    assert!(said.contains("changed"), "{said}");
}

/// KR-REQ-17.53: a visit that the inbox keeps presents the lease again only when the lease the host
/// holds is due to be replaced, so the passes it makes while the inbox shows write no row on the
/// host for each pass. When the lease is due, one pass asks for a new one and presents it, and the
/// passes after that write nothing again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_passes_on_a_kept_visit_write_no_row_each_on_the_host() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _elsewhere = rig.uses_another_host().await;
    let desk = Arc::new(InboxDesk::default());
    let first = rig.inbox_of(&desk).await;
    assert_eq!(first.state, HostInboxState::Read, "{:?}", first.refusal);
    let (rows, requests) = (rig.recorded_actions(), rig.lease_requests());

    for _ in 0..6 {
        let pass = rig.inbox_of(&desk).await;
        assert_eq!(pass.state, HostInboxState::Read, "{:?}", pass.refusal);
    }
    assert_eq!(
        rig.recorded_actions(),
        rows,
        "a pass on a kept visit whose lease is not due writes no row"
    );
    assert_eq!(rig.lease_requests(), requests);

    // Six minutes on, the lease the host holds is due to be replaced.
    rig.fixture.pass_wall(Duration::from_millis(6 * MINUTE_MS));
    rig.waits.time_passes(Duration::from_secs(6 * 60));
    for _ in 0..4 {
        let pass = rig.inbox_of(&desk).await;
        assert_eq!(pass.state, HostInboxState::Read, "{:?}", pass.refusal);
    }
    assert_eq!(
        rig.lease_requests(),
        requests + 1,
        "one new lease was asked for"
    );
    assert_eq!(rig.recorded_actions(), rows + 1, "and presented once");
}

/// KR-REQ-17.53: a request its caller gave up on holds the service off, and only the service: a
/// connection that opens after the one that was cut off presents the lease the device already holds
/// without asking. The task that keeps the application's connection is dropped, as it is when the
/// person chooses another host, while it asks for the next lease; choosing the host again is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_that_ends_under_a_refresh_does_not_stop_the_next_from_presenting_the_lease_the_device_holds()
 {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();
    let member = rig.the_host();

    // The refresh asks the service for the next lease, and the service answers nothing.
    rig.refuses_the_next_lease(Moment::Hold);
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.waits.passes();
    rig.until_lease_requests(requests + 1).await;

    // The person chooses another host, which ends the task and drops the request with it, and then
    // this one again: the host still holds the lease, and the device holds it too.
    let _elsewhere = rig.uses_another_host().await;
    let used = rig
        .companion()
        .call("hosts_use", json!({ "reference": member }))
        .expect("the application uses the host");
    assert_eq!(used["connected"], true, "{used}");
    rig.reads()
        .expect("the host serves the lease the device holds");
    assert_eq!(rig.lease_requests(), requests + 1, "nothing asked again");
    rig.served.web().release_held();
}

/// KR-REQ-17.53: the minute a request given up on holds the service off covers the requests of a
/// presentation that is already under way as well as those that begin later. Two connections ask for
/// a lease; the caller of one gives up; the other, which was waiting for its answer, gets its lease
/// and does not ask the service for the chain of keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_given_up_on_holds_back_the_chain_request_of_a_presentation_already_under_way() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let (requests, chains) = (rig.lease_requests(), rig.authority_requests());

    // The organisation rotates its key, so the next lease needs the chain beside it, and the lease
    // the device holds is too short to present again: each connection asks.
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    assert_eq!(rig.signing.rotates(), 3);
    rig.fixture.pass_wall(Duration::from_millis(MINUTE_MS));
    rig.waits.time_passes(Duration::from_secs(14 * 60 + 30));

    // The service is slow to answer both.
    rig.refuses_the_lease_request(1, Moment::Slow);
    rig.refuses_the_lease_request(2, Moment::Slow);
    let mut gives_up = Box::pin(rig.dials());
    let mut goes_on = Box::pin(rig.dials());
    tokio::select! {
        _ = &mut gives_up => panic!("the service holds the request"),
        _ = &mut goes_on => panic!("the service holds the request"),
        () = rig.until_lease_requests(requests + 2) => {}
    }
    drop(gives_up);
    rig.served.web().release_held();

    let told = goes_on
        .await
        .expect_err("the service is held off for the minute");
    assert!(
        told.to_string().contains("did not give this device"),
        "{told}"
    );
    assert_eq!(
        rig.authority_requests(),
        chains,
        "the chain was not asked for while the service was held off"
    );
}

/// KR-REQ-17.53: an owner device whose host cannot be given its lease is shown why, in the
/// lease's words, and is not shown as out of contact: the host was reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_that_cannot_get_its_lease_is_shown_why_and_is_not_out_of_contact() {
    let keys = DeviceKeys::generate().expect("keys");
    let owned = Host::start(&keys).await;
    let data = tempfile::tempdir().expect("a directory");
    let control = LinkControl::new();
    control.fail_presentation(Some(LeaseStop::SignIn));
    let device = support::owner_device_governed(&owned, &keys, data.path(), &control);
    let watcher = Owner::with_rates(
        Arc::clone(&device),
        Arc::new(NoOwner),
        Rates::PRODUCT,
        || {},
    );
    watcher.start();

    // The screen shows the host out of contact until the watcher's first visit has found it reached.
    let reached = tokio::time::timeout(WATCHDOG, async {
        while support::owned_host_in_contact(&device) != Some(true) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let screen = serde_json::to_value(device.view()).expect("the screen as the page gets it");
    let row = &screen["hosts"][0];
    assert!(
        reached.is_ok(),
        "the host was reached, and is shown so: {row}"
    );
    assert!(
        row["refusal"]
            .as_str()
            .is_some_and(|words| words.contains("sign in to your account")),
        "{row}"
    );
}

/// KR-REQ-17.53: a run of the push desk changes nothing on a member's host once the account its
/// connection was opened under has left. The registration comes back, another account signs in, and
/// the preview key is not sent: the host would take it under the lease of the account that left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_run_sends_its_changes_only_under_the_account_its_connection_was_opened_under() {
    use companion_tauri::push::{ConnectionRegistrar, LineStop, Reach, Registrar as _};

    let rig = Rig::start().await;
    rig.connection(true).await;
    let _elsewhere = rig.uses_another_host().await;
    let device = rig.companion().device();
    let host = device
        .pairing()
        .hosts
        .list()
        .expect("the paired hosts")
        .into_iter()
        .find(|host| host.proposed_grant.organisation.as_ref().is_some())
        .expect("the member host");
    let registrar = ConnectionRegistrar::new(Arc::clone(&device));
    let mut line = registrar
        .connect(&host, Reach::Visit)
        .await
        .expect("a line to the host");

    rig.switches_to("bea").await;
    let key = *device.identity().keys.notification_preview.public();
    let refused = line
        .update_preview_key(key, kr_protocol::ids::DeviceKeyRevision::new(1))
        .await
        .expect_err("the key is not sent for an account that has left");
    assert!(
        matches!(&refused, LineStop::Phone(words) if words.contains("changed")),
        "the phone stopped itself, in the lease's words: {refused:?}"
    );
}

/// The rights of a member who may type into a session's terminal.
const TYPING_RIGHTS: &[ActionRight] = &[
    ActionRight::SessionView,
    ActionRight::SessionClose,
    ActionRight::TerminalInput,
];

/// Opens `session` on the screen holding `opening`, as the page does, under the pairing.
fn open(
    companion: &Companion,
    session: SessionId,
    opening: &str,
) -> Result<serde_json::Value, serde_json::Value> {
    companion.call(
        "session_open",
        json!({
            "sessionId": session.to_string(),
            "grantId": null,
            "opening": opening,
        }),
    )
}

/// Whether a standing, or a refusal, says in its words that the account must sign in.
fn asks_to_sign_in(said: &serde_json::Value) -> bool {
    said["reason"]
        .as_str()
        .or_else(|| said["message"].as_str())
        .is_some_and(|words| words.contains("sign in"))
}

/// KR-REQ-17.53: a session link to a member's host belongs to the account it was opened under. The
/// link presents no lease of its own and rides on the lease the application's connection keeps, so
/// when the account signs out it ends with the account: the page is told, in the sign-in words, and
/// a screen opened afterwards is not served on the lease of the account that left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_link_to_a_member_host_closes_at_a_sign_out() {
    let rig = Rig::start_with(SERVED, 1).await;
    rig.connection(true).await;
    let session = rig.session();
    let standing = open(rig.companion(), session, "screen").expect("the session opens");
    assert_eq!(standing["state"], "open", "{standing}");

    let _ = rig
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;
    let lost = rig
        .standing_where("screen", |standing| standing["state"] == "reconnecting")
        .await;
    assert!(asks_to_sign_in(&lost), "{lost}");

    let again = open(rig.companion(), session, "second-screen").expect("the opening stands");
    assert_eq!(again["state"], "reconnecting", "{again}");
    assert!(asks_to_sign_in(&again), "{again}");
    rig.stop().await;
}

/// KR-REQ-17.53: a link that serves commands made outside a session screen is kept idle for a
/// while. A sign-out ends it as it ends every other, and the next command is told to sign in; the
/// idle link does not answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ambient_link_to_a_member_host_is_not_used_after_a_sign_out() {
    let rig = Rig::start_with(SERVED, 1).await;
    rig.connection(true).await;
    let session = rig.session();
    let read = || {
        rig.companion().call(
            "question_read",
            json!({ "params": {
                "session_id": session.to_string(),
                "question_id": null,
                "include_resolved": false,
            } }),
        )
    };
    read().expect("a link is opened beside the application's and answers");

    let _ = rig
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;
    let refused = read().expect_err("the link of the account that left answers nothing");
    assert!(asks_to_sign_in(&refused), "{refused}");
    rig.stop().await;
}

/// KR-REQ-17.53: a command that has reached the idle link when the account signs out is told to
/// sign in, as the next command is: the link was seen open, the send is refused because the account
/// has left, and the answer says why and not that the connection ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_on_an_ambient_link_when_the_account_signs_out_is_told_to_sign_in() {
    let rig = Rig::start_with(SERVED, 1).await;
    rig.connection(true).await;
    let session = rig.session();
    let params = json!({ "params": {
        "session_id": session.to_string(),
        "question_id": null,
        "include_resolved": false,
    } });
    rig.companion()
        .call("question_read", params.clone())
        .expect("a link is opened beside the application's and answers");

    rig.control.hold_next_request(Method::QuestionRead);
    let reading = rig.companion().start_call("question_read", params);
    rig.control.until_request_held().await;
    let _ = rig
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;
    rig.control.release_request();
    let refused = reading
        .await
        .expect("the call ran")
        .expect_err("the link of the account that left answers nothing");
    assert!(asks_to_sign_in(&refused), "{refused}");
    rig.stop().await;
}

/// KR-REQ-17.53: a raw terminal view of a member's host is a connection of its own, bound to the
/// account like the rest. A sign-out ends the view, in the sign-in words, and the input the page
/// sends it afterwards is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_terminal_view_of_a_member_host_ends_at_a_sign_out_and_takes_no_more_input() {
    let rig = Rig::start_with(TYPING_RIGHTS, 1).await;
    rig.connection(true).await;
    let session = rig.session();
    let companion = rig.companion();
    open(companion, session, "terminal-screen").expect("the session opens");
    let view = companion
        .call(
            "terminal_view_open",
            json!({
                "sessionId": session.to_string(),
                "columns": 40,
                "rows": 8,
                "opening": "terminal-screen",
                "onState": "__CHANNEL__:11",
            }),
        )
        .expect("the view opens")
        .as_str()
        .expect("the view's handle")
        .to_owned();
    companion
        .state_where(11, |state| state["state"] == "showing")
        .await;
    companion
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": { "kind": "take", "number": 1 } }),
        )
        .expect("the take is taken");
    companion
        .state_where(11, |state| state["control"]["state"] == "controlling")
        .await;

    let _ = rig
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;
    let ended = companion
        .state_where(11, |state| state["state"] == "ended")
        .await;
    assert!(asks_to_sign_in(&ended), "{ended}");
    companion
        .call(
            "terminal_view_input",
            json!({ "view": view, "input": { "kind": "text", "take": 1, "text": "typed-after" } }),
        )
        .expect_err("the view that ended takes no input");
    rig.stop().await;
}

/// KR-REQ-17.53: after a switch to a member whose lease the host refuses (the host binds the device
/// to the first account), the link of the first account is lost and a screen opened for the second
/// is not served on the lease the host still holds for the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_does_not_open_again_for_a_switch_to_an_account_the_host_refuses() {
    let rig = Rig::start_with(SERVED, 1).await;
    rig.connection(true).await;
    let session = rig.session();
    let standing = open(rig.companion(), session, "screen").expect("the session opens");
    assert_eq!(standing["state"], "open", "{standing}");

    rig.switches_to("bea").await;
    rig.standing_where("screen", |standing| standing["state"] == "reconnecting")
        .await;
    // The device is Ada's to the host, which refuses Bea's lease by name.
    rig.down_because("account_mismatch").await;
    let again = open(rig.companion(), session, "second-screen").expect("the opening stands");
    assert_eq!(again["state"], "reconnecting", "{again}");
    rig.stop().await;
}

/// KR-REQ-17.53: a link rides on the lease the application's connection keeps. A link that opens
/// after a sign-in, before that connection has had the host take its lease, ends and says the
/// device is still presenting the lease: the organisation's service has done nothing wrong.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_opened_before_the_host_has_taken_the_lease_says_it_is_still_being_presented() {
    let rig = Rig::start_with(SERVED, 1).await;
    rig.connection(true).await;
    let session = rig.session();

    // The person signs in again. The application's connection presents the lease of the new
    // sign-in, and its presentation is held before the host has seen it.
    rig.control.hold_next_request(Method::MembershipPresent);
    rig.signs_in_as(ACCOUNT).await;
    rig.control.until_request_held().await;

    let standing = open(rig.companion(), session, "screen").expect("the opening stands");
    assert_eq!(standing["state"], "reconnecting", "{standing}");
    let said = standing["reason"].as_str().expect("the words").to_owned();
    assert!(said.contains("presenting"), "{said}");
    assert!(!said.contains("service"), "{said}");
    rig.control.release_request();
    rig.stop().await;
}

/// What a host asks its owner to confirm: an invitation for a viewer, offered on its network.
fn an_invitation() -> ConfirmationSubject {
    ConfirmationSubject::IssueInvitation {
        mode: InviteModeKind::Direct,
        rendezvous_origin: Nullable::null(),
        grant_kind: InviteGrantKind::SessionInvitation,
        proposed_grant: proposal(&[ActionRight::SessionView]),
    }
}

/// A ceremony whose person has not answered yet: it says so when it is asked, and then waits until
/// the test lets one answer through, which confirms.
struct GatedCeremony {
    started: tokio::sync::Notify,
    gate: tokio::sync::Semaphore,
}

impl GatedCeremony {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: tokio::sync::Notify::new(),
            gate: tokio::sync::Semaphore::new(0),
        })
    }
}

impl Ceremony for GatedCeremony {
    fn kind(&self) -> CeremonyKind {
        CeremonyKind::FaceId
    }

    fn verify<'a>(&'a self, _reason: &'a str, _within: Duration) -> BoxFuture<'a, CeremonyOutcome> {
        self.started.notify_one();
        Box::pin(async move {
            if let Ok(permit) = self.gate.acquire().await {
                permit.forget();
            }
            CeremonyOutcome::Confirmed
        })
    }
}

/// Makes the file that keeps the choice of host list `record` as a pairing that the take-up has
/// seen. The take-up takes up a pairing that no computer in use and no earlier decision has seen,
/// and the scene below records its owned host after the application started: the take-up would
/// start a keeper to the host beside the watcher, which these cases are not about. The write holds
/// the choice gate, as every write of that file does.
async fn seen_before_it_is_recorded(phone: &Phone, record: &PairedHost) {
    let state = UseState {
        in_use: None,
        seen: BTreeSet::from([Mark::of(&PairingId::of(record))]),
    };
    let file = phone.data.path().join("command-host");
    let handle = phone.companion.app.handle().clone();
    tokio::time::timeout(
        WATCHDOG,
        support::on_thread(move || {
            handle
                .state::<companion_tauri::AppState>()
                .under_the_choice_gate(|| companion_tauri::device::usefile::write(&file, &state))
        }),
    )
    .await
    .expect("the choice gate is taken within its bound")
    .expect("the choice gate is taken")
    .expect("the file that keeps the choice is written");
}

/// The host's owner as a second device of the test's: it holds the owner's keys, and its record of
/// the host says the host's grant for it answers to the organisation, as a member's does. The host
/// asks nothing of it (its grant on the host names no organisation) and refuses the lease it is
/// given, which the device goes on without, so what the cases below show is the device's: that
/// what it opened for the host belongs to the account signed in when it was opened.
struct OwnerDevice {
    phone: Phone,
    tokens: Arc<SignedInAccount>,
    /// What the device's connections to the host went through, which counts the ones it opened.
    control: Arc<LinkControl>,
}

impl OwnerDevice {
    /// The owner as a device whose application asks its person through `ceremony`.
    async fn of(rig: &Rig, ceremony: Arc<dyn Ceremony>) -> Self {
        let control = LinkControl::new();
        control.ignore_presentation();
        let (phone, tokens) = signed_in_phone(
            &rig.fixture,
            &rig.served,
            &rig.waits,
            &control,
            Some(&rig.fixture.owner),
            ceremony,
        )
        .await;
        let owned = support::owned_under(
            &rig.fixture.host,
            "the test host",
            OrganisationRequirement {
                organisation_id: rig.fixture.organisation.organisation_id,
                policy_revision: rig.fixture.revision,
            },
        );
        seen_before_it_is_recorded(&phone, &owned).await;
        phone
            .companion
            .device()
            .pairing()
            .hosts
            .record(owned)
            .expect("the host is recorded");
        Self {
            phone,
            tokens,
            control,
        }
    }

    /// The watcher of the hosts this device owns, which the application started with the device. A
    /// second watcher over the device would visit the host beside it through the one keeper of the
    /// host's lease. The host refuses the owner's lease, and the keeper then holds that refusal
    /// against every connection that has not presented one, so a connection that opens after the
    /// first visit has been refused is ended at its first request, and its watcher is out of
    /// contact for as long as the device's clock stands still.
    fn watcher(&self) -> Arc<Owner> {
        use tauri::Manager as _;
        self.phone
            .companion
            .app
            .state::<companion_tauri::AppState>()
            .owner()
            .expect("the application watches the hosts its device owns")
    }

    /// Waits until the pairing screen's row for the host is one `wanted` accepts.
    async fn row_where(&self, wanted: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let told = self.phone.companion.told.len();
                let screen = serde_json::to_value(self.phone.companion.device().view())
                    .expect("the screen as the page gets it");
                if let Some(row) = screen["hosts"].as_array().and_then(|rows| rows.first())
                    && wanted(row)
                {
                    return row.clone();
                }
                self.phone.companion.told.kept_beyond(told).await;
            }
        })
        .await
        .expect("the pairing screen shows the host so")
    }
}

/// KR-REQ-17.53: the watcher of a host the device manages keeps a session to it between looks. The
/// session belongs to the account it was opened under: when the account signs out the watcher lets
/// it go, and the host is shown with the sign-in words instead of as in contact.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_watcher_lets_its_session_go_when_the_account_signs_out() {
    let rig = Rig::start().await;
    let owner = OwnerDevice::of(&rig, Arc::new(NoOwner)).await;
    let mut client = rig.fixture.host.client().await;
    net_support::pairing::request(
        rig.fixture.host.environment_id,
        &mut client,
        an_invitation(),
    )
    .await
    .expect("the host asks its owner");
    support::listed(&owner.watcher(), |request| request.checkable).await;

    let _ = owner
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;
    let row = owner.row_where(asks_to_sign_in_row).await;
    assert!(row["refusal"].is_string(), "{row}");
}

/// The watcher of the hosts a device owns prunes nothing where the list of paired hosts cannot be
/// read: the list says nothing of the pairings, so the request that waits stays listed through
/// every cycle that cannot read it, and is still the one listed once the list reads again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_watcher_that_cannot_read_the_list_of_hosts_keeps_the_request_that_waits() {
    let rig = Rig::start().await;
    let owner = OwnerDevice::of(&rig, Arc::new(NoOwner)).await;
    let mut client = rig.fixture.host.client().await;
    net_support::pairing::request(
        rig.fixture.host.environment_id,
        &mut client,
        an_invitation(),
    )
    .await
    .expect("the host asks its owner");
    let watcher = owner.watcher();
    let waiting = support::listed(&watcher, |request| request.checkable).await;

    let list = owner
        .phone
        .data
        .path()
        .join(companion_tauri::device::HOSTS_DIRECTORY)
        .join("hosts.json");
    let aside = list.with_file_name("hosts.aside");
    std::fs::copy(&list, &aside).expect("the list is kept aside");
    std::fs::write(&list, b"this is not a list").expect("the list is spoiled");

    // The watcher visits every `visit_every`: three of them hold at least two cycles that read no
    // list. A cycle that pruned would empty the requests, and none would come back without a list.
    let until = tokio::time::Instant::now() + Rates::PRODUCT.visit_every * 3;
    while tokio::time::Instant::now() < until {
        assert!(
            watcher
                .view()
                .requests
                .iter()
                .any(|request| request.reference == waiting.reference),
            "the request that waits is pruned on a list that cannot be read"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    std::fs::rename(&aside, &list).expect("the list is back");
    let again = support::listed(&watcher, |request| request.reference == waiting.reference).await;
    assert_eq!(
        again.reference, waiting.reference,
        "the same request is listed"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_with_a_new_host_waits_for_the_visit_before_reporting_a_complete_list() {
    use tauri::Manager as _;
    let rig = Rig::start().await;
    let control = LinkControl::new();
    control.ignore_presentation();
    let (phone, _tokens) = signed_in_phone(
        &rig.fixture,
        &rig.served,
        &rig.waits,
        &control,
        Some(&rig.fixture.owner),
        Arc::new(NoOwner),
    )
    .await;
    let watcher = phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .owner()
        .expect("owner");
    until_list_read(&watcher, true).await;
    let owned = support::owned_under(
        &rig.fixture.host,
        "the test host",
        OrganisationRequirement {
            organisation_id: rig.fixture.organisation.organisation_id,
            policy_revision: rig.fixture.revision,
        },
    );
    seen_before_it_is_recorded(&phone, &owned).await;
    let told = &phone.companion.told;
    let before = told.len();
    let last_flag = || {
        told.texts()
            .into_iter()
            .skip(before)
            .filter_map(|text| {
                let view: serde_json::Value = serde_json::from_str(&text).ok()?;
                view.get("requests")?;
                view["hosts_known"].as_bool()
            })
            .next_back()
    };
    control.hold_next_request(Method::OwnerConfirmationPending);
    phone
        .companion
        .device()
        .pairing()
        .hosts
        .record(owned)
        .expect("the new host");
    control.until_request_held().await;
    let known = watcher.view().hosts_known;
    let during = last_flag();
    control.release_request();
    assert!(!known, "the previous empty list no longer applies");
    assert_eq!(
        during,
        Some(false),
        "the owner reported the change before the visit"
    );
    let complete = tokio::time::timeout(WATCHDOG, async {
        while !watcher.view().hosts_known || last_flag() != Some(true) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        complete.is_ok(),
        "the owner reported completion after the visit"
    );
}

/// The watcher of the hosts a device owns keeps the session it opened to a host through every cycle
/// that cannot read the list of paired hosts: the list says nothing of the pairings, so the session
/// is not let go, and the visit once the list reads again asks over it, on no connection opened
/// anew. The case counts the connections that carried the question of what the host waits for. The
/// watcher's attempt to get the host's checkpoint dials a connection of its own and asks another
/// question, so it is not among them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_watcher_that_cannot_read_the_list_of_hosts_keeps_its_session_to_the_host() {
    let rig = Rig::start().await;
    let owner = OwnerDevice::of(&rig, Arc::new(NoOwner)).await;
    let mut client = rig.fixture.host.client().await;
    net_support::pairing::request(
        rig.fixture.host.environment_id,
        &mut client,
        an_invitation(),
    )
    .await
    .expect("the host asks its owner");
    let watcher = owner.watcher();
    let waiting = support::listed(&watcher, |request| request.checkable).await;
    let opened = owner
        .control
        .connections_that_sent(Method::OwnerConfirmationPending);
    assert!(
        opened >= 1,
        "the watcher opened a connection to read what the host waits for"
    );

    let list = owner
        .phone
        .data
        .path()
        .join(companion_tauri::device::HOSTS_DIRECTORY)
        .join("hosts.json");
    let aside = list.with_file_name("hosts.aside");
    // A cycle that read the list has ended its visits and its prune, so the next cycle that cannot
    // read it finds the session the watcher holds.
    until_list_read(&watcher, true).await;
    let still_open = owner.control.still_open(Method::OwnerConfirmationPending);
    std::fs::copy(&list, &aside).expect("the list is kept aside");
    std::fs::write(&list, b"this is not a list").expect("the list is spoiled");
    // The watcher reports a failed read before it decides whether to prune its sessions.
    until_list_read(&watcher, false).await;
    std::fs::rename(&aside, &list).expect("the list is back");
    // A request that the host is sent after the list is back is a visit that came after it.
    let visits = owner.control.sent(Method::OwnerConfirmationPending);
    tokio::time::timeout(WATCHDOG, async {
        while owner.control.sent(Method::OwnerConfirmationPending) == visits && still_open() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a visit follows the list's return within its bound");
    assert!(
        still_open(),
        "the watcher closed the original session after a failed list read"
    );

    let again = support::listed(&watcher, |request| request.reference == waiting.reference).await;
    assert_eq!(
        again.reference, waiting.reference,
        "the same request is listed"
    );
    assert_eq!(
        owner
            .control
            .connections_that_sent(Method::OwnerConfirmationPending),
        opened,
        "a cycle that could not read the list let the session go, and the next visit opened another"
    );
}

/// Waits until the watcher's view says `wanted` of its last cycle's read of the list of paired
/// hosts, for at most the watchdog.
async fn until_list_read(watcher: &Owner, wanted: bool) {
    tokio::time::timeout(WATCHDOG, async {
        while watcher.view().hosts_known != wanted {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a cycle of the watcher says what it read within its bound");
}

/// Whether the pairing screen's row says in its words that the account must sign in.
fn asks_to_sign_in_row(row: &serde_json::Value) -> bool {
    row["refusal"]
        .as_str()
        .is_some_and(|words| words.contains("sign in"))
}

/// KR-REQ-17.53: a confirmation the person is being asked about is completed over the session the
/// watcher holds, so when the account signs out while the person is asked, the answer is not sent:
/// the host records no acceptance.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_in_the_ceremony_when_the_account_signs_out_is_not_completed() {
    let rig = Rig::start().await;
    let ceremony = GatedCeremony::new();
    let owner = OwnerDevice::of(&rig, ceremony.clone()).await;
    let watcher = owner.watcher();
    let mut client = rig.fixture.host.client().await;
    let asked = net_support::pairing::request(
        rig.fixture.host.environment_id,
        &mut client,
        an_invitation(),
    )
    .await
    .expect("the host asks its owner");
    let request = support::listed(&watcher, |request| request.checkable).await;

    let review = tokio::spawn({
        let watcher = Arc::clone(&watcher);
        async move { watcher.review(&request.reference).await }
    });
    tokio::time::timeout(WATCHDOG, ceremony.started.notified())
        .await
        .expect("the person is asked");
    let _ = owner
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;
    ceremony.gate.add_permits(1);
    let outcome = tokio::time::timeout(WATCHDOG, review)
        .await
        .expect("the review ends")
        .expect("the review ran");
    assert!(
        !matches!(outcome, Ok(ReviewOutcome::Confirmed)),
        "{outcome:?}"
    );
    assert!(
        rig.fixture
            .host
            .network()
            .pairing()
            .rows()
            .acceptance(asked.request.confirmation_id)
            .expect("readable")
            .is_none(),
        "the host recorded no answer from the account that left"
    );
}

/// A pass over the member host that is the inbox's, whose reply to the next `method` is held; the
/// account signs out while it is held; the pass publishes nothing of what it read.
async fn a_pass_whose_account_leaves_while_the_host_is_asked(method: Method) {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _elsewhere = rig.uses_another_host().await;
    let desk = Arc::new(InboxDesk::default());

    rig.control.hold_next_request(method);
    let (row, ()) = tokio::join!(rig.inbox_of(&desk), async {
        rig.control.until_request_held().await;
        let _ = rig
            .tokens
            .sign_out(|| Ok::<(), std::convert::Infallible>(()))
            .await;
        rig.control.release_request();
    });
    assert_eq!(row.state, HostInboxState::Refused, "{row:?}");
    assert!(row.result().is_none(), "nothing was published: {row:?}");
    let refusal = row.refusal.expect("the reason");
    assert!(refusal.message.contains("sign in"), "{}", refusal.message);
    // The words say what to do, so the page adds no line of its own after them.
    assert_eq!(refusal.user_action, "nothing", "{refusal:?}");
}

/// KR-REQ-17.53: an inbox pass whose account signs out while the host is asked who it is publishes
/// nothing of what it read, and says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_inbox_pass_whose_account_leaves_while_the_host_is_asked_publishes_nothing() {
    a_pass_whose_account_leaves_while_the_host_is_asked(Method::HostInfo).await;
}

/// KR-REQ-17.53: the same, while the host is asked for the session list after the inbox's pages
/// were read: the connection's recorded end is read after the reads, and says what the stop says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_inbox_pass_whose_account_leaves_while_the_sessions_are_listed_publishes_nothing() {
    a_pass_whose_account_leaves_while_the_host_is_asked(Method::SessionList).await;
}

/// KR-REQ-17.53: the same, while the host is asked to open the connection for itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_inbox_pass_whose_account_leaves_while_the_connection_is_opened_publishes_nothing() {
    a_pass_whose_account_leaves_while_the_host_is_asked(Method::SessionOpen).await;
}

/// KR-REQ-17.53: a visit the inbox keeps reads the inbox's pages and then the session list. When
/// the account signs out between the two, the pass publishes neither: not the pages it read, and
/// not the inbox without the session numbers a failed list would leave.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_visit_whose_account_leaves_before_its_session_list_publishes_nothing() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _elsewhere = rig.uses_another_host().await;
    let desk = Arc::new(InboxDesk::default());
    let first = rig.inbox_of(&desk).await;
    assert_eq!(first.state, HostInboxState::Read, "{first:?}");

    rig.control.hold_next_request(Method::SessionList);
    let (row, ()) = tokio::join!(rig.inbox_of(&desk), async {
        rig.control.until_request_held().await;
        let _ = rig
            .tokens
            .sign_out(|| Ok::<(), std::convert::Infallible>(()))
            .await;
        rig.control.release_request();
    });
    assert_eq!(row.state, HostInboxState::Refused, "{row:?}");
    assert!(row.result().is_none(), "nothing was published: {row:?}");
    let said = row.refusal.expect("the reason").message;
    assert!(said.contains("sign in"), "{said}");
}

/// KR-REQ-17.53: the inbox answers for all the hosts at once and waits for the slowest. When the
/// account signs out after the member host's pass ended and before a slow host answers, the answer
/// publishes nothing read for the account that left: the member host is listed with the account's
/// refusal and its row holds no read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_inbox_answer_a_slow_host_holds_has_nothing_of_a_host_whose_account_signed_out() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _in_use = rig.uses_another_host().await;
    let device = rig.companion().device();
    let desk = Arc::new(InboxDesk::default());
    let first = rig.inbox_of(&desk).await;
    assert_eq!(first.state, HostInboxState::Read, "{:?}", first.refusal);

    // A second plain host is visited too, and the host in use stays the one it was. The member
    // host's connection is kept and answers at once; the plain host's visit is held after its read,
    // outside the ten seconds a visit is bound to, so no time the case takes ends it. The account
    // leaves once the member host's own visit has read and checked its connection, which that
    // visit's notice says, and not at the check of another host's.
    let _slow = rig.pairs_another_host().await;
    let member = rig.member_reference();
    let member_host = device
        .host_by_reference(&member)
        .expect("the list is read")
        .expect("the member host is listed")
        .host_device_id;
    let (mut member_visit, mut slow) = holding_visits_but(desk.watch_visits(), member_host);
    let (rows, ()) = tokio::join!(desk.visit(&device), async {
        member_visit_reached(&mut member_visit).await;
        let _ = rig
            .tokens
            .sign_out(|| Ok::<(), std::convert::Infallible>(()))
            .await;
        visit_held(&mut slow).await.release();
    });
    let rows = rows.expect("the lists are read").hosts;
    let listed = rows
        .iter()
        .find(|row| row.reference == member)
        .expect("the member host is listed");
    assert!(
        listed.result().is_none()
            && listed.sessions().is_empty()
            && listed.read_at_ms().is_none()
            && listed.read_serial().is_none(),
        "nothing read for the account that left is published: {listed:?}"
    );
    let seen = desk.seen(listed);
    assert_eq!(seen.state, HostInboxState::Refused, "{seen:?}");
    let said = seen.refusal.expect("the account's reason").message;
    assert!(said.contains("sign in"), "{said}");
    assert_eq!(rows.len(), 2, "the slow host answered: {rows:?}");
    let slow = rows
        .iter()
        .find(|row| row.reference != member)
        .expect("the slow host is listed");
    assert_eq!(desk.seen(slow).state, HostInboxState::Read, "{rows:?}");
}

/// Holds every visit but the one to `member` at its hold, which is outside the ten seconds a visit is
/// bound to, so that no time a case takes ends a slow host's visit: the member host's visit goes on,
/// and the visits held are given in the order they reach the hold. The first receiver is told each
/// time the member host's visit reaches its hold, which is after its read ended and its connection
/// was checked.
fn holding_visits_but(
    mut visits: tokio::sync::mpsc::UnboundedReceiver<companion_tauri::inbox::testing::VisitHold>,
    member: kr_protocol::ids::DeviceId,
) -> (
    tokio::sync::mpsc::UnboundedReceiver<()>,
    tokio::sync::mpsc::UnboundedReceiver<companion_tauri::inbox::testing::VisitHold>,
) {
    let (told, member_reached) = tokio::sync::mpsc::unbounded_channel();
    let (held, reached) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(hold) = visits.recv().await {
            if hold.host == member {
                hold.release();
                let _ = told.send(());
            } else if let Err(unsent) = held.send(hold) {
                unsent.0.release();
            }
        }
    });
    (member_reached, reached)
}

/// Waits until the member host's own visit has reached its hold.
async fn member_visit_reached(reached: &mut tokio::sync::mpsc::UnboundedReceiver<()>) {
    tokio::time::timeout(WATCHDOG, reached.recv())
        .await
        .expect("the member host's visit reaches its hold")
        .expect("the notice is given");
}

/// The visit that `held` gives, once a visit reaches its hold.
async fn visit_held(
    held: &mut tokio::sync::mpsc::UnboundedReceiver<companion_tauri::inbox::testing::VisitHold>,
) -> companion_tauri::inbox::testing::VisitHold {
    tokio::time::timeout(WATCHDOG, held.recv())
        .await
        .expect("the slow host's visit reaches its hold")
        .expect("the hold is given")
}

/// KR-REQ-17.53: an account that leaves while a slow host holds a pass invalidates what the page
/// read of the member host earlier: the pass answers for the member host with the account's refusal,
/// no read, and an epoch that moved, so the page's older cache of the host is not shown again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_that_left_invalidates_the_hosts_earlier_cache() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let _in_use = rig.uses_another_host().await;
    let member = rig.member_reference();
    let earlier = rig
        .companion()
        .call("inbox_hosts", json!({}))
        .expect("the first pass answered");
    let seeded = support::hosts_of(&earlier)
        .iter()
        .find(|row| row["reference"] == member.as_str())
        .expect("the member host was read");
    assert!(
        seeded["result"].is_object(),
        "a cache to invalidate: {seeded}"
    );
    let epoch = seeded["inbox_epoch"].as_u64();

    // A second plain host is visited too, and its visit is held after its read, outside the ten
    // seconds a visit is bound to, so no time the case takes ends it; the member host's kept
    // connection answers at once, and the account leaves once the member host's own visit has read
    // and checked its connection, which that visit's notice says, and before the slow host's visit
    // goes on.
    let _slow = rig.pairs_another_host().await;
    let member_host = rig
        .companion()
        .device()
        .host_by_reference(&member)
        .expect("the list is read")
        .expect("the member host is listed")
        .host_device_id;
    let (mut member_visit, mut slow) =
        holding_visits_but(rig.companion().inbox().watch_visits(), member_host);
    let pass = rig.companion().start_call("inbox_hosts", json!({}));
    member_visit_reached(&mut member_visit).await;
    let _ = rig
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;
    visit_held(&mut slow).await.release();
    let answered = pass
        .await
        .expect("the pass ran")
        .expect("the pass answered");
    let listed = support::hosts_of(&answered)
        .iter()
        .find(|row| row["reference"] == member.as_str())
        .expect("the member host is listed");
    assert!(
        listed["result"].is_null() && listed["read_at_ms"].is_null(),
        "nothing read for the account that left is published: {listed}"
    );
    let said = support::contact_of(rig.companion(), &member);
    assert_eq!(said["state"], "refused", "{said}");
    assert!(
        said["refusal"]["message"]
            .as_str()
            .is_some_and(|words| words.contains("sign in")),
        "{said}"
    );
    // The schema step: the row's epoch is a member of the answer, and it moved.
    assert!(
        listed["inbox_epoch"].as_u64().expect("an epoch") > epoch.expect("an epoch"),
        "the epoch moved: {listed}"
    );
}

/// KR-REQ-17.53: when the service turns a token back while the service is held off for a minute
/// because another caller gave up on a request, the request that replaces the token waits out the
/// minute with the rest: nothing is sent, the token is not replaced, and the connection is told the
/// service did not give the lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_the_service_turns_back_is_not_replaced_during_the_hold_a_cancelled_request_left() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    let requests = rig.lease_requests();
    let refreshed = rig.served.web().token_refreshes();

    // The lease the device holds is too short to present again, so each connection asks.
    rig.waits.time_passes(Duration::from_secs(14 * 60 + 30));
    rig.refuses_the_lease_request(1, Moment::Gate);
    rig.refuses_the_lease_request(2, Moment::Gate);
    let mut gives_up = Box::pin(rig.dials());
    let mut goes_on = Box::pin(rig.dials());
    tokio::select! {
        _ = &mut gives_up => panic!("the service holds the request"),
        _ = &mut goes_on => panic!("the service holds the request"),
        () = rig.until_lease_requests(requests + 2) => {}
    }
    drop(gives_up);
    rig.served.web().expire_token(TOKEN);
    rig.served.web().release_held();

    let told = goes_on
        .await
        .expect_err("the service is held off for the minute");
    assert!(
        told.to_string().contains("did not give this device"),
        "{told}"
    );
    assert_eq!(
        rig.lease_requests(),
        requests + 2,
        "no request followed the one the service turned back"
    );
    assert_eq!(
        rig.served.web().token_refreshes(),
        refreshed,
        "the token was not replaced during the hold"
    );
}

/// The host answers what it is, to a connection that holds a lease.
async fn read_host_info(session: &Session) -> Result<(), kr_client::ClientError> {
    session
        .read::<_, kr_protocol::hostinfo::HostInfoResult>(
            kr_protocol::method::Method::HostInfo,
            &json!({}),
        )
        .await
        .map(|_| ())
}

/// KR-REQ-10.37: a member's device that the owner approved while its connection was silent recovers
/// as the device it became. The organisation's lease is bound to that identity, so the device
/// presents it before the host says anything to it, and is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stranded_member_recovers_as_the_device_it_became_and_presents_its_lease_first() {
    let (rig, awaiting) = Rig::awaiting_with(SERVED, 0).await;
    rig.control.silence_the_first_surface();
    awaiting
        .approved_without_waiting(&rig.fixture.host, &rig.fixture.owner)
        .await;
    rig.until_a_question_goes_unanswered().await;
    assert!(
        rig.control.statuses_refused() >= 1,
        "the host's refusal of the device's question reached it as a refusal"
    );
    rig.until_the_recovery_has_connected().await;
    assert!(
        rig.control.presented() >= 1,
        "the device presents its lease on the connection it recovers with"
    );
    rig.phone
        .companion
        .reached(|state| state["state"] == "paired")
        .await;
    assert!(
        rig.control.surfaces_opened() >= 2,
        "the device asked on a fresh connection once the first went quiet"
    );
    rig.until_lease_requests(1).await;
    rig.connection(true).await;
    rig.reads().expect("the host serves the device");
    rig.host_holds_the_newest_lease().await;
}

/// KR-REQ-10.37: a member's device that moved to another connection before the owner approved is
/// refused there once the host has committed it, recovers as the device it became, and is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_that_moved_to_another_connection_before_the_approval_recovers_and_is_served() {
    let (rig, awaiting) = Rig::awaiting_with(SERVED, 0).await;
    rig.control.silence_the_first_surface();
    let answered = rig.control.statuses_answered();
    tokio::time::timeout(WATCHDOG, async {
        while rig.control.statuses_answered() == answered {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host tells the device on a fresh connection that the owner has not decided");
    awaiting
        .approved_without_waiting(&rig.fixture.host, &rig.fixture.owner)
        .await;
    rig.until_a_question_goes_unanswered().await;
    assert!(
        rig.control.statuses_refused() >= 1,
        "the host's refusal of the device's question reached it as a refusal"
    );
    rig.until_the_recovery_has_connected().await;
    assert!(
        rig.control.presented() >= 1,
        "the device presents its lease on the connection it recovers with"
    );
    rig.phone
        .companion
        .reached(|state| state["state"] == "paired")
        .await;
    rig.until_lease_requests(1).await;
    rig.connection(true).await;
    rig.reads().expect("the host serves the device");
    rig.host_holds_the_newest_lease().await;
}

/// KR-REQ-10.37: no lease survives a host's restart, so a stranded member's device whose host
/// restarted after it committed the device presents its lease again on the connection it recovers
/// with, and is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stranded_member_whose_host_restarted_presents_again_and_is_served() {
    let (rig, awaiting) = Rig::awaiting_with(SERVED, 0).await;
    rig.control.silence_the_first_surface();
    awaiting
        .approved_without_waiting(&rig.fixture.host, &rig.fixture.owner)
        .await;
    let before = rig.signing.issued().len();

    let rig = rig.restarted().await;
    rig.until_a_question_goes_unanswered().await;
    assert!(
        rig.control.statuses_refused() >= 1,
        "the host's refusal of the device's question reached it as a refusal"
    );
    rig.until_the_recovery_has_connected().await;
    assert!(
        rig.control.presented() >= 1,
        "the device presents its lease on the connection it recovers with"
    );
    rig.phone
        .companion
        .reached(|state| state["state"] == "paired")
        .await;
    rig.until_lease_requests(before + 1).await;
    rig.connection(true).await;
    rig.reads().expect("the restarted host serves the device");
    rig.host_holds_the_newest_lease().await;
}

/// What the page was told of the connection and its contact, in order, as the state of contact each
/// state held.
fn contacts_told(rig: &Rig) -> Vec<String> {
    rig.companion()
        .told_connection()
        .iter()
        .map(|state| {
            state["contact"]["state"]
                .as_str()
                .expect("a contact state")
                .to_owned()
        })
        .collect()
}

/// KR-REQ-17.53: a lease the organisation ends is a refusal in the organisation's words, told when
/// the connection is removed and before the application's next attempt: the host is not lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_stop_reads_refused_with_its_words_before_the_next_attempt() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    // The next dial is held, so that nothing is told but what the stop and the end of the
    // connection make.
    rig.control.hold_own();
    rig.signing.removes(ACCOUNT);
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.waits.passes();

    let ended = rig.down_because("not a member").await;
    assert!(ended["contact"].is_object(), "{ended}");
    assert_eq!(ended["contact"]["state"], "refused", "{ended}");
    assert!(
        ended["contact"]["refusal"]["message"]
            .as_str()
            .is_some_and(|words| words.contains("not a member")),
        "the organisation's words: {ended}"
    );
    // The next dial follows the end of the previous connection.
    rig.holds_the_application_back().await;
    rig.companion().told_everything().await;
    let told = contacts_told(&rig);
    assert!(!told.contains(&"out_of_contact".to_owned()), "{told:?}");
    assert_eq!(
        told.iter().filter(|state| *state == "refused").count(),
        1,
        "{told:?}"
    );
}

/// KR-REQ-17.53: an account that signed out ends the connection in the account's words, which is a
/// refusal this device made, and no loss.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_departure_reads_refused_in_the_accounts_words_and_is_no_loss() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    rig.control.hold_own();

    let _ = rig
        .tokens
        .sign_out(|| Ok::<(), std::convert::Infallible>(()))
        .await;
    rig.waits.passes();
    let ended = rig.down_because("sign in").await;
    assert!(ended["contact"].is_object(), "{ended}");
    assert_eq!(ended["contact"]["state"], "refused", "{ended}");
    assert!(
        ended["contact"]["refusal"]["message"]
            .as_str()
            .is_some_and(|words| words.contains("sign in")),
        "{ended}"
    );
    rig.companion().told_everything().await;
    let told = contacts_told(&rig);
    assert!(!told.contains(&"out_of_contact".to_owned()), "{told:?}");
}

/// KR-REQ-19.08: a refusal the connection kept is told as the host's own: its bound is a host in
/// contact that refused, and a refusal for another reason is a connection lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_the_session_kept_reads_host_full_in_contact_or_not_admitted_lost() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let view = rig
        .companion()
        .call("pairing_view", json!({}))
        .expect("the pairing screen");
    let reference = view["hosts"][0]["reference"]
        .as_str()
        .expect("a host")
        .to_owned();

    rig.control
        .refuse_the_connection(Some(ErrorCode::ResourceUnavailable));
    let full = rig
        .companion()
        .call("hosts_use", json!({ "reference": reference }))
        .expect("the choice is made");
    assert!(full["contact"].is_object(), "{full}");
    assert_eq!(
        full["contact"]["state"], "refused",
        "the host's bound is a refusal: {full}"
    );

    rig.control
        .refuse_the_connection(Some(ErrorCode::PermissionDenied));
    let lost = rig
        .companion()
        .call("hosts_use", json!({ "reference": reference }))
        .expect("the choice is made");
    assert_eq!(
        lost["contact"]["state"], "out_of_contact",
        "a refusal for another reason is a connection lost: {lost}"
    );
}

/// KR-REQ-17.53: a lease that stops is let go: the connection is closed after the stop is reported,
/// and before the keeper waits for the connection to end. The keeper is held at that place and the
/// connection's close count is read there, so a close that does not happen shows as a count that did
/// not move and not as a wait that ends at its bound.
///
/// Of the three ways the keeper reaches that place only the first can be made to happen in a case:
/// a stop the owner accepts. A stop the owner rejects follows a new choice, and the disposal of that
/// choice ends the keeper's task before it gets there; a stop of `ConnectionEnded` races with the
/// end of the same connection in one `select`, and what it closes has already ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lease_arm_closes_the_session_after_every_stop() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    rig.waits.until_asked(1).await;
    rig.control.hold_own();
    let owner = Arc::clone(
        rig.companion()
            .app
            .state::<companion_tauri::AppState>()
            .contact_owner(),
    );
    let mut stops = owner.watch_stops();
    let closed = rig.control.closed();

    rig.signing.removes(ACCOUNT);
    rig.fixture.pass_wall(Duration::from_millis(5 * MINUTE_MS));
    rig.waits.passes();
    let stop = tokio::time::timeout(WATCHDOG, stops.recv())
        .await
        .expect("the stop reaches the keeper's checkpoint")
        .expect("a stop");
    assert!(
        rig.control.closed() > closed,
        "the connection is closed once the stop is reported, before the keeper waits for it to end"
    );
    stop.release();
    rig.down_because("not a member").await;
}

/// KR-REQ-13.12: on a member host the host knows the device and not the account, so the status of an
/// upload is read only for a transfer that a record of the signed-in account holds: a transfer that no
/// record of the account names is refused before the host is asked, for the account that was signed in
/// and for the one that signs in after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_status_of_a_transfer_is_read_only_for_a_record_of_the_signed_in_account() {
    let rig = Rig::start().await;
    rig.connection(true).await;
    let companion = rig.companion();
    let state = companion.app.state::<companion_tauri::AppState>();
    let ada = state
        .account_of(true)
        .await
        .expect("an account is signed in")
        .expect("a mark")
        .to_hex();
    let transfer_id = kr_ipc::new_uuid().to_string();
    // No page asks for the status, so the command is not in the page's permissions: the case calls it.
    let status_for = |mark: String| {
        let (companion, transfer_id) = (companion, transfer_id.clone());
        async move {
            companion_tauri::commands::attachment_upload_status(
                companion.app.state::<companion_tauri::AppState>(),
                json!({ "transfer_id": transfer_id }),
                Some(mark),
            )
            .await
        }
    };
    let refused_for_no_record =
        |answer: Result<serde_json::Value, companion_tauri::CommandError>| {
            answer
                .err()
                .is_some_and(|said| said.message == companion_tauri::open_transfers::NO_OPEN_UPLOAD)
        };
    let first = status_for(ada.clone()).await;
    assert!(
        refused_for_no_record(first),
        "a transfer that no record of the account names is refused"
    );
    rig.signs_in_as("grace").await;
    let grace = tokio::time::timeout(WATCHDOG, async {
        loop {
            if let Ok(Some(mark)) = state.account_of(true).await
                && mark.to_hex() != ada
            {
                return mark.to_hex();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the account in force is the new one");
    assert!(
        refused_for_no_record(status_for(grace).await),
        "the account that signs in next is refused as well"
    );
    assert_eq!(
        rig.control.sent(Method::UploadStatus),
        0,
        "the host was not asked for either refusal"
    );
}

/// KR-REQ-23.41: on a member host a file is added to a draft only from a transfer that a record of the
/// signed-in account holds: a handle whose transfer no such record names is refused in the words for
/// an upload the application no longer holds, before any call to the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bind_of_a_transfer_no_record_of_the_account_holds_is_refused_and_the_host_sees_no_bind()
{
    let rig = Rig::start_with(SERVED, 1).await;
    rig.connection(true).await;
    let companion = rig.companion();
    let state = companion.app.state::<companion_tauri::AppState>();
    let ada = state
        .account_of(true)
        .await
        .expect("an account is signed in")
        .expect("a mark")
        .to_hex();
    let session = rig.session().to_string();
    let subject: companion_tauri::target::Subject =
        serde_json::from_value(json!({ "sessionId": session, "sessionEpoch": "1" }))
            .expect("a subject");
    let contribution = serde_json::to_value(kr_protocol::transfer::AttachmentContribution {
        operation_id: "attach".to_owned(),
        accepted_media_types: vec!["application/octet-stream".to_owned()],
        max_byte_len: kr_protocol::scalars::U64::new(1 << 20),
        max_count: kr_protocol::scalars::U64::new(4),
        insertion_method: kr_protocol::transfer::InsertionMethod::ManualTerminalWorkflow,
        external_destination: Nullable::null(),
        model_media_capability: false,
    })
    .expect("encodes");
    let refused = companion_tauri::commands::draft_add_attachment(
        companion.app.state::<companion_tauri::AppState>(),
        subject,
        json!({
            "session_id": session,
            "text": "see the file",
            "transfer_id": kr_ipc::new_uuid().to_string(),
            "contribution": contribution,
        }),
        Some(ada),
    )
    .await;
    assert!(
        refused
            .as_ref()
            .err()
            .is_some_and(|said| said.message == companion_tauri::open_transfers::NO_OPEN_UPLOAD),
        "the bind is refused as an upload the application no longer holds: {:?}",
        refused.map(|_| ())
    );
    assert_eq!(
        rig.control.sent(Method::AgentDraftAddAttachment),
        0,
        "the host saw no bind"
    );
    rig.stop().await;
}

/// KR-REQ-23.41: on a member host each command of a draft, and the prompt that names a draft, is
/// refused at its entry in the sign-in words when the mark it carries is an earlier account's or is
/// none, before the draft is read or ended and before the host is asked; a command made under the
/// account now signed in is not refused as a sign-out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_draft_command_and_a_draft_prompt_is_refused_at_its_entry_for_an_earlier_mark_or_none()
{
    let rig = Rig::start_with(SERVED, 1).await;
    rig.connection(true).await;
    let companion = rig.companion();
    let state = companion.app.state::<companion_tauri::AppState>();
    let ada = state
        .account_of(true)
        .await
        .expect("an account is signed in")
        .expect("a mark")
        .to_hex();
    // The person signs in as another member; the page has not been told, so its commands still
    // carry the earlier account's mark.
    rig.signs_in_as("grace").await;
    let grace = tokio::time::timeout(WATCHDOG, async {
        loop {
            if let Ok(Some(mark)) = state.account_of(true).await
                && mark.to_hex() != ada
            {
                return mark.to_hex();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the account in force is the new one");

    let session = rig.session();
    let subject = json!({ "sessionId": session.to_string(), "sessionEpoch": "1" });
    let create = json!({
        "environment_id": kr_ipc::new_uuid().to_string(),
        "device_id": null,
        "session_id": session.to_string(),
        "application_instance_id": null,
        "text": "",
    });
    let bind = json!({
        "session_id": session.to_string(),
        "text": "see the file",
        "transfer_id": kr_ipc::new_uuid().to_string(),
        "contribution": serde_json::to_value(kr_protocol::transfer::AttachmentContribution {
            operation_id: "attach".to_owned(),
            accepted_media_types: vec!["application/octet-stream".to_owned()],
            max_byte_len: kr_protocol::scalars::U64::new(1 << 20),
            max_count: kr_protocol::scalars::U64::new(4),
            insertion_method: kr_protocol::transfer::InsertionMethod::ManualTerminalWorkflow,
            external_destination: Nullable::null(),
            model_media_capability: false,
        })
        .expect("encodes"),
    });
    let prompt = serde_json::to_value(kr_protocol::agent::AgentPromptParams {
        target: kr_protocol::agent::AgentMutationTarget {
            subject: kr_worker::broker::subject(
                session,
                kr_protocol::ids::ApplicationInstanceId::new(kr_ipc::new_uuid()),
            ),
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
        },
        draft_id: Nullable::some(kr_protocol::ids::DraftId::new(kr_ipc::new_uuid())),
        text: Nullable::null(),
    })
    .expect("encodes");
    let expected =
        json!({"draftId":prompt["draft_id"],"revision":"2","transferIds":[bind["transfer_id"]]});
    // The command's name and the arguments it takes, without a mark.
    let commands = [
        (
            "draft_set_text",
            json!({ "subject": subject, "sessionId": session.to_string(), "text": "typed", "expected":expected }),
        ),
        (
            "draft_create",
            json!({ "subject": subject, "params": create }),
        ),
        (
            "draft_add_attachment",
            json!({ "subject": subject, "params": bind }),
        ),
        (
            "draft_read",
            json!({ "subject": subject, "sessionId": session.to_string(),"opening":"screen","expected":expected }),
        ),
        (
            "draft_end",
            json!({ "subject": subject, "sessionId": session.to_string(),"opening":"screen",
                "expected": {"draftId":kr_ipc::new_uuid(), "revision":"1", "transferIds":[]} }),
        ),
        (
            "agent_prompt_submit",
            json!({ "params": prompt, "opening": "screen", "expected":expected }),
        ),
    ];
    let with_mark = |arguments: &serde_json::Value, mark: Option<&str>| {
        let mut made = arguments.clone();
        if let (Some(mark), Some(object)) = (mark, made.as_object_mut()) {
            object.insert("mark".to_owned(), json!(mark));
        }
        made
    };
    for (command, arguments) in &commands {
        for (what, mark) in [
            ("the earlier account's mark", Some(ada.as_str())),
            ("no mark", None),
        ] {
            let said = companion.call(command, with_mark(arguments, mark)).err();
            assert!(
                said.as_ref().is_some_and(asks_to_sign_in),
                "{command} under {what} is refused in the sign-in words: {said:?}"
            );
        }
    }
    for method in [
        Method::DraftCreate,
        Method::DraftUpdate,
        Method::DraftDiscard,
        Method::AgentDraftAddAttachment,
        Method::AgentPromptSubmit,
    ] {
        assert_eq!(
            rig.control.sent(method),
            0,
            "the host was asked nothing: {method:?}"
        );
    }

    // Under the account now in force a command is not refused as a sign-out, and nor is the prompt
    // that names a draft. The prompt is not applied here: the draft it names is not one this host
    // knows, so what the case reads is the entry's stamp check, and the host's own record of an
    // applied prompt is read by the cases of the paired companion (`phone_uploads`, E1).
    for (command, arguments) in &commands {
        let answer = companion.call(command, with_mark(arguments, Some(grace.as_str())));
        assert!(
            !answer.as_ref().err().is_some_and(asks_to_sign_in),
            "{command} under the account in force is not refused as a sign-out: {answer:?}"
        );
    }
    rig.stop().await;
}

/// The signed-in member's last local record must survive a sweep until that
/// same member explicitly clears it on the current screen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_members_last_record_ends_only_after_a_reviewed_clear() {
    member_clear(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_changed_member_cannot_obtain_the_previous_members_late_reply() {
    member_clear(true).await;
}

async fn member_clear(switch_after_answer: bool) {
    use kr_protocol::scalars::{Digest256, U64};
    use kr_protocol::transfer::{
        AgentDraftAddAttachmentParams, AttachmentContribution, DraftCreateParams, InsertionMethod,
        UploadBeginParams, UploadFinishParams,
    };
    let rig = Rig::start_with(SERVED, 1).await;
    rig.connection(true).await;
    let c = rig.companion();
    let state = c.app.state::<companion_tauri::AppState>();
    let mark = state.account_of(true).await.unwrap().unwrap().to_hex();
    let paired = state.paired_for(Some(&mark)).await.unwrap();
    assert!(paired.account.is_some());
    let session = rig.session();
    let opening = "member-screen";
    assert_eq!(open(c, session, opening).unwrap()["state"], "open");
    let subject = json!({"sessionId":session,"sessionEpoch":"1"});

    // This role can review its own existing draft. Prepare an older, zero-byte
    // attachment in the fixture before testing the two owner calls.
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let host = &rig.fixture.host;
    let store = host.controller().transfer().service();
    let digest = Digest256::from_bytes(kr_cbor::sha256(&[]));
    let id = store
        .upload_begin(
            &actor,
            &UploadBeginParams {
                environment_id: paired.environment_id,
                session_id: Nullable::some(session),
                device_id: Nullable::null(),
                declared_byte_len: U64::ZERO,
                declared_digest: digest,
                declared_media_type: "application/octet-stream".to_owned(),
                original_file_name: "review.bin".to_owned(),
            },
            None,
            None,
        )
        .unwrap()
        .transfer_id;
    store
        .upload_finish(
            &actor,
            &UploadFinishParams {
                transfer_id: id,
                declared_byte_len: U64::ZERO,
                declared_digest: digest,
            },
            None,
        )
        .unwrap();
    let draft = store
        .draft_create(
            &actor,
            &DraftCreateParams {
                environment_id: paired.environment_id,
                session_id: Nullable::some(session),
                device_id: Nullable::null(),
                application_instance_id: Nullable::null(),
                text: String::new(),
            },
            None,
            None,
            None,
        )
        .unwrap()
        .draft;
    let bound = store
        .draft_add_attachment(
            &actor,
            &AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                transfer_id: id,
                contribution: AttachmentContribution {
                    operation_id: "attach".to_owned(),
                    accepted_media_types: vec!["application/octet-stream".to_owned()],
                    max_byte_len: U64::new(64),
                    max_count: U64::new(1),
                    insertion_method: InsertionMethod::ManualTerminalWorkflow,
                    external_destination: Nullable::null(),
                    model_media_capability: false,
                },
            },
            None,
            None,
        )
        .unwrap()
        .draft;
    let drafts = state.paired_drafts();
    drafts.keep_for_test(
        &paired,
        session,
        &net_support::on_the_session(host, session),
        Some(bound.draft_id),
        Some(bound.revision),
    );
    let root = companion_tauri::open_transfers::kept_in(rig.phone.data.path());
    let path = std::fs::read_dir(root)
        .unwrap()
        .flatten()
        .map(|f| f.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "draft"))
        .unwrap();
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["account"], mark);
    let grant = bound.attachments[0].read_grant.as_ref().unwrap();
    saved["attachments"] = json!(bound.attachments);
    saved["attachments"][0]["read_grant"]["host_path"] =
        json!(kr_protocol::hostinfo::export::withheld(
            kr_protocol::hostinfo::export::ContentClass::Path,
            &grant.host_path
        ));
    std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();

    let who = paired.who();
    assert!(state.holds_transfer(&who, id));
    assert!(!state.transfers().holds(&who, id));
    drafts.sweep(paired.clone(), &[], &|| true).await;
    assert!(state.holds_transfer(&who, id));
    assert_eq!(rig.control.sent(Method::DraftDiscard), 0);
    let request = json!({"subject":subject,"sessionId":session,"opening":opening,"mark":mark,
        "expected":{"draftId":bound.draft_id,"revision":bound.revision,"transferIds":[id]}});
    if switch_after_answer {
        // Keep the account's actual read reply on the test transport until the
        // membership changes. This is later than an entry or pre-send guard.
        let bytes = std::fs::read(&path).unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        *rig.control.next_review_reply.lock().unwrap() = Some(Arc::clone(&release));
        let call = c.start_call("draft_read", request.clone());
        rig.control
            .until_the_host_answers(1, Method::DraftRead)
            .await;
        assert!(rig.control.next_review_reply.lock().unwrap().is_none());
        assert!(!call.is_finished());
        rig.switches_to("grace").await;
        let changed = tokio::time::timeout(WATCHDOG, async {
            loop {
                if let Ok(Some(other)) = state.account_of(true).await
                    && other.to_hex() != mark
                {
                    break other;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        release.notify_one();
        let rejected = tokio::time::timeout(WATCHDOG, call)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        for value in [
            "review.bin".to_owned(),
            id.to_string(),
            bound.draft_id.to_string(),
        ] {
            assert!(!rejected.to_string().contains(&value));
        }
        let other = companion_tauri::open_transfers::Paired {
            account: Some(changed),
            ..paired.clone()
        };
        assert!(!drafts.kept(&other, session).unwrap().made);
        assert!(!state.holds_transfer(&other.who(), id));
        assert_eq!(drafts.kept(&paired, session).unwrap().attachments.len(), 1);
        assert!(state.holds_transfer(&who, id));
        assert!(asks_to_sign_in(&c.call("draft_end", request).unwrap_err()));
        assert_eq!(rig.control.sent(Method::DraftRead), 1);
        assert_eq!(rig.control.sent(Method::DraftDiscard), 0);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(store.draft(&actor, bound.draft_id).unwrap(), bound);
        assert_eq!(&store.read_grant(grant.grant_id).unwrap(), grant);
        rig.stop().await;
        println!(
            "CLEAR_MEMBER host_answer=held switch=1 exposed=0 discard=0 bytes=same grant=live"
        );
    } else {
        let seen = c.call("draft_read", request.clone()).unwrap();
        assert_eq!(
            seen,
            json!({"draftId":bound.draft_id,"revision":bound.revision,
            "attachments":[{"handle":{"transfer_id":id,"original_file_name":"review.bin","byte_len":"0"}}]})
        );
        assert_eq!(&store.read_grant(grant.grant_id).unwrap(), grant);
        c.call("draft_end", request).unwrap();
        assert!(!state.holds_transfer(&who, id));
        assert_eq!(
            store.read_grant(grant.grant_id).unwrap_err().code(),
            ErrorCode::PermissionDenied
        );
        assert_eq!(rig.control.sent(Method::DraftRead), 1);
        assert_eq!(rig.control.sent(Method::DraftDiscard), 1);
        assert_eq!(rig.control.sent(Method::AgentDraftAddAttachment), 0);
        assert_eq!(rig.control.sent(Method::UploadBegin), 0);
        rig.stop().await;
        println!(
            "MEMBER_CLEAR owner=verified sweep=kept review=1 discard=1 grant=revoked phone_uploads=0"
        );
    }
}
