//! Grants, the policy intersection, delegation, the revocation cascade and the authority feed.
//!
//! Section 10's grant rules, section 17's membership rule, section 19's delegation rule and
//! section 24's revalidation rule are all the same shape: something that was true when a grant was
//! issued stops being true, and the host has to notice on the next request rather than on the next
//! reconnection. So every test here changes one fact and then asks the host, rather than asking it
//! once and trusting the answer.

use std::sync::Arc;

use kr_controller::grants::policy::UtcFloor;
use std::time::Duration;

mod net_support;
mod organisation_support;

/// A boot of the machine's own order counter, for a store that records where an access began.
fn boot() -> kr_controller::boots::BootClock {
    kr_controller::boots::BootClock::new(
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        kr_protocol::ids::BootEpoch::new(1),
    )
}

use kr_controller::grants::feed::Basis;
use kr_controller::grants::organisation::LeasePresentation;
use kr_controller::grants::{
    AccessRequest, AuthorityFeed, FeedRefusal, GrantDirectory, GrantRecord, HostPolicy,
    MAX_GRANTS_PER_TREE, Refusal, decide, rights_for, unconditional_rights_for,
};
use kr_controller::service::{Audience, Controller, ControllerSetup};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::account::MembershipLease;
use kr_protocol::actor::ActorIngress;
use kr_protocol::authority::{CapabilityRequirement, EffectClass};
use kr_protocol::grant::{
    EnvironmentSelector, Grant, GrantExpiry, HistoryScope, OrganisationRequirement, SessionSelector,
};
use kr_protocol::ids::{
    AccountId, AuthorityRevision, BuildId, DeviceId, EnvironmentId, GrantId, OrganisationId,
    RevocationRequestId, SessionId,
};
use kr_protocol::method::{Method, lookup};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable, Signature64, TimestampMs, Uuid};
use kr_protocol::sharing::{MembershipRefusal, OfflineValidityPolicy};
use kr_transport::clock::{ContinuousClock as _, ManualClock};

use organisation_support::{Organisation, T, presented};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const VIEW: &[ActionRight] = &[ActionRight::SessionView];

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

fn grant_id(byte: u8) -> GrantId {
    GrantId::new(Uuid::from_bytes([byte; 16]))
}

fn device_id(byte: u8) -> DeviceId {
    DeviceId::new(Uuid::from_bytes([byte; 16]))
}

fn session_id(byte: u8) -> SessionId {
    SessionId::new(Uuid::from_bytes([byte; 16]))
}

/// The sessions a daemon has reached when it has reached the one every fixture grant names.
fn reached() -> std::collections::BTreeSet<SessionId> {
    [session_id(0xa0)].into_iter().collect()
}

fn environment_id(byte: u8) -> EnvironmentId {
    EnvironmentId::new(Uuid::from_bytes([byte; 16]))
}

fn no_history() -> HistoryScope {
    HistoryScope {
        lower_bound_ms: Nullable::null(),
        include_live_screen: false,
        named_questions: CanonicalSet::from_iter([]),
        named_approvals: CanonicalSet::from_iter([]),
    }
}

/// A grant with every field section 10 names filled in.
fn grant(id: u8, parent: Option<GrantId>, actions: &[ActionRight], expiry: GrantExpiry) -> Grant {
    Grant {
        grant_id: grant_id(id),
        parent_grant_id: Nullable(parent),
        issuer_device_id: device_id(0xf0),
        recipient_device_id: device_id(0xf1),
        authority_revision: AuthorityRevision::new(1),
        environment_selector: EnvironmentSelector::These {
            environment_ids: [environment_id(0xe0)].into_iter().collect(),
        },
        session_selector: SessionSelector::These {
            session_ids: [session_id(0xa0)].into_iter().collect(),
        },
        actions: actions.iter().copied().collect(),
        history: no_history(),
        expiry,
        organisation: Nullable::null(),
    }
}

/// A grant whose invitation has been redeemed, which is what a live grant is.
fn record(grant: Grant) -> GrantRecord {
    GrantRecord {
        session_id: Some(session_id(0xa0)),
        grant,
        issued_at_ms: 1_000,
        activated_at_ms: Some(1_000),
        revoked_at_ms: None,
        revoked_by_parent: None,
    }
}

/// A grant nobody has redeemed yet.
fn proposal(grant: Grant) -> GrantRecord {
    GrantRecord {
        activated_at_ms: None,
        ..record(grant)
    }
}

/// A withdrawal whose admission lapses while the store is waited for withdraws nothing.
///
/// The check a caller hands in runs inside the transaction, with the lock held, so what it decides
/// is what is true at the moment of the write rather than at the moment the request arrived.
#[test]
fn a_withdrawal_that_loses_its_admission_at_the_store_writes_nothing() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let second = Grant {
        grant_id: grant_id(2),
        ..grant(2, None, &[ActionRight::FilesRead], GrantExpiry::Never)
    };
    directory
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");
    directory
        .issue(&record(second.clone()), || Ok(()))
        .expect("written");

    let lapsed = || {
        Err(kr_controller::error::ControllerError::WindowExpired {
            detail: "the window shut while this waited for the store".to_owned(),
        })
    };

    let refused = directory
        .revoke(held.grant_id, 4_000, lapsed)
        .expect_err("a lapsed admission withdraws nothing");
    assert!(
        refused.to_string().contains("window"),
        "unexpected refusal: {refused}"
    );
    let stored = directory
        .record(held.grant_id)
        .expect("readable")
        .expect("present");
    assert!(
        stored.revoked_at_ms.is_none(),
        "the grant this would have withdrawn still stands"
    );
    assert!(
        directory.fence_owed().expect("readable").is_empty(),
        "and nothing is owed a fence, because nothing was withdrawn"
    );

    // The same of a device's whole set: the read happens, the withdrawal does not.
    let refused = directory
        .revoke_device(held.recipient_device_id, 4_100, lapsed, None)
        .expect_err("a lapsed admission withdraws nothing");
    assert!(
        refused.to_string().contains("window"),
        "unexpected refusal: {refused}"
    );
    for grant_id in [held.grant_id, second.grant_id] {
        assert!(
            directory
                .record(grant_id)
                .expect("readable")
                .expect("present")
                .revoked_at_ms
                .is_none(),
            "every grant that device holds still stands"
        );
    }

    // The check runs after the read, not before it: a revocation that names a grant this host does
    // not hold is refused by the read, and the check is never reached. Reading a subtree walks
    // every grant the host holds, so a check that ran before it would be a check with a read still
    // to come.
    let missing = directory.revoke(grant_id(9), 4_150, || {
        panic!("the check runs once the rows to withdraw have been read");
    });
    assert!(
        missing
            .expect_err("no such grant")
            .to_string()
            .contains("no such grant")
    );

    // And with an admission that still stands, the same call withdraws.
    directory
        .revoke(held.grant_id, 4_200, || Ok(()))
        .expect("revoked");
}

/// Every restrictive change writes one debt of its own, under an identity no other change writes,
/// in the transaction that is its restriction, and it survives the failure of the barrier that
/// would retire it. A revocation and a device's revocation each write one row however many grants
/// they withdraw; a repeat that withdraws nothing, and a proposal nobody redeemed, write none; and
/// two changes of the same authority write two rows, so neither can absorb the other.
#[test]
fn a_revocation_writes_its_fence_debt_down_before_the_fence_is_attempted() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    directory
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");
    let child = grant(
        3,
        Some(held.grant_id),
        &[ActionRight::SessionView],
        GrantExpiry::Never,
    );
    directory.issue(&record(child), || Ok(())).expect("written");

    assert!(
        directory.fence_owed().expect("readable").is_empty(),
        "nothing is owed before anything is revoked"
    );
    let first = directory
        .revoke(held.grant_id, 4_000, || Ok(()))
        .expect("revoked")
        .debt
        .expect("a live withdrawal owes a fence");
    assert_eq!(
        directory.fence_owed().expect("readable"),
        vec![first],
        "one row for the whole subtree, written in the same transaction as the revocation"
    );
    assert_eq!(
        directory
            .revoke(held.grant_id, 4_050, || Ok(()))
            .expect("a repeat")
            .debt,
        None,
        "a repeat withdraws nothing and owes nothing more"
    );

    // A second revocation arrives while the first fence is still waiting. It owes a debt of its
    // own, and clearing what the first fence covered must not retire it.
    let second = grant(2, None, &[ActionRight::SessionView], GrantExpiry::Never);
    directory
        .issue(&record(second.clone()), || Ok(()))
        .expect("written");
    let second_debt = directory
        .revoke(second.grant_id, 4_100, || Ok(()))
        .expect("revoked")
        .debt
        .expect("a live withdrawal owes a fence");
    assert_ne!(second_debt, first);
    directory
        .fence_completed(&[first])
        .expect("the first fence finished");
    assert_eq!(
        directory.fence_owed().expect("readable"),
        vec![second_debt],
        "a revocation that arrived during a fence still owes one of its own"
    );
    directory
        .fence_completed(&[second_debt])
        .expect("the second fence finished");
    assert!(directory.fence_owed().expect("readable").is_empty());

    // A device's revocation withdraws both of its live grants under one row; a proposal nobody
    // redeemed takes nothing away and owes nothing.
    for (byte, live) in [(4, true), (5, true), (6, false)] {
        let held = grant(byte, None, &[ActionRight::SessionView], GrantExpiry::Never);
        let stored = if live { record(held) } else { proposal(held) };
        directory.issue(&stored, || Ok(())).expect("written");
    }
    let device = directory
        .revoke_device(device_id(0xf1), 4_200, || Ok(()), None)
        .expect("revoked");
    assert_eq!(device.revoked.len(), 3);
    assert_eq!(
        directory.fence_owed().expect("readable"),
        vec![device.debt.expect("a live withdrawal owes a fence")]
    );
    directory
        .fence_completed(&directory.fence_owed().expect("readable"))
        .expect("finished");

    // Two changes of the same thing, each writing its own debt before its restriction, are two
    // rows under two identities.
    let one = directory.owe_fence("a change", 4_300).expect("written");
    let other = directory.owe_fence("a change", 4_300).expect("written");
    assert_ne!(one, other);
    let owed: std::collections::BTreeSet<_> = directory
        .fence_owed()
        .expect("readable")
        .into_iter()
        .collect();
    assert_eq!(owed, [one, other].into_iter().collect());
}

/// A voice grant's withdrawal owes no fence, on every revocation path, while no close forwarded
/// under it can still run at a worker. A voice grant and the call under it write no row, whether
/// the grant itself or the device holding it is revoked. A grant delegated from a voice grant that
/// does not carry `voice.use` is not a voice grant, and the change that withdraws it writes its one
/// row.
#[test]
fn a_voice_grants_withdrawal_owes_no_fence() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let voice_rights = [ActionRight::VoiceUse, ActionRight::SessionView];
    let standing = grant(1, None, &voice_rights, GrantExpiry::Never);
    directory
        .issue(&record(standing.clone()), || Ok(()))
        .expect("written");
    let call = grant(
        2,
        Some(standing.grant_id),
        &voice_rights,
        GrantExpiry::Never,
    );
    directory.issue(&record(call), || Ok(())).expect("written");
    let withdrawn = directory
        .revoke(standing.grant_id, 4_000, || Ok(()))
        .expect("revoked");
    assert_eq!(withdrawn.revoked.len(), 2, "the call went with its grant");
    assert_eq!(
        withdrawn.debt, None,
        "a voice grant's withdrawal owes no fence"
    );
    assert!(directory.fence_owed().expect("readable").is_empty());

    // The device's revocation withdraws its voice grants under no row either.
    let other = grant(3, None, &voice_rights, GrantExpiry::Never);
    directory.issue(&record(other), || Ok(())).expect("written");
    let device = directory
        .revoke_device(device_id(0xf1), 4_100, || Ok(()), None)
        .expect("revoked");
    assert_eq!(device.revoked.len(), 1);
    assert_eq!(device.debt, None);
    assert!(directory.fence_owed().expect("readable").is_empty());

    // The control: a grant delegated from a voice grant that carries no voice right owes the row
    // its withdrawal writes.
    let sharing = grant(
        4,
        None,
        &[
            ActionRight::VoiceUse,
            ActionRight::SessionView,
            ActionRight::SessionShare,
        ],
        GrantExpiry::Never,
    );
    directory
        .issue(&record(sharing.clone()), || Ok(()))
        .expect("written");
    let delegated = grant(
        5,
        Some(sharing.grant_id),
        &[ActionRight::SessionView],
        GrantExpiry::Never,
    );
    directory
        .issue(&record(delegated), || Ok(()))
        .expect("written");
    let withdrawn = directory
        .revoke(sharing.grant_id, 4_200, || Ok(()))
        .expect("revoked");
    assert_eq!(withdrawn.revoked.len(), 2);
    assert_eq!(
        directory.fence_owed().expect("readable"),
        vec![withdrawn.debt.expect("the delegated grant owes a fence")]
    );
}

/// A voice grant's withdrawal owes a fence while a close forwarded under it can still run at a
/// worker, whether the grant is revoked, replaced or revoked with its device. Once the hold on the
/// close is let go, the same withdrawal owes none. A close held under another voice grant is no
/// reason to fence this one.
#[test]
fn a_voice_grants_withdrawal_owes_a_fence_while_a_close_is_held_under_it() {
    let voice_rights = [ActionRight::VoiceUse, ActionRight::SessionView];
    for path in ["revoke", "replace", "revoke_device"] {
        let directory = GrantDirectory::in_memory().expect("a grant store");
        let standing = grant(1, None, &voice_rights, GrantExpiry::Never);
        directory
            .issue(&record(standing.clone()), || Ok(()))
            .expect("written");
        let call = grant(
            2,
            Some(standing.grant_id),
            &voice_rights,
            GrantExpiry::Never,
        );
        directory
            .issue(&record(call.clone()), || Ok(()))
            .expect("written");

        // A close held under the call, withdrawn through the standing grant it descends from.
        let held = directory.hold_forward(call.grant_id);
        let withdrawn = match path {
            "revoke" => directory
                .revoke(standing.grant_id, 4_000, || Ok(()))
                .expect("revoked"),
            "replace" => directory
                .replace(
                    Some(standing.grant_id),
                    4_000,
                    &record(grant(9, None, &voice_rights, GrantExpiry::Never)),
                    || Ok(()),
                )
                .expect("replaced")
                .expect("the old grant was withdrawn"),
            _ => directory
                .revoke_device(call.recipient_device_id, 4_000, || Ok(()), None)
                .expect("revoked"),
        };
        assert!(withdrawn.debt.is_some(), "a close can still run: {path}");
        assert_eq!(
            directory.fence_owed().expect("readable"),
            vec![withdrawn.debt.expect("a debt")],
            "{path}"
        );
        drop(held);
    }

    // A close held under one call is no reason to fence another's withdrawal, and once it is let
    // go nothing is owed for its own.
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let call = grant(2, None, &voice_rights, GrantExpiry::Never);
    let elsewhere = grant(3, None, &voice_rights, GrantExpiry::Never);
    for each in [&call, &elsewhere] {
        directory
            .issue(&record(each.clone()), || Ok(()))
            .expect("written");
    }
    let held = directory.hold_forward(call.grant_id);
    let unrelated = directory
        .revoke(elsewhere.grant_id, 4_100, || Ok(()))
        .expect("revoked");
    assert_eq!(unrelated.debt, None, "that close is not under this grant");
    drop(held);
    let let_go = directory
        .revoke(call.grant_id, 4_200, || Ok(()))
        .expect("revoked");
    assert_eq!(let_go.debt, None, "and a close let go owes nothing");
}

/// A grant replaced in place is withdrawn and its replacement written in one transaction. The
/// replacement is refused part way, at the write of the new grant, after the withdrawal has been
/// made inside the transaction, and the withdrawal goes with it: the grant it replaced stands,
/// every grant delegated from it stands, and the fence the withdrawal would have owed is not owed.
/// The control: written, the replacement withdraws the whole subtree and returns its one debt.
#[test]
fn a_replacement_the_store_cannot_write_withdraws_nothing() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let voice_rights = [ActionRight::VoiceUse, ActionRight::SessionView];
    let standing = grant(
        1,
        None,
        &[
            ActionRight::VoiceUse,
            ActionRight::SessionView,
            ActionRight::SessionShare,
        ],
        GrantExpiry::Never,
    );
    directory
        .issue(&record(standing.clone()), || Ok(()))
        .expect("written");
    let call = grant(
        2,
        Some(standing.grant_id),
        &voice_rights,
        GrantExpiry::Never,
    );
    directory
        .issue(&record(call.clone()), || Ok(()))
        .expect("written");
    let delegated = grant(
        3,
        Some(standing.grant_id),
        &[ActionRight::SessionView],
        GrantExpiry::Never,
    );
    directory
        .issue(&record(delegated.clone()), || Ok(()))
        .expect("written");
    let live = |id: GrantId| {
        directory
            .record(id)
            .expect("readable")
            .expect("held")
            .revoked_at_ms
            .is_none()
    };

    // A replacement that reuses an identity the store holds: the write of it is refused after the
    // subtree was withdrawn inside the transaction.
    let clashing = record(grant(2, None, &voice_rights, GrantExpiry::Never));
    directory
        .replace(Some(standing.grant_id), 5_000, &clashing, || Ok(()))
        .expect_err("the replacement cannot be written");
    assert!(live(standing.grant_id), "the replaced grant stands");
    assert!(live(call.grant_id), "and so does the call under it");
    assert!(live(delegated.grant_id), "and so does what was delegated");
    assert!(
        directory.fence_owed().expect("readable").is_empty(),
        "the fence the withdrawal would have owed was rolled back with it"
    );

    // An admission that lapses at the store changes nothing either, as for a withdrawal alone.
    let replacement = record(grant(4, None, &voice_rights, GrantExpiry::Never));
    directory
        .replace(Some(standing.grant_id), 5_100, &replacement, || {
            Err(kr_controller::error::ControllerError::PermissionDenied {
                detail: "the admission no longer stands".to_owned(),
            })
        })
        .expect_err("the admission lapsed");
    assert!(live(standing.grant_id));
    assert!(
        directory
            .record(replacement.grant.grant_id)
            .expect("readable")
            .is_none()
    );

    // The control: written, the replacement withdraws the whole subtree, and the debt the
    // delegated grant's withdrawal owes comes back for the caller to publish.
    let revocation = directory
        .replace(Some(standing.grant_id), 5_200, &replacement, || Ok(()))
        .expect("the replacement is written")
        .expect("it withdrew the grant it replaced");
    assert_eq!(revocation.revoked.len(), 3);
    assert!(!live(standing.grant_id));
    assert!(!live(call.grant_id));
    assert!(!live(delegated.grant_id));
    assert!(live(replacement.grant.grant_id));
    assert_eq!(
        directory.fence_owed().expect("readable"),
        vec![revocation.debt.expect("the delegated grant owes a fence")]
    );
}

/// A store an earlier build wrote keyed its fence debt by what it withdrew. That debt is still
/// owed: it comes forward as one debt under the identity it had, which a barrier retires like any
/// other, and a second opening changes nothing.
#[test]
fn a_fence_debt_an_earlier_build_wrote_is_still_owed() {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("grants.sqlite3");
    {
        let earlier = rusqlite::Connection::open(&path).expect("opens");
        earlier
            .execute_batch(
                "CREATE TABLE fence_debt (
                     grant_id       BLOB PRIMARY KEY NOT NULL,
                     recorded_at_ms INTEGER NOT NULL
                 );
                 INSERT INTO fence_debt (grant_id, recorded_at_ms)
                     VALUES (x'07070707070707070707070707070707', 1000);",
            )
            .expect("the earlier shape");
    }
    let store = GrantDirectory::open(&path).expect("the store opens and comes forward");
    let owed = store.fence_owed().expect("readable");
    assert_eq!(owed.len(), 1, "the earlier debt is still owed");
    drop(store);
    let store = GrantDirectory::open(&path).expect("a second opening");
    assert_eq!(store.fence_owed().expect("readable"), owed);
    store.fence_completed(&owed).expect("a barrier retires it");
    assert!(store.fence_owed().expect("readable").is_empty());
}

/// A claim excludes every other attempt, however long its own attempt runs, and an attempt that
/// ends without recording what it did leaves the action unfinished: no later attempt is given the
/// claim, however long after.
///
/// KR-REQ-09.08, the part about an attempt that ends without recording what it did: the action
/// stays unfinished and no later attempt is given the claim, however long after, and no other
/// attempt is admitted while the claim stands.
#[test]
fn a_claim_excludes_every_other_attempt_and_is_never_taken_over() {
    use kr_controller::grants::{ActionClaim, ActionRecord};
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::ActionId;

    let directory = GrantDirectory::in_memory().expect("a grant store");
    let actor = kr_protocol::ids::ActorId::new("device:phone").expect("a principal");
    let action = ActionId::new(Uuid::from_bytes([5; 16]));
    let digest = kr_protocol::scalars::Digest256::from_bytes([7; 32]);
    let recorded = |action: ActionId, at_ms: u64| match directory
        .claim_action(&actor, action, &digest, at_ms)
        .expect("readable")
    {
        ActionClaim::Recorded(record) => record,
        ActionClaim::Claimed { .. } => panic!("a later attempt was given the claim"),
    };

    let ActionClaim::Claimed { hold } = directory
        .claim_action(&actor, action, &digest, 1_000)
        .expect("claimed")
    else {
        panic!("the first attempt claims the action");
    };
    assert_eq!(
        recorded(action, 1_001),
        ActionRecord::InFlight,
        "a second attempt under one action identifier does not reach the effect"
    );
    assert_eq!(
        recorded(
            action,
            1_000 + kr_protocol::limits::MAX_MUTATION_TTL.get() + 1
        ),
        ActionRecord::InFlight,
        "an attempt running for longer than any mutation is admitted for still holds its claim"
    );

    // A different payload under the same identifier is a conflict, not a second attempt.
    let other = kr_protocol::scalars::Digest256::from_bytes([8; 32]);
    directory
        .claim_action(&actor, action, &other, 1_002)
        .expect_err("a reused identifier with a different payload");

    // The first attempt ends without recording what it did. It is never performed again.
    drop(hold);
    assert_eq!(recorded(action, u64::MAX / 2), ActionRecord::Unfinished);
    assert_eq!(
        directory
            .recorded_action(&actor, action, &digest)
            .expect("readable"),
        Some(ActionRecord::Unfinished)
    );

    // An action whose attempt recorded its result is answered with it, and the first answer is
    // never replaced.
    let answered = ActionId::new(Uuid::from_bytes([6; 16]));
    let ActionClaim::Claimed { hold } = directory
        .claim_action(&actor, answered, &digest, 2_000)
        .expect("claimed")
    else {
        panic!("the first attempt claims the action");
    };
    directory
        .retain_result(&hold, b"first", 2_001)
        .expect("recorded");
    directory
        .retain_result(&hold, b"second", 2_002)
        .expect("a completed receipt is not replaced");
    directory
        .retain_refusal(&hold, ErrorCode::PermissionDenied, "later", 2_003)
        .expect("nor replaced by a refusal");
    drop(hold);
    assert_eq!(
        recorded(answered, 2_004),
        ActionRecord::Answered {
            result: b"first".to_vec(),
            reads: None
        }
    );

    // A refusal the action was decided against is its answer from then on.
    let refused = ActionId::new(Uuid::from_bytes([7; 16]));
    let ActionClaim::Claimed { hold } = directory
        .claim_action(&actor, refused, &digest, 3_000)
        .expect("claimed")
    else {
        panic!("the first attempt claims the action");
    };
    directory
        .retain_refusal(
            &hold,
            ErrorCode::PermissionDenied,
            "the parent has been revoked",
            3_001,
        )
        .expect("recorded");
    drop(hold);
    assert_eq!(
        directory
            .recorded_action(&actor, refused, &digest)
            .expect("readable"),
        Some(ActionRecord::Refused {
            code: ErrorCode::PermissionDenied,
            detail: "the parent has been revoked".to_owned(),
        })
    );
}

/// A claim whose attempt answered with nothing it has to keep is given back, so the identifier is
/// as if no attempt had claimed it; a claim that holds an answer or a refusal never is, because
/// that is what a retry is owed.
#[test]
fn a_claim_that_kept_nothing_is_given_back_and_one_that_kept_an_answer_never_is() {
    use kr_controller::grants::{ActionClaim, ActionRecord};
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::ActionId;

    let directory = GrantDirectory::in_memory().expect("a grant store");
    let actor = kr_protocol::ids::ActorId::new("device:phone").expect("a principal");
    let digest = kr_protocol::scalars::Digest256::from_bytes([7; 32]);
    let other = kr_protocol::scalars::Digest256::from_bytes([8; 32]);
    let claim = |action: ActionId, digest: &kr_protocol::scalars::Digest256| {
        directory
            .claim_action(&actor, action, digest, 1_000)
            .expect("readable")
    };

    // Given back, the identifier is a first request again, whatever its payload.
    let action = ActionId::new(Uuid::from_bytes([1; 16]));
    let ActionClaim::Claimed { hold } = claim(action, &digest) else {
        panic!("the first attempt claims the action");
    };
    directory.release_claim(hold).expect("given back");
    let ActionClaim::Claimed { hold: second } = claim(action, &other) else {
        panic!("a request under a given-back identifier claims it afresh");
    };
    assert!(
        matches!(
            claim(action, &other),
            ActionClaim::Recorded(ActionRecord::InFlight)
        ),
        "the attempt that claimed it afresh is the one that holds it"
    );
    drop(second);

    // Never given back once it holds an answer or a refusal.
    let answered = ActionId::new(Uuid::from_bytes([2; 16]));
    let ActionClaim::Claimed { hold } = claim(answered, &digest) else {
        panic!("claimed");
    };
    directory
        .retain_result(&hold, b"kept", 1_001)
        .expect("kept");
    directory.release_claim(hold).expect("asked");
    assert_eq!(
        directory
            .recorded_action(&actor, answered, &digest)
            .expect("readable"),
        Some(ActionRecord::Answered {
            result: b"kept".to_vec(),
            reads: None
        })
    );
    let refused = ActionId::new(Uuid::from_bytes([3; 16]));
    let ActionClaim::Claimed { hold } = claim(refused, &digest) else {
        panic!("claimed");
    };
    directory
        .retain_refusal(&hold, ErrorCode::PermissionDenied, "no", 1_001)
        .expect("kept");
    directory.release_claim(hold).expect("asked");
    assert_eq!(
        directory
            .recorded_action(&actor, refused, &digest)
            .expect("readable"),
        Some(ActionRecord::Refused {
            code: ErrorCode::PermissionDenied,
            detail: "no".to_owned()
        })
    );
}

/// A delegation identifier is spent for the device that submitted it, and stays spent until the
/// caller says it may be forgotten: a store told nothing forgets nothing. A spend is taken back only
/// under the action that made it.
#[test]
fn a_spent_delegation_stays_spent_until_the_caller_says_it_may_be_forgotten() {
    use kr_protocol::ids::ActionId;

    let directory = GrantDirectory::in_memory().expect("a grant store");
    let phone = device_id(1);
    let tablet = device_id(2);
    let first = ActionId::new(Uuid::from_bytes([1; 16]));
    let second = ActionId::new(Uuid::from_bytes([2; 16]));
    let spend = |device, action, now_ms, forget_before_ms| {
        directory
            .spend_delegation(device, "item_one", action, now_ms, forget_before_ms)
            .expect("asked")
    };

    assert!(spend(phone, first, 1_000, None));
    assert!(
        !spend(phone, second, 1_001, None),
        "the same identifier for the same device is the same delegation"
    );
    assert!(
        spend(tablet, second, 1_002, None),
        "another device's identifier is its own"
    );

    // Taken back under the action that made it, and only under that one.
    directory
        .release_delegation(phone, "item_one", second)
        .expect("asked");
    assert!(
        !spend(phone, second, 1_003, None),
        "another action's release leaves it spent"
    );
    directory
        .release_delegation(phone, "item_one", first)
        .expect("released");
    assert!(spend(phone, second, 2_000, None), "spent again at 2000");

    // Told nothing, the store forgets nothing however late it is asked; told to forget what was
    // spent before a moment, it forgets that and not what was spent at it.
    assert!(!spend(phone, first, 9_000_000, None));
    assert!(!spend(phone, first, 9_000_001, Some(2_000)));
    assert!(spend(phone, first, 9_000_002, Some(2_001)));
}

/// A claim whose attempt ended before it recorded anything is settled from what the daemon's own
/// record shows, once: never over an answer or a refusal the claim already holds, never under an
/// attempt that still holds the claim, and never for an action nobody claimed.
#[test]
fn a_claim_left_unfinished_is_settled_once_and_only_where_nothing_holds_it() {
    use kr_controller::grants::{ActionClaim, ActionRecord};
    use kr_protocol::ids::ActionId;

    let directory = GrantDirectory::in_memory().expect("a grant store");
    let actor = kr_protocol::ids::ActorId::new("local:501").expect("a principal");
    let digest = kr_protocol::scalars::Digest256::from_bytes([3; 32]);
    let claim = |byte: u8| {
        let action = ActionId::new(Uuid::from_bytes([byte; 16]));
        match directory
            .claim_action(&actor, action, &digest, 1_000)
            .expect("claimed")
        {
            ActionClaim::Claimed { hold } => (action, hold),
            ActionClaim::Recorded(record) => panic!("already claimed: {record:?}"),
        }
    };

    // A claim an attempt still holds is that attempt's to answer.
    let (held, hold) = claim(1);
    assert!(
        !directory
            .settle_unfinished(&actor, held, b"settled", 2_000)
            .expect("asked"),
        "a held claim is not settled over its attempt"
    );
    assert_eq!(
        directory
            .recorded_action(&actor, held, &digest)
            .expect("readable"),
        Some(ActionRecord::InFlight)
    );

    // Once the attempt has ended without recording anything, the claim takes the answer, once.
    drop(hold);
    assert!(
        directory
            .settle_unfinished(&actor, held, b"settled", 2_001)
            .expect("settled")
    );
    assert!(
        !directory
            .settle_unfinished(&actor, held, b"again", 2_002)
            .expect("asked"),
        "an answered claim is never settled again"
    );
    assert_eq!(
        directory
            .recorded_action(&actor, held, &digest)
            .expect("readable"),
        Some(ActionRecord::Answered {
            result: b"settled".to_vec(),
            reads: None
        })
    );

    // A refusal the claim holds is its answer, and is not replaced by a result.
    let (refused, hold) = claim(2);
    directory
        .retain_refusal(
            &hold,
            kr_protocol::error::ErrorCode::PermissionDenied,
            "refused",
            3_000,
        )
        .expect("recorded");
    drop(hold);
    assert!(
        !directory
            .settle_unfinished(&actor, refused, b"settled", 3_001)
            .expect("asked")
    );

    // An action nobody claimed has no row to settle, and the claim it would have is not made.
    let unclaimed = ActionId::new(Uuid::from_bytes([3; 16]));
    assert!(
        !directory
            .settle_unfinished(&actor, unclaimed, b"settled", 4_000)
            .expect("asked")
    );
    assert!(
        directory
            .recorded_action(&actor, unclaimed, &digest)
            .expect("readable")
            .is_none()
    );
}

/// A revocation an action performs writes what it withdrew beside the action's claim, in the
/// transaction that withdraws: all of it, or nothing when the withdrawal is refused, and once.
///
/// KR-REQ-09.08, the part about what a claimed revocation records: it writes what it withdrew
/// beside the action's claim, in the transaction that withdraws, all of it or nothing when the
/// withdrawal is refused, and once.
#[test]
fn a_claimed_revocation_writes_what_it_withdrew_beside_its_claim() {
    use kr_controller::grants::ActionClaim;
    use kr_protocol::ids::ActionId;

    let directory = GrantDirectory::in_memory().expect("a grant store");
    let actor = kr_protocol::ids::ActorId::new("local:501").expect("a principal");
    let digest = kr_protocol::scalars::Digest256::from_bytes([3; 32]);
    let claimed = |byte: u8| {
        let action = ActionId::new(Uuid::from_bytes([byte; 16]));
        match directory
            .claim_action(&actor, action, &digest, 1_000)
            .expect("claimed")
        {
            ActionClaim::Claimed { hold } => (action, hold),
            ActionClaim::Recorded(record) => panic!("already claimed: {record:?}"),
        }
    };
    let parent = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let child = Grant {
        grant_id: grant_id(2),
        parent_grant_id: Nullable::some(parent.grant_id),
        recipient_device_id: device_id(0xf2),
        ..parent.clone()
    };
    let other = Grant {
        recipient_device_id: device_id(0xf3),
        ..grant(3, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    for held in [&parent, &child, &other] {
        directory
            .issue(&record(held.clone()), || Ok(()))
            .expect("written");
    }

    // A withdrawal refused inside its transaction writes neither the rows nor the record.
    let (refused, hold) = claimed(0x10);
    directory
        .revoke_claimed(
            parent.grant_id,
            kr_controller::grants::Scope::Host,
            4_000,
            || {
                Err(kr_controller::error::ControllerError::PermissionDenied {
                    detail: "the admission lapsed".to_owned(),
                })
            },
            Some(&hold),
        )
        .expect_err("refused");
    drop(hold);
    assert_eq!(
        directory
            .recorded_withdrawal(&actor, refused)
            .expect("readable"),
        Some(Vec::new()),
        "a claim no revocation committed under withdrew nothing"
    );

    let (revoked, hold) = claimed(0x11);
    directory
        .revoke_claimed(
            parent.grant_id,
            kr_controller::grants::Scope::Host,
            4_100,
            || Ok(()),
            Some(&hold),
        )
        .expect("withdrawn");
    // One claim, one withdrawal: a second under the same claim is refused, and withdraws nothing.
    directory
        .revoke_claimed(
            other.grant_id,
            kr_controller::grants::Scope::Host,
            4_200,
            || Ok(()),
            Some(&hold),
        )
        .expect_err("the claim already records a withdrawal");
    drop(hold);
    assert_eq!(
        directory
            .recorded_withdrawal(&actor, revoked)
            .expect("readable"),
        Some(vec![parent.grant_id, child.grant_id])
    );
    assert!(
        directory
            .record(other.grant_id)
            .expect("readable")
            .expect("present")
            .revoked_at_ms
            .is_none()
    );

    let (device, hold) = claimed(0x12);
    directory
        .revoke_device(device_id(0xf3), 4_300, || Ok(()), Some(&hold))
        .expect("withdrawn");
    drop(hold);
    assert_eq!(
        directory
            .recorded_withdrawal(&actor, device)
            .expect("readable"),
        Some(vec![other.grant_id])
    );
}

/// A receipts table an earlier build wrote, with the lease column that let a later attempt take
/// over an old claim, is brought to this build's shape once: the column goes, every row stays, and
/// a claim that had no result is unfinished rather than one a later attempt can take. What such a
/// claim's revocation withdrew was never kept, so it reads as not known, not as nothing.
///
/// KR-REQ-09.08, the part about a receipts table an earlier build wrote: a claim that had no result
/// becomes unfinished rather than one a later attempt can take, and what its revocation withdrew
/// reads as not known, not as nothing.
#[test]
fn an_earlier_receipts_table_migrates_once_and_its_open_claims_are_unfinished() {
    use kr_controller::grants::{ActionClaim, ActionRecord};
    use kr_protocol::ids::ActionId;

    let directory_path = tempfile::TempDir::new().expect("a directory on the internal disk");
    let path = directory_path.path().join("registry.sqlite3");
    let actor = kr_protocol::ids::ActorId::new("local:501").expect("a principal");
    let digest = kr_protocol::scalars::Digest256::from_bytes([9; 32]);
    let answered = ActionId::new(Uuid::from_bytes([1; 16]));
    let open = ActionId::new(Uuid::from_bytes([2; 16]));
    {
        let earlier = rusqlite::Connection::open(&path).expect("opens the store");
        earlier
            .execute_batch(
                "CREATE TABLE authority_receipts (
                     actor_id       TEXT NOT NULL,
                     action_id      BLOB NOT NULL,
                     payload_digest BLOB NOT NULL,
                     claimed_at_ms  INTEGER NOT NULL,
                     leased_at_ms   INTEGER NOT NULL,
                     result         BLOB,
                     recorded_at_ms INTEGER,
                     PRIMARY KEY (actor_id, action_id)
                 );",
            )
            .expect("the earlier shape");
        for (action, result) in [(answered, Some(b"done".to_vec())), (open, None)] {
            earlier
                .execute(
                    "INSERT INTO authority_receipts VALUES (?1, ?2, ?3, 1000, 1000, ?4, NULL)",
                    rusqlite::params![
                        actor.as_str(),
                        action.get().as_bytes().as_slice(),
                        digest.as_bytes().as_slice(),
                        result,
                    ],
                )
                .expect("a row an earlier build wrote");
        }
    }

    for _ in 0..2 {
        let directory = GrantDirectory::open(&path).expect("the store opens");
        assert_eq!(
            directory
                .recorded_action(&actor, answered, &digest)
                .expect("readable"),
            Some(ActionRecord::Answered {
                result: b"done".to_vec(),
                reads: None
            })
        );
        match directory
            .claim_action(&actor, open, &digest, u64::MAX / 2)
            .expect("readable")
        {
            ActionClaim::Recorded(record) => assert_eq!(record, ActionRecord::Unfinished),
            ActionClaim::Claimed { .. } => panic!("an earlier build's open claim was taken over"),
        }
        assert_eq!(
            directory
                .recorded_withdrawal(&actor, open)
                .expect("readable"),
            None,
            "an earlier build kept no record of what the claim's revocation withdrew"
        );
    }
    let columns: Vec<String> = rusqlite::Connection::open(&path)
        .expect("opens the store")
        .prepare("SELECT name FROM pragma_table_info('authority_receipts') ORDER BY cid")
        .expect("the columns")
        .query_map([], |row| row.get(0))
        .expect("the columns")
        .collect::<rusqlite::Result<Vec<String>>>()
        .expect("the columns");
    assert!(
        !columns.iter().any(|column| column == "leased_at_ms"),
        "{columns:?}"
    );
    assert!(
        columns.iter().any(|column| column == "refusal_code"),
        "{columns:?}"
    );
    assert!(
        columns.iter().any(|column| column == "withdrawn"),
        "{columns:?}"
    );
}

/// A grant that was written and never redeemed authorises nothing.
#[test]
fn a_grant_whose_invitation_was_never_redeemed_decides_nothing() {
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    assert_eq!(
        decide(
            &held,
            &proposal(held.clone()),
            &mut policy,
            request(Method::SessionRead, 1_000)
        ),
        Err(Refusal::NotRedeemed {
            grant_id: held.grant_id
        }),
        "a proposal is not authority"
    );
    // The same grant, redeemed, decides.
    decide(
        &held,
        &record(held.clone()),
        &mut policy,
        request(Method::SessionRead, 1_000),
    )
    .expect("a redeemed grant decides");
}

fn account() -> AccountId {
    AccountId::new("3c9f2b7a-5d18-4a62-9c07-1f5b8e2d4a90").expect("an account identifier")
}

fn request(method: Method, now_ms: u64) -> AccessRequest {
    AccessRequest {
        method,
        ingress: ActorIngress::PairedDevice,
        environment_id: environment_id(0xe0),
        session_id: Some(session_id(0xa0)),
        claims_geometry: false,
        own_subject: None,
        now_ms,
        continuous_now: ManualClock::new().now(),
    }
}

/// An organisation whose second revision took over a day before `T`, enrolled in `policy` at `T`.
fn enrolled_organisation(policy: &mut HostPolicy, byte: u8) -> Organisation {
    let mut organisation = Organisation::new(byte, T - 2 * DAY_MS);
    organisation.rotate(T - DAY_MS);
    organisation.enrol(policy, T);
    organisation
}

/// A grant held by the recipient device that requires membership of `organisation_id` under the
/// enrolment revision `policy_revision`.
fn organisation_grant(
    organisation_id: OrganisationId,
    policy_revision: u64,
    rights: &[ActionRight],
) -> Grant {
    Grant {
        organisation: Nullable::some(OrganisationRequirement {
            organisation_id,
            policy_revision: AuthorityRevision::new(policy_revision),
        }),
        ..grant(1, None, rights, GrantExpiry::Never)
    }
}

/// Installs a fifteen-minute lease, issued at `issued_ms` by revision 2, for `account` on a key of
/// its own, presented by `device`, which it binds to that account and key.
fn install_lease_for(
    policy: &mut HostPolicy,
    organisation: &Organisation,
    device: DeviceId,
    account: &AccountId,
    issued_ms: u64,
    rights: &[ActionRight],
) -> MembershipLease {
    let key = organisation_support::device();
    let lease = organisation.lease(2, account, *key.public(), issued_ms, rights);
    policy
        .install_lease(LeasePresentation {
            device_id: device,
            ..presented(
                &lease,
                key.public(),
                issued_ms.max(T),
                ManualClock::new().now(),
                1,
            )
        })
        .expect("the lease is inside every rule section 17 states");
    lease
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.40: the record, the intersection, delegation and the cascade
// ---------------------------------------------------------------------------------------------

#[test]
fn a_grant_carries_every_field_section_ten_names() {
    let held = Grant {
        organisation: Nullable::some(OrganisationRequirement {
            organisation_id: OrganisationId::new(Uuid::from_bytes([0x21; 16])),
            policy_revision: AuthorityRevision::new(4),
        }),
        ..grant(
            1,
            Some(grant_id(2)),
            &[ActionRight::SessionView],
            GrantExpiry::Never,
        )
    };
    let encoded = kr_cbor::to_canonical_vec(&held).expect("a grant encodes");
    let read: Grant = kr_cbor::from_canonical_slice(&encoded, &kr_cbor::Limits::DEFAULT)
        .expect("a grant decodes");
    assert_eq!(read, held);

    // The fields section 10 lists, each one present and each one read back.
    assert_eq!(read.grant_id, grant_id(1));
    assert_eq!(read.parent_grant_id.as_ref(), Some(&grant_id(2)));
    assert_eq!(read.issuer_device_id, device_id(0xf0));
    assert_eq!(read.recipient_device_id, device_id(0xf1));
    assert_eq!(read.authority_revision, AuthorityRevision::new(1));
    assert!(read.environment_selector.admits(environment_id(0xe0)));
    assert!(read.session_selector.admits(session_id(0xa0)));
    assert!(read.permits(ActionRight::SessionView));
    assert_eq!(read.expiry, GrantExpiry::Never);
    assert!(read.organisation.is_present());
}

/// KR-REQ-10.49: earlier history is opt-in, so a stored grant that names no history cursor reaches
/// what was first seen at or after the moment its invitation was redeemed, whoever reads it. A
/// cursor it names stands, and a proposal nobody redeemed has no start to read it against.
#[test]
fn a_grant_with_no_history_cursor_is_read_from_the_moment_its_invitation_was_redeemed() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let held = GrantRecord {
        activated_at_ms: Some(4_000),
        ..record(grant(1, None, VIEW, GrantExpiry::Never))
    };
    let mut named = grant(2, None, VIEW, GrantExpiry::Never);
    named.history.lower_bound_ms = Nullable::some(TimestampMs::new(7));
    let waiting = proposal(grant(3, None, VIEW, GrantExpiry::Never));
    for stored in [&held, &record(named), &waiting] {
        directory.issue(stored, || Ok(())).expect("written");
    }

    let read = |id: u8| {
        directory
            .record(grant_id(id))
            .expect("readable")
            .expect("present")
            .grant
            .history
            .lower_bound_ms
            .as_ref()
            .map(|cursor| cursor.get())
    };
    assert_eq!(
        read(1),
        Some(4_000),
        "the moment the invitation was redeemed"
    );
    assert_eq!(read(2), Some(7), "a cursor the grant names stands");
    assert_eq!(read(3), None, "a proposal has no start");
}

/// KR-REQ-10.45: what a revocation reaches is every grant of its subtree that can still hold input
/// at a worker, and no more; of those, the ones that carry `terminal.input` are the ones a worker is
/// told. A grant revoked earlier whose fence is done and a proposal nobody redeemed are not in it,
/// so a subtree's old rows do not widen a fence, whatever other fence is owed meanwhile, even one
/// recorded at the same moment; a grant a concurrent revocation withdrew a moment before is, for as
/// long as that revocation's debt is on disk; and one that has run out by this host's clock is,
/// since the worker takes its lease at its own deadline on its own clock.
#[test]
fn a_revocation_reaches_the_grants_that_can_still_hold_input() {
    let now = kr_ipc::now_ms().get();
    let issued_to = |id: u8, rights: &[ActionRight], expiry: GrantExpiry| Grant {
        recipient_device_id: device_id(id),
        ..grant(id, Some(grant_id(1)), rights, expiry)
    };
    let typist = [ActionRight::SessionView, ActionRight::TerminalInput];
    let runs_out = GrantExpiry::At {
        expires_at_ms: TimestampMs::new(now + DAY_MS),
    };
    // The subtree below the root: two live children, one of them a viewer's, one revoked in each
    // test, one that runs out after a day, and a proposal.
    let build = |directory: &GrantDirectory| {
        let root = grant(1, None, &typist, GrantExpiry::Never);
        directory.issue(&record(root), || Ok(())).expect("root");
        for (grant, activated) in [
            (issued_to(2, &typist, GrantExpiry::Never), true),
            (issued_to(3, VIEW, GrantExpiry::Never), true),
            (issued_to(4, &typist, GrantExpiry::Never), true),
            (issued_to(5, &typist, runs_out), true),
            (issued_to(6, &typist, GrantExpiry::Never), false),
        ] {
            let stored = if activated {
                record(grant)
            } else {
                proposal(grant)
            };
            directory.issue(&stored, || Ok(())).expect("a descendant");
        }
    };
    let ids = |grants: &[u8]| grants.iter().map(|id| grant_id(*id)).collect::<Vec<_>>();

    // Grant 4 is revoked and its fence completed, while a fence that is another change's stays
    // owed at the very moment grant 4 was revoked at: nothing is owed for grant 4, and the other
    // debt does not bring it back.
    let directory = GrantDirectory::in_memory().expect("a grant store");
    build(&directory);
    directory
        .owe_fence("another change", now - 3_000)
        .expect("another change owes a fence");
    let early = directory
        .revoke(grant_id(4), now - 3_000, || Ok(()))
        .expect("the child is revoked");
    directory
        .fence_completed(&early.debt.into_iter().collect::<Vec<_>>())
        .expect("its fence is done");
    // Two days on, grant 5 has run out by this clock; the worker's is not this one.
    let revocation = directory
        .revoke(grant_id(1), now + 2 * DAY_MS, || Ok(()))
        .expect("the root is revoked");
    assert_eq!(
        revocation.reached,
        ids(&[1, 2, 3, 5]),
        "the live ones and one that has run out: not the one revoked and fenced, or the proposal"
    );
    assert_eq!(
        revocation.reached_holding_leases,
        ids(&[1, 2, 5]).into_iter().collect(),
        "and the viewer's grant is not one an input lease is held under"
    );

    // Grant 4 is revoked and its fence completed, and then another change owes a fence at the same
    // moment the clock reads: the moments the changes are made at are told apart, so that debt does
    // not stand for grant 4.
    let directory = GrantDirectory::in_memory().expect("a grant store");
    build(&directory);
    let early = directory
        .revoke(grant_id(4), now - 3_000, || Ok(()))
        .expect("the child is revoked");
    directory
        .fence_completed(&early.debt.into_iter().collect::<Vec<_>>())
        .expect("its fence is done");
    directory
        .owe_fence("another change", now - 3_000)
        .expect("another change owes a fence");
    let revocation = directory
        .revoke(grant_id(1), now, || Ok(()))
        .expect("the root is revoked");
    assert_eq!(revocation.reached, ids(&[1, 2, 3, 5]));

    // The same with grant 4 revoked a moment before and its fence still owed.
    let directory = GrantDirectory::in_memory().expect("a grant store");
    build(&directory);
    directory
        .revoke(grant_id(4), now - 1_000, || Ok(()))
        .expect("the child is revoked, and its debt stays on disk");
    let revocation = directory
        .revoke(grant_id(1), now, || Ok(()))
        .expect("the root is revoked");
    assert_eq!(
        revocation.reached,
        ids(&[1, 2, 3, 4, 5]),
        "a grant revoked a moment before, whose fence is owed, is reached; the proposal is not"
    );

    // A revocation of a grant that has run out is a revocation that reaches it: the debt it writes
    // is for a grant in the list, so a fence is never owed for nothing (a voice grant whose close
    // can still run is the one grant a debt is written for that holds no input).
    let directory = GrantDirectory::in_memory().expect("a grant store");
    build(&directory);
    let revocation = directory
        .revoke(grant_id(5), now + 2 * DAY_MS, || Ok(()))
        .expect("the grant that ran out is revoked");
    assert!(revocation.debt.is_some());
    assert_eq!(revocation.reached, ids(&[5]));

    // Revoking the device that holds the root takes its grants and everything delegated from them.
    let directory = GrantDirectory::in_memory().expect("a grant store");
    build(&directory);
    let revocation = directory
        .revoke_device(device_id(0xf1), now, || Ok(()), None)
        .expect("the device is revoked");
    assert_eq!(revocation.reached, ids(&[1, 2, 3, 4, 5]));
}

/// A grant delegated from `parent` to a device, for the tree-size cases.
fn delegated(id: u32, parent: GrantId) -> GrantRecord {
    let mut bytes = [0_u8; 16];
    bytes[..4].copy_from_slice(&id.to_be_bytes());
    bytes[15] = 0x77;
    GrantRecord {
        grant: Grant {
            grant_id: GrantId::new(Uuid::from_bytes(bytes)),
            recipient_device_id: device_id(0x30),
            ..grant(
                0,
                Some(parent),
                &[ActionRight::SessionView, ActionRight::TerminalInput],
                GrantExpiry::Never,
            )
        },
        ..record(grant(0, None, VIEW, GrantExpiry::Never))
    }
}

/// KR-REQ-10.45: a delegation tree holds at most [`MAX_GRANTS_PER_TREE`] grants that are not
/// revoked, so that what one revocation reaches is always named in full in one notice. The grant
/// after the last is refused with a quota error a client can show; a grant of another tree is not;
/// and the room comes back when a grant is withdrawn.
#[test]
fn a_delegation_tree_takes_no_grant_past_the_limit() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let typing = [ActionRight::SessionView, ActionRight::TerminalInput];
    let root = grant(1, None, &typing, GrantExpiry::Never);
    let other_root = grant(2, None, &typing, GrantExpiry::Never);
    directory
        .issue(&record(root.clone()), || Ok(()))
        .expect("root");
    directory
        .issue(&record(other_root.clone()), || Ok(()))
        .expect("another tree's root");

    // The root and a chain below it, then children, to the limit.
    let mut last = root.grant_id;
    for number in 1..u32::try_from(MAX_GRANTS_PER_TREE).expect("fits") {
        let next = delegated(number, last);
        last = next.grant.grant_id;
        directory.issue(&next, || Ok(())).expect("room in the tree");
    }
    let refused = directory
        .issue(&delegated(1_000_000, root.grant_id), || Ok(()))
        .expect_err("the tree is full");
    assert_eq!(refused.code(), kr_protocol::error::ErrorCode::QuotaExceeded);
    assert!(
        refused.to_string().contains("4096"),
        "the refusal says what the limit is: {refused}"
    );
    directory
        .issue(&delegated(1_000_001, other_root.grant_id), || Ok(()))
        .expect("another tree has room");

    // A grant withdrawn gives its room back once its fence is done, not before: until then a
    // revocation of the tree still reaches it.
    let withdrawn = directory
        .revoke(last, 5_000, || Ok(()))
        .expect("the end of the chain is withdrawn");
    directory
        .issue(&delegated(1_000_002, root.grant_id), || Ok(()))
        .expect_err("the withdrawn grant's fence is still owed");
    directory
        .fence_completed(&withdrawn.debt.into_iter().collect::<Vec<_>>())
        .expect("its fence is done");
    directory
        .issue(&delegated(1_000_002, root.grant_id), || Ok(()))
        .expect("room again");
}

/// KR-REQ-10.45: a tree that holds more grants than the limit, which only data from before the limit
/// can, takes no more live grants: the invitation of its last proposal is refused at redemption with
/// the quota error, and the proposal stays unredeemed. A tree at the limit redeems.
#[test]
fn a_tree_over_the_limit_redeems_no_invitation() {
    let temp = tempfile::tempdir().expect("a directory on the internal disk");
    let database = temp.path().join("grants.db");
    let directory = GrantDirectory::open(&database).expect("the grant store");
    let typing = [ActionRight::SessionView, ActionRight::TerminalInput];
    let root = grant(1, None, &typing, GrantExpiry::Never);
    directory
        .issue(&record(root.clone()), || Ok(()))
        .expect("root");
    for number in 1..u32::try_from(MAX_GRANTS_PER_TREE - 2).expect("fits") {
        directory
            .issue(&delegated(number, root.grant_id), || Ok(()))
            .expect("room in the tree");
    }

    // Two proposals, which make the tree hold the limit, each carried by an invitation.
    let now = kr_ipc::now_ms().get();
    let redeemer = device_id(0x31);
    let pending = |id: u32, invitation: u8| {
        let mut carried = delegated(id, root.grant_id);
        carried.grant.recipient_device_id = redeemer;
        carried.activated_at_ms = None;
        let preview = kr_protocol::sharing::InvitationPreview {
            invitation_id: kr_protocol::ids::InvitationId::new(Uuid::from_bytes([invitation; 16])),
            session_id: session_id(0xa0),
            environment_id: environment_id(0xe0),
            role: kr_protocol::sharing::SessionRole::Viewer,
            actions: carried.grant.actions.clone(),
            history: no_history(),
            expires_at_ms: TimestampMs::new(now + DAY_MS),
            live_screen: Nullable::null(),
            named_questions: Vec::new(),
            named_approvals: Vec::new(),
            notices: CanonicalSet::from_iter([]),
            historical_attachment_keys: false,
            single_use: true,
        };
        (carried, preview)
    };
    let (first, first_preview) = pending(2_000_000, 0x91);
    let (last, last_preview) = pending(2_000_001, 0x92);
    for (carried, preview) in [(&first, &first_preview), (&last, &last_preview)] {
        directory
            .issue_shared(
                carried,
                preview,
                device_id(0xf0),
                now,
                &boot(),
                None,
                || Ok(()),
            )
            .expect("room in the tree");
    }
    directory
        .redeem(
            first_preview.invitation_id,
            redeemer,
            now,
            &boot(),
            &reached(),
            || Ok(()),
            None,
        )
        .expect("a tree at the limit redeems");

    // A tree from before the limit: a row written past it, filed under the identity its grant
    // carries.
    let past = Grant {
        grant_id: GrantId::new(Uuid::from_bytes([0xee; 16])),
        ..first.grant.clone()
    };
    rusqlite::Connection::open(&database)
        .expect("the store opens")
        .execute(
            "INSERT INTO grants (grant_id, parent_grant_id, recipient_device_id, session_id, grant,
                                 issued_at_ms, activated_at_ms)
             SELECT ?1, parent_grant_id, recipient_device_id, session_id, ?3, issued_at_ms,
                    activated_at_ms
               FROM grants WHERE grant_id = ?2",
            rusqlite::params![
                past.grant_id.get().as_bytes().as_slice(),
                first.grant.grant_id.get().as_bytes().as_slice(),
                kr_cbor::to_canonical_vec(&past).expect("a grant encodes"),
            ],
        )
        .expect("a row from before the limit");
    let refused = directory
        .redeem(
            last_preview.invitation_id,
            redeemer,
            now,
            &boot(),
            &reached(),
            || Ok(()),
            None,
        )
        .expect_err("a tree over the limit redeems nothing more");
    assert_eq!(refused.code(), kr_protocol::error::ErrorCode::QuotaExceeded);
    assert!(
        !directory
            .record(last.grant.grant_id)
            .expect("readable")
            .expect("present")
            .is_active(),
        "and the proposal stays unredeemed"
    );
}

#[test]
fn the_host_intersects_the_grant_with_policy_on_every_request() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let held = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        GrantExpiry::Never,
    );
    let stored = record(held.clone());
    directory
        .issue(&stored, || Ok(()))
        .expect("the grant is written");

    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let organisation = enrolled_organisation(&mut policy, 0x21);
    let organisation_grant = Grant {
        organisation: Nullable::some(OrganisationRequirement {
            organisation_id: organisation.organisation_id,
            policy_revision: AuthorityRevision::new(1),
        }),
        ..held.clone()
    };
    // The organisation's maximum for this member does not include terminal input.
    install_lease_for(
        &mut policy,
        &organisation,
        device_id(0xf1),
        &account(),
        T,
        &[ActionRight::SessionView],
    );

    // The same grant, decided twice: once on its own, once against the organisation's maximum.
    let permitted = decide(
        &held,
        &stored,
        &mut HostPolicy::personal(AuthorityRevision::new(1)),
        request(Method::InputWrite, T + 5_000),
    )
    .expect("the personal grant carries terminal input");
    assert!(permitted.rights.contains(&ActionRight::TerminalInput));

    let refused = decide(
        &organisation_grant,
        &record(organisation_grant.clone()),
        &mut policy,
        request(Method::InputWrite, T + 5_000),
    )
    .expect_err("the organisation's maximum does not reach terminal input");
    assert_eq!(
        refused,
        Refusal::MissingRight {
            right: ActionRight::TerminalInput
        },
        "the intersection decides, not the grant on its own"
    );
}

#[test]
fn a_delegation_narrows_and_never_extends() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let parent = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::FilesRead],
        GrantExpiry::At {
            expires_at_ms: TimestampMs::new(10_000),
        },
    );
    directory
        .issue(&record(parent.clone()), || Ok(()))
        .expect("the parent");

    // Narrower in rights and in lifetime: accepted.
    let child = Grant {
        grant_id: grant_id(2),
        parent_grant_id: Nullable::some(parent.grant_id),
        actions: [ActionRight::SessionView].into_iter().collect(),
        expiry: GrantExpiry::At {
            expires_at_ms: TimestampMs::new(5_000),
        },
        ..parent.clone()
    };
    directory
        .issue(&record(child), || Ok(()))
        .expect("a narrowing child");

    // Longer than its parent: refused.
    let outliving = Grant {
        grant_id: grant_id(3),
        parent_grant_id: Nullable::some(parent.grant_id),
        actions: [ActionRight::SessionView].into_iter().collect(),
        expiry: GrantExpiry::Never,
        ..parent.clone()
    };
    let error = directory
        .issue(&record(outliving), || Ok(()))
        .expect_err("a child cannot outlive its parent");
    assert!(
        error.to_string().contains("narrows its parent"),
        "unexpected refusal: {error}"
    );

    // Reaching a session the parent does not: refused.
    let wider = Grant {
        grant_id: grant_id(4),
        parent_grant_id: Nullable::some(parent.grant_id),
        session_selector: SessionSelector::Any,
        ..parent.clone()
    };
    directory
        .issue(&record(wider), || Ok(()))
        .expect_err("a child cannot reach a session its parent does not");
}

#[test]
fn revoking_a_parent_revokes_every_descendant() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let root = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::FilesRead],
        GrantExpiry::Never,
    );
    let child = Grant {
        grant_id: grant_id(2),
        parent_grant_id: Nullable::some(root.grant_id),
        ..root.clone()
    };
    let grandchild = Grant {
        grant_id: grant_id(3),
        parent_grant_id: Nullable::some(child.grant_id),
        actions: [ActionRight::SessionView].into_iter().collect(),
        ..root.clone()
    };
    // A grant that is nobody's descendant, to prove the cascade stops.
    let stranger = Grant {
        grant_id: grant_id(9),
        parent_grant_id: Nullable::null(),
        ..root.clone()
    };
    for held in [&root, &child, &grandchild, &stranger] {
        directory
            .issue(&record(held.clone()), || Ok(()))
            .expect("written");
    }

    let revocation = directory
        .revoke(root.grant_id, 4_000, || Ok(()))
        .expect("revoked");
    assert_eq!(
        revocation.revoked.len(),
        3,
        "the whole subtree, however deep"
    );
    assert!(revocation.revoked.contains(&grandchild.grant_id));
    assert!(!revocation.revoked.contains(&stranger.grant_id));

    let grandchild_record = directory
        .record(grandchild.grant_id)
        .expect("readable")
        .expect("present");
    assert_eq!(grandchild_record.revoked_at_ms, Some(4_000));
    assert_eq!(
        grandchild_record.revoked_by_parent,
        Some(root.grant_id),
        "a descendant names the ancestor whose revocation took it"
    );
    let error = decide(
        &grandchild,
        &grandchild_record,
        &mut HostPolicy::personal(AuthorityRevision::new(1)),
        request(Method::SessionRead, 5_000),
    )
    .expect_err("a revoked descendant decides nothing");
    assert_eq!(
        error,
        Refusal::ParentRevoked {
            parent_grant_id: root.grant_id
        }
    );

    assert!(
        directory
            .record(stranger.grant_id)
            .expect("readable")
            .expect("present")
            .revoked_at_ms
            .is_none(),
        "the cascade follows the parent link and nothing else"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.41: the vocabulary, and capabilities never becoming authority
// ---------------------------------------------------------------------------------------------

/// KR-REQ-06.10: a capability is evidence and never permission. A decision takes no capability at
/// all: `input.write`, which asks for terminal-input capability evidence, is refused to a grant
/// without the terminal-input right, and `plugin.capabilities`, a read that asks for package
/// evidence and names no right, is refused outside the environments the grant's scope admits.
#[test]
fn a_method_is_decided_from_the_registry_table_and_never_from_a_capability() {
    // The table is the registry's. Writing input needs terminal input; reading a session does not.
    assert_eq!(
        unconditional_rights_for(Method::InputWrite),
        vec![ActionRight::TerminalInput]
    );
    assert!(rights_for(Method::SessionRead).contains(&ActionRight::SessionView));
    assert!(
        !rights_for(Method::SessionRead).contains(&ActionRight::TerminalInput),
        "a read does not require the right that would let somebody type"
    );

    // A viewer holding every capability evidence there is still cannot write input, because a
    // capability describes feasibility and authority is the grant's.
    let viewer = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let error = decide(
        &viewer,
        &record(viewer.clone()),
        &mut HostPolicy::personal(AuthorityRevision::new(1)),
        request(Method::InputWrite, 5_000),
    )
    .expect_err("a viewer cannot write input");
    assert_eq!(
        error,
        Refusal::MissingRight {
            right: ActionRight::TerminalInput
        }
    );

    // A read that asks for capability evidence is still a scoped read: inside the grant's
    // environments it is permitted, and outside them it is refused.
    assert!(matches!(
        lookup("plugin.capabilities").map(|entry| (entry.effect, entry.capability)),
        Some((EffectClass::Read, CapabilityRequirement::Required { .. }))
    ));
    let inside = AccessRequest {
        session_id: None,
        ..request(Method::PluginCapabilities, 5_000)
    };
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    assert!(
        decide(
            &viewer,
            &record(viewer.clone()),
            &mut policy,
            inside.clone()
        )
        .is_ok()
    );
    assert_eq!(
        decide(
            &viewer,
            &record(viewer.clone()),
            &mut policy,
            AccessRequest {
                environment_id: environment_id(0xe1),
                ..inside
            },
        ),
        Err(Refusal::EnvironmentOutsideGrant)
    );

    // Every right in the vocabulary is spelt the way the wire spells it, and resolves back.
    for right in ActionRight::ALL {
        assert_eq!(ActionRight::from_wire(right.as_str()), Some(*right));
    }
}

/// KR-REQ-23.33: the agent-tools methods need the host owner at the machine. The authority
/// decision refuses them all to a paired device whatever its grant holds, host management
/// included.
#[test]
fn a_paired_device_cannot_reach_the_agent_tools_whatever_its_grant_holds() {
    let everything = grant(1, None, ActionRight::ALL, GrantExpiry::Never);
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    for method in [
        Method::AgentToolsInstall,
        Method::AgentToolsInstallUser,
        Method::AgentToolsStatus,
        Method::AgentToolsRemove,
    ] {
        assert!(
            matches!(
                decide(
                    &everything,
                    &record(everything.clone()),
                    &mut policy,
                    AccessRequest {
                        session_id: None,
                        ..request(method, 5_000)
                    },
                ),
                Err(Refusal::MethodNotReachable { .. })
            ),
            "{method:?} is reachable from a paired device"
        );
    }
}

/// KR-REQ-23.53: a composite method needs every right its entry lists. Holding one of two is
/// refused for the other, whichever one is missing, and only a grant holding both is permitted.
#[test]
fn a_composite_method_needs_every_right_its_entry_lists() {
    let method = Method::AgentDraftAddAttachment;
    let required = unconditional_rights_for(method);
    assert!(
        required.contains(&ActionRight::FilesUpload)
            && required.contains(&ActionRight::AgentPrompt),
        "the entry lists both rights: {required:?}"
    );
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    for (held, missing) in [
        (ActionRight::FilesUpload, ActionRight::AgentPrompt),
        (ActionRight::AgentPrompt, ActionRight::FilesUpload),
    ] {
        let partial = grant(
            1,
            None,
            &[ActionRight::SessionView, held],
            GrantExpiry::Never,
        );
        assert_eq!(
            decide(
                &partial,
                &record(partial.clone()),
                &mut policy,
                request(method, 5_000)
            ),
            Err(Refusal::MissingRight { right: missing }),
            "holding {held} alone"
        );
    }
    let both = grant(
        1,
        None,
        &[
            ActionRight::SessionView,
            ActionRight::FilesUpload,
            ActionRight::AgentPrompt,
        ],
        GrantExpiry::Never,
    );
    decide(
        &both,
        &record(both.clone()),
        &mut policy,
        request(method, 5_000),
    )
    .expect("a grant holding every listed right");
}

/// A guest of a shared session holds the rights to view and to read files, and the table refuses it
/// both file-offer methods for the owner's right; a grant that also holds the owner's right is
/// permitted both.
#[test]
fn a_guest_with_the_view_and_file_rights_is_refused_both_offer_methods_by_the_table() {
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let guest = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::FilesRead],
        GrantExpiry::Never,
    );
    let owner = grant(
        1,
        None,
        &[
            ActionRight::SessionView,
            ActionRight::FilesRead,
            ActionRight::HostManage,
        ],
        GrantExpiry::Never,
    );
    for method in [Method::OfferBegin, Method::OfferAcknowledge] {
        let required = unconditional_rights_for(method);
        assert!(
            required.contains(&ActionRight::HostManage),
            "the entry of {method} lists the owner's right: {required:?}"
        );
        assert_eq!(
            decide(
                &guest,
                &record(guest.clone()),
                &mut policy,
                request(method, 5_000)
            ),
            Err(Refusal::MissingRight {
                right: ActionRight::HostManage
            }),
            "{method} for a guest"
        );
        decide(
            &owner,
            &record(owner.clone()),
            &mut policy,
            request(method, 5_000),
        )
        .expect("a grant that holds the owner's right");
    }
}

/// KR-REQ-23.32: reading a question needs `session.view`; answering or cancelling one needs
/// `question.respond`, which viewing does not carry, and the respond right alone reads nothing.
#[test]
fn a_question_is_read_with_view_and_answered_only_with_the_respond_right() {
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let viewer = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    decide(
        &viewer,
        &record(viewer.clone()),
        &mut policy,
        request(Method::QuestionRead, 5_000),
    )
    .expect("a viewer reads the questions it may see");
    for method in [Method::QuestionAnswer, Method::QuestionCancel] {
        assert_eq!(
            decide(
                &viewer,
                &record(viewer.clone()),
                &mut policy,
                request(method, 5_000)
            ),
            Err(Refusal::MissingRight {
                right: ActionRight::QuestionRespond
            }),
            "viewing is not responding"
        );
    }

    let responder = grant(
        2,
        None,
        &[ActionRight::SessionView, ActionRight::QuestionRespond],
        GrantExpiry::Never,
    );
    for method in [Method::QuestionAnswer, Method::QuestionCancel] {
        decide(
            &responder,
            &record(responder.clone()),
            &mut policy,
            request(method, 5_000),
        )
        .expect("the respond right answers and cancels");
    }

    let respond_only = grant(3, None, &[ActionRight::QuestionRespond], GrantExpiry::Never);
    assert_eq!(
        decide(
            &respond_only,
            &record(respond_only.clone()),
            &mut policy,
            request(Method::QuestionRead, 5_000)
        ),
        Err(Refusal::MissingRight {
            right: ActionRight::SessionView
        })
    );
}

/// A decision that could not answer every requirement says which ones it left.
#[test]
fn a_permitted_decision_names_the_requirements_it_could_not_answer() {
    let owner = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::HostManage],
        GrantExpiry::Never,
    );
    let stored = record(owner.clone());
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));

    // `session.read` needs one right and nothing the subject has to resolve.
    let plain = decide(
        &owner,
        &stored,
        &mut policy,
        request(Method::SessionRead, 1_000),
    )
    .expect("permitted");
    assert!(
        plain.is_complete(),
        "nothing is owed: {:?}",
        plain.unresolved
    );

    // `action.read` needs the subject's own answer as well, and says so rather than letting a
    // caller read `Ok` as the whole answer.
    let receipt = decide(
        &owner,
        &stored,
        &mut policy,
        request(Method::ActionRead, 1_000),
    )
    .expect("permitted so far");
    assert!(
        !receipt.is_complete(),
        "an authority the subject resolves is still owed"
    );
    assert!(
        receipt
            .unresolved
            .contains(&kr_protocol::authority::RequiredAuthority::ResourceOwner),
        "and it is named: {:?}",
        receipt.unresolved
    );

    // A receipt for a host effect names no session, so present view authority over it is the
    // actor's read scope over the environment rather than `session.view`.
    let host_scope = AccessRequest {
        session_id: None,
        ..request(Method::ActionRead, 1_000)
    };
    let no_view = grant(2, None, &[ActionRight::HostManage], GrantExpiry::Never);
    decide(&no_view, &record(no_view.clone()), &mut policy, host_scope)
        .expect("a host effect's receipt is not a session read");

    // The same method for a session subject does need it.
    assert_eq!(
        decide(
            &no_view,
            &record(no_view.clone()),
            &mut policy,
            request(Method::ActionRead, 1_000)
        ),
        Err(Refusal::MissingRight {
            right: ActionRight::SessionView
        })
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.43 and 10.44: lifetimes, the offline policy and what expiry does
// ---------------------------------------------------------------------------------------------

#[test]
fn an_owner_grant_stays_valid_until_it_is_revoked() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let owner = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        GrantExpiry::Never,
    );
    directory
        .issue(&record(owner.clone()), || Ok(()))
        .expect("written");
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));

    // A year later, with no feed anywhere, it still decides: independent operation does not depend
    // on a cloud lease.
    let far = 365 * 24 * 60 * 60 * 1000;
    let held = directory
        .record(owner.grant_id)
        .expect("read")
        .expect("present");
    decide(
        &owner,
        &held,
        &mut policy,
        request(Method::SessionRead, far),
    )
    .expect("an owner grant does not expire");

    directory
        .revoke(owner.grant_id, far, || Ok(()))
        .expect("revoked");
    let held = directory
        .record(owner.grant_id)
        .expect("read")
        .expect("present");
    assert_eq!(
        decide(
            &owner,
            &held,
            &mut policy,
            request(Method::SessionRead, far + 1)
        ),
        Err(Refusal::Revoked {
            grant_id: owner.grant_id
        }),
        "until revoked is exactly until revoked"
    );
}

#[test]
fn an_invitation_is_view_only_for_an_hour_and_bounded_at_thirty_days() {
    use kr_controller::sharing::roles;
    use kr_protocol::sharing::{
        DEFAULT_INVITATION_LIFETIME_MS, MAX_INVITATION_LIFETIME_MS, RoleSelection, SessionRole,
    };

    let default = roles::compile(
        &RoleSelection::plain(SessionRole::Viewer),
        session_id(0xa0),
        None,
        1_000,
    )
    .expect("the default invitation");
    assert_eq!(
        default.expiry,
        GrantExpiry::At {
            expires_at_ms: TimestampMs::new(1_000 + DEFAULT_INVITATION_LIFETIME_MS)
        },
        "an hour, when the issuer chooses nothing"
    );
    assert_eq!(
        default.actions.iter().copied().collect::<Vec<_>>(),
        vec![ActionRight::SessionView],
        "view-only, when the issuer chooses nothing"
    );

    roles::compile(
        &RoleSelection::plain(SessionRole::Viewer),
        session_id(0xa0),
        Some(60_000),
        1_000,
    )
    .expect("the issuer may choose a shorter duration");
    roles::compile(
        &RoleSelection::plain(SessionRole::Viewer),
        session_id(0xa0),
        Some(MAX_INVITATION_LIFETIME_MS),
        1_000,
    )
    .expect("thirty days is inside the bound");
    let error = roles::compile(
        &RoleSelection::plain(SessionRole::Viewer),
        session_id(0xa0),
        Some(MAX_INVITATION_LIFETIME_MS + 1),
        1_000,
    )
    .expect_err("a day past the bound is refused rather than clamped");
    assert!(
        error.to_string().contains("30 days"),
        "unexpected refusal: {error}"
    );
}

/// KR-REQ-10.49: an invitation's history cannot start after the moment the host issues it. A
/// bound in the future (a device clock far ahead of the host's makes one) reaches nothing recorded
/// yet, so a recipient's view of the session would move with every change recorded before the bound,
/// and tell it how many there were. The host refuses it where it compiles the invitation, and a
/// bound at the moment of issue or earlier is kept as it is.
#[test]
fn an_invitation_refuses_a_history_that_starts_after_the_moment_it_is_issued() {
    use kr_controller::error::ControllerError;
    use kr_controller::sharing::roles;
    use kr_protocol::sharing::{RoleSelection, SessionRole};

    let from = |history_from_ms: u64| RoleSelection {
        history_from_cursor_ms: Nullable::some(TimestampMs::new(history_from_ms)),
        ..RoleSelection::plain(SessionRole::Viewer)
    };
    let compile =
        |selection: &RoleSelection| roles::compile(selection, session_id(0xa0), None, 5_000);

    for kept in [0, 4_999, 5_000] {
        let proposed = compile(&from(kept)).expect("a history that starts by now is kept");
        assert_eq!(
            proposed
                .history
                .lower_bound_ms
                .as_ref()
                .map(|bound| bound.get()),
            Some(kept)
        );
    }
    for later in [5_001, u64::MAX] {
        let error = compile(&from(later)).expect_err("a history that starts after now is refused");
        assert!(
            matches!(error, ControllerError::InvalidArgument(_)),
            "unexpected refusal: {error}"
        );
    }
}

/// An invitation takes no earlier-history span: any span is refused where the invitation is
/// compiled, a span of 0 included, for every role, and the span is read before the lifetime and
/// the history's start, so a selection that also has a zero lifetime and a start after now is
/// refused for its span. A selection with no span compiles.
#[test]
fn an_invitation_refuses_an_earlier_history_span_and_compiles_without_one() {
    use kr_controller::error::ControllerError;
    use kr_controller::sharing::roles;
    use kr_protocol::scalars::DurationMs;
    use kr_protocol::sharing::{RoleSelection, SessionRole};

    let asking = |role: SessionRole, span_ms: Option<u64>| RoleSelection {
        history_back_ms: span_ms.map(DurationMs::new),
        ..RoleSelection::plain(role)
    };
    let compile = |selection: &RoleSelection, lifetime_ms: Option<u64>| {
        roles::compile(selection, session_id(0xa0), lifetime_ms, 5_000)
    };

    for role in SessionRole::ALL {
        compile(&asking(role, None), None)
            .unwrap_or_else(|error| panic!("{role}: a selection with no span compiles: {error}"));
        for span_ms in [0, 1, 3_600_000] {
            let error = compile(&asking(role, Some(span_ms)), None)
                .expect_err("a span is refused for every role");
            assert!(
                matches!(&error, ControllerError::InvalidArgument(words) if words.contains("earlier-history span")),
                "{role}, span {span_ms}: unexpected refusal: {error}"
            );

            let also_wrong = RoleSelection {
                history_from_cursor_ms: Nullable::some(TimestampMs::new(5_001)),
                ..asking(role, Some(span_ms))
            };
            let error = compile(&also_wrong, Some(0))
                .expect_err("a span is refused before the lifetime and the start are read");
            assert!(
                matches!(&error, ControllerError::InvalidArgument(words) if words.contains("earlier-history span")),
                "{role}, span {span_ms}, zero lifetime, start after now: the span is read first: {error}"
            );
        }
    }
}

#[test]
fn the_offline_validity_policy_is_optional_and_bounded_when_it_is_chosen() {
    let owner = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        GrantExpiry::Never,
    );
    let stored = record(owner.clone());

    // Off by default: the non-expiring owner grant is account-free and needs no feed.
    let mut default = HostPolicy::personal(AuthorityRevision::new(1));
    assert!(default.offline_validity().is_none());
    decide(
        &owner,
        &stored,
        &mut default,
        request(Method::SessionRead, 900_000),
    )
    .expect("no feed dependency by default");

    // Chosen: bounded from the last successful synchronisation, and visible.
    let mut bounded = HostPolicy::personal(AuthorityRevision::new(1));
    bounded.set_offline_validity(Some(OfflineValidityPolicy {
        maximum_offline_ms: kr_protocol::scalars::DurationMs::new(60_000),
        last_synchronised_at_ms: Nullable::null(),
    }));
    bounded.note_feed_synchronised(100_000);
    bounded.publish_unanchored(&bounded.clone());
    decide(
        &owner,
        &stored,
        &mut bounded,
        request(Method::SessionRead, 150_000),
    )
    .expect("inside the bound");
    assert_eq!(
        decide(
            &owner,
            &stored,
            &mut bounded,
            request(Method::SessionRead, 160_001)
        ),
        Err(Refusal::OfflineValidityLapsed {
            last_synchronised_at_ms: Some(100_000)
        }),
        "past the bound the owner chose, and the last sync is what it says"
    );
}

/// KR-REQ-24.15: a host that is behind its feed refuses every grant for an ingress other than the
/// owner at this machine, the default owner grant included, until it has caught up.
#[test]
fn a_host_behind_its_feed_refuses_every_grant_but_the_owners_at_the_machine() {
    let owner = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        GrantExpiry::Never,
    );
    let stored = record(owner.clone());
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    decide(
        &owner,
        &stored,
        &mut policy,
        request(Method::SessionRead, 900_000),
    )
    .expect("a host that has caught up serves the grant");

    policy.set_behind_its_feed(true);
    assert_eq!(
        decide(
            &owner,
            &stored,
            &mut policy,
            request(Method::SessionRead, 900_000)
        ),
        Err(Refusal::BehindItsFeed),
        "no remote access stands on a state the registry was restored to"
    );
    let mut at_the_machine = request(Method::SessionRead, 900_000);
    at_the_machine.ingress = ActorIngress::LocalIpc;
    decide(&owner, &stored, &mut policy, at_the_machine)
        .expect("the person at this machine is not locked out");

    policy.set_behind_its_feed(false);
    decide(
        &owner,
        &stored,
        &mut policy,
        request(Method::SessionRead, 900_000),
    )
    .expect("the host decides again once it has caught up");
}

/// KR-REQ-24.15: a host that found its policy restored from an earlier state refuses every grant
/// for an ingress other than the owner at this machine, and the host's having caught up with its
/// feed does not end that: only the person at this machine does.
#[test]
fn a_host_that_found_its_policy_restored_refuses_every_grant_but_the_owners_at_the_machine() {
    let owner = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        GrantExpiry::Never,
    );
    let stored = record(owner.clone());
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    policy.set_restored_policy_waits(true);
    assert_eq!(
        decide(
            &owner,
            &stored,
            &mut policy,
            request(Method::SessionRead, 900_000)
        ),
        Err(Refusal::RestoredPolicyWaits),
        "no remote access stands on a policy the host found restored"
    );
    let mut at_the_machine = request(Method::SessionRead, 900_000);
    at_the_machine.ingress = ActorIngress::LocalIpc;
    decide(&owner, &stored, &mut policy, at_the_machine)
        .expect("the person at this machine is not locked out");

    // Catching up with the feed is a different wait and does not end this one.
    policy.set_behind_its_feed(true);
    policy.set_behind_its_feed(false);
    assert!(policy.restored_policy_waits());
    assert_eq!(
        decide(
            &owner,
            &stored,
            &mut policy,
            request(Method::SessionRead, 900_000)
        ),
        Err(Refusal::RestoredPolicyWaits),
        "the host has caught up and the policy is still the restored one"
    );

    policy.set_restored_policy_waits(false);
    decide(
        &owner,
        &stored,
        &mut policy,
        request(Method::SessionRead, 900_000),
    )
    .expect("the host decides again once the person at this machine has confirmed");
}

/// A feed that removed the host is a reason to refuse only the grants whose validity rests on the
/// feed: an organisation's, and personal remote access under the bounded policy the owner chose.
/// The default non-expiring owner grant is account-free and stays usable, and the person at this
/// machine is never locked out.
#[test]
fn a_removed_feed_refuses_only_the_grants_that_rest_on_it() {
    let owner = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        GrantExpiry::Never,
    );
    let stored = record(owner.clone());

    // The default: no bound, no organisation.
    let mut default = HostPolicy::personal(AuthorityRevision::new(1));
    default.set_feed_removed(true);
    decide(
        &owner,
        &stored,
        &mut default,
        request(Method::SessionRead, 900_000),
    )
    .expect("the default owner grant does not rest on the feed");

    // The owner's bounded policy, with the bound still ahead of it.
    let mut bounded = HostPolicy::personal(AuthorityRevision::new(1));
    bounded.set_offline_validity(Some(OfflineValidityPolicy {
        maximum_offline_ms: kr_protocol::scalars::DurationMs::new(60_000_000),
        last_synchronised_at_ms: Nullable::null(),
    }));
    bounded.note_feed_synchronised(100_000);
    bounded.publish_unanchored(&bounded.clone());
    decide(
        &owner,
        &stored,
        &mut bounded,
        request(Method::SessionRead, 150_000),
    )
    .expect("inside the bound while the feed stands");
    bounded.set_feed_removed(true);
    assert_eq!(
        decide(
            &owner,
            &stored,
            &mut bounded,
            request(Method::SessionRead, 150_000)
        ),
        Err(Refusal::AuthorityFeedRemoved),
        "inside the bound, but the feed that would extend it is gone"
    );
    let mut at_the_machine = request(Method::SessionRead, 150_000);
    at_the_machine.ingress = ActorIngress::LocalIpc;
    decide(&owner, &stored, &mut bounded, at_the_machine)
        .expect("the person at this machine does not rest on the feed");
    bounded.set_feed_removed(false);
    decide(
        &owner,
        &stored,
        &mut bounded,
        request(Method::SessionRead, 150_000),
    )
    .expect("another feed puts the grant back");

    // An organisation's grant.
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let organisation = enrolled_organisation(&mut policy, 0x21);
    let held = organisation_grant(
        organisation.organisation_id,
        1,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
    );
    let stored = record(held.clone());
    install_lease_for(
        &mut policy,
        &organisation,
        device_id(0xf1),
        &account(),
        T,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
    );
    decide(
        &held,
        &stored,
        &mut policy,
        request(Method::SessionRead, T + 1_000),
    )
    .expect("a lease inside its window");
    policy.set_feed_removed(true);
    assert_eq!(
        decide(
            &held,
            &stored,
            &mut policy,
            request(Method::SessionRead, T + 1_000)
        ),
        Err(Refusal::AuthorityFeedRemoved)
    );
}

#[test]
fn an_expired_grant_is_refused_rather_than_downgraded_to_view_only() {
    let controller = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        GrantExpiry::At {
            expires_at_ms: TimestampMs::new(5_000),
        },
    );
    let stored = record(controller.clone());
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));

    decide(
        &controller,
        &stored,
        &mut policy,
        request(Method::SessionRead, 4_999),
    )
    .expect("valid up to the deadline");

    // The read, which a downgrade would have kept serving.
    assert_eq!(
        decide(
            &controller,
            &stored,
            &mut policy,
            request(Method::SessionRead, 5_000)
        ),
        Err(Refusal::Expired {
            expired_at_ms: 5_000
        }),
        "continued reads still require valid authority"
    );
    // And the write, so nothing is left of the grant either way.
    assert_eq!(
        decide(
            &controller,
            &stored,
            &mut policy,
            request(Method::InputWrite, 5_000)
        ),
        Err(Refusal::Expired {
            expired_at_ms: 5_000
        })
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-17.54: an expired membership on a live transport
// ---------------------------------------------------------------------------------------------

#[test]
fn an_expired_membership_blocks_organisation_mediated_work_on_a_live_transport() {
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let organisation = enrolled_organisation(&mut policy, 0x21);
    let held = organisation_grant(
        organisation.organisation_id,
        1,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
    );
    let stored = record(held.clone());
    install_lease_for(
        &mut policy,
        &organisation,
        device_id(0xf1),
        &account(),
        T,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
    );

    // Nothing about the transport changes between these two. Only the clock does.
    let ends = T + organisation_support::LEASE_MS;
    decide(
        &held,
        &stored,
        &mut policy,
        request(Method::SessionRead, ends - 1),
    )
    .expect("inside the lease");
    assert_eq!(
        decide(
            &held,
            &stored,
            &mut policy,
            request(Method::SessionRead, ends)
        ),
        Err(Refusal::MembershipUnusable {
            refusal: MembershipRefusal::LeaseExpired
        }),
        "a connected transport does not extend a lease"
    );
    assert_eq!(
        decide(
            &held,
            &stored,
            &mut policy,
            request(Method::InputWrite, ends)
        ),
        Err(Refusal::MembershipUnusable {
            refusal: MembershipRefusal::LeaseExpired
        }),
        "reads and mutations alike"
    );

    // A lease signed by a revision this host has not authenticated is refused whatever the clock
    // says: revision 1 signed it while it was signing, but this host pinned revision 2.
    let mut other = HostPolicy::personal(AuthorityRevision::new(1));
    let second = enrolled_organisation(&mut other, 0x22);
    let device = organisation_support::device();
    let unauthenticated = second.lease(1, &account(), *device.public(), T - 2 * DAY_MS, VIEW);
    assert_eq!(
        other.install_lease(presented(
            &unauthenticated,
            device.public(),
            T,
            ManualClock::new().now(),
            1,
        )),
        Err(kr_controller::grants::LeaseRefused::UnauthenticatedRevision),
        "a lease by a revision this host has not authenticated is not installed at all"
    );
    // Because it was never installed, it bound nothing, and no lease answers for the grant's
    // device. That is the stronger outcome: a host does not hold a lease it could not have
    // accepted.
    let held = organisation_grant(second.organisation_id, 1, VIEW);
    assert_eq!(
        decide(
            &held,
            &record(held.clone()),
            &mut other,
            request(Method::SessionRead, T + 1_000)
        ),
        Err(Refusal::MembershipUnattributed)
    );
}

#[test]
fn personal_access_survives_an_organisation_outage_unless_the_host_is_exclusively_managed() {
    let personal = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        GrantExpiry::Never,
    );
    let stored = record(personal.clone());
    let after_the_lease = T + organisation_support::LEASE_MS;

    let mut ordinary = HostPolicy::personal(AuthorityRevision::new(1));
    let organisation = enrolled_organisation(&mut ordinary, 0x21);
    install_lease_for(
        &mut ordinary,
        &organisation,
        device_id(0xf1),
        &account(),
        T,
        VIEW,
    );
    decide(
        &personal,
        &stored,
        &mut ordinary,
        request(Method::SessionRead, after_the_lease),
    )
    .expect("a personal grant is untouched by an organisation outage");

    let mut exclusive = HostPolicy::personal(AuthorityRevision::new(1));
    let organisation = enrolled_organisation(&mut exclusive, 0x21);
    exclusive.set_exclusively_managed(true);
    install_lease_for(
        &mut exclusive,
        &organisation,
        device_id(0xf1),
        &account(),
        T,
        VIEW,
    );
    assert!(exclusive.is_exclusively_managed());
    assert_eq!(
        decide(
            &personal,
            &stored,
            &mut exclusive,
            request(Method::SessionRead, after_the_lease)
        ),
        Err(Refusal::MembershipUnusable {
            refusal: MembershipRefusal::LeaseExpired
        }),
        "a host enrolled as exclusively organisation-managed has no personal path left"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-19.02: delegation cannot grant what the delegating actor lacks
// ---------------------------------------------------------------------------------------------

#[test]
fn a_delegation_cannot_grant_a_right_the_delegating_actor_lacks() {
    use kr_controller::sharing::roles;

    let viewer = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let asking_for_input = Grant {
        grant_id: grant_id(2),
        parent_grant_id: Nullable::some(viewer.grant_id),
        actions: [ActionRight::SessionView, ActionRight::TerminalInput]
            .into_iter()
            .collect(),
        ..viewer.clone()
    };
    let error = roles::check_delegation(&asking_for_input, &viewer)
        .expect_err("a viewer cannot delegate terminal input");
    assert!(
        error.to_string().contains("terminal.input"),
        "the refusal names the right: {error}"
    );

    // And the store refuses it too, so the rule does not depend on a caller remembering to ask.
    let directory = GrantDirectory::in_memory().expect("a grant store");
    directory
        .issue(&record(viewer), || Ok(()))
        .expect("the parent");
    directory
        .issue(&record(asking_for_input), || Ok(()))
        .expect_err("the store applies the same rule");
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-24.15: what a host decides again after a wake and a reboot, and what an old policy cannot
// bring back. The daemon's part is `organisation_revalidation.rs`; this is the decision's.
// ---------------------------------------------------------------------------------------------

/// A grant issued under an older revision still decides after somebody else's revocation moved the
/// host's revision on, and a grant naming a revision this host never issued is refused.
///
/// Treating the first as expired would make every revocation a host-wide expiry. The second is what
/// a restored or invented document would put in front of the host: nothing here could have issued
/// it.
#[test]
fn a_grant_at_an_older_revision_still_decides_and_one_at_a_revision_nothing_issued_is_refused() {
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    policy.advance_authority_revision(AuthorityRevision::new(8));

    let older = Grant {
        authority_revision: AuthorityRevision::new(2),
        ..held
    };
    decide(
        &older,
        &record(older.clone()),
        &mut policy,
        request(Method::SessionRead, 1_000),
    )
    .expect("an untouched grant survives somebody else's revocation");

    let invented = Grant {
        authority_revision: AuthorityRevision::new(99),
        ..older
    };
    assert_eq!(
        decide(
            &invented,
            &record(invented.clone()),
            &mut policy,
            request(Method::SessionRead, 1_000)
        ),
        Err(Refusal::UnissuedAuthority {
            grant_revision: AuthorityRevision::new(99),
            current_revision: AuthorityRevision::new(8)
        })
    );
}

/// A clock wound back past a deadline does not revive a grant the host has already refused.
///
/// KR-REQ-09.18, the part about a wall clock wound back: a grant the host has refused as expired is
/// not revived by a smaller reading, and the floor never goes down. Not shown here: wall-clock
/// trust marked unresolved after a rollback beyond five seconds, objects whose expiry cannot
/// otherwise be proved, the stop of expiry-based garbage collection, or the non-expiring grants
/// that keep working.
#[test]
fn a_clock_that_goes_backwards_does_not_revive_an_expiry_the_host_already_decided() {
    let held = grant(
        1,
        None,
        &[ActionRight::SessionView],
        GrantExpiry::At {
            expires_at_ms: TimestampMs::new(5_000),
        },
    );
    let stored = record(held.clone());
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));

    // The host decides at 6,000 and refuses: the deadline has passed.
    policy.observe_utc(6_000);
    assert_eq!(
        decide(
            &held,
            &stored,
            &mut policy,
            request(Method::SessionRead, 6_000)
        ),
        Err(Refusal::Expired {
            expired_at_ms: 5_000
        })
    );

    // The clock is wound back to before the deadline. The floor is what decides, so the answer does
    // not change.
    assert_eq!(policy.settled_now(4_000), 6_000);
    assert_eq!(
        decide(
            &held,
            &stored,
            &mut policy,
            request(Method::SessionRead, 4_000)
        ),
        Err(Refusal::Expired {
            expired_at_ms: 5_000
        }),
        "an expiry already decided is not re-opened by a smaller reading"
    );
    assert_eq!(
        policy.utc_floor_ms(),
        6_000,
        "and the floor never went down"
    );
}

/// KR-REQ-09.18: a decision that reads this host's clock is not taken while the clock floor is owed
/// its record, whatever the grant's own expiry, and one that reads no clock is taken as before.
///
/// A grant that never expires reads the clock when this host bounds its use in time: remotely
/// under a bounded offline validity, or on a host enrolled as exclusively organisation-managed,
/// where a personal grant answers to a lease. Used from this machine, or with neither bound, it
/// reads no clock.
#[test]
fn a_decision_that_reads_the_clock_waits_for_the_floor_whatever_the_grants_expiry() {
    let lasting = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let stored = record(lasting.clone());
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    // A decision stood on the floor at 5,000 and its record has not been written.
    policy.utc_floor().owe(5_000);
    let local = || AccessRequest {
        ingress: ActorIngress::LocalIpc,
        ..request(Method::SessionRead, 1_000)
    };

    decide(
        &lasting,
        &stored,
        &mut policy,
        request(Method::SessionRead, 1_000),
    )
    .expect("a personal grant that never expires reads no clock");

    policy.set_offline_validity(Some(OfflineValidityPolicy {
        maximum_offline_ms: kr_protocol::scalars::DurationMs::new(60 * 60 * 1000),
        last_synchronised_at_ms: Nullable::some(TimestampMs::new(1_000)),
    }));
    assert_eq!(
        decide(
            &lasting,
            &stored,
            &mut policy,
            request(Method::SessionRead, 1_000)
        ),
        Err(Refusal::FloorUnrecorded),
        "remote use under an offline bound reads the clock"
    );
    decide(&lasting, &stored, &mut policy, local())
        .expect("the offline bound is about remote access");

    policy.set_offline_validity(None);
    policy.set_exclusively_managed(true);
    assert_eq!(
        decide(
            &lasting,
            &stored,
            &mut policy,
            request(Method::SessionRead, 1_000)
        ),
        Err(Refusal::FloorUnrecorded),
        "on an exclusively managed host a personal grant answers to a lease"
    );

    // Once the floor is written down, the decision is taken on its merits again.
    policy.utc_floor().wrote(5_000);
    assert_eq!(
        decide(
            &lasting,
            &stored,
            &mut policy,
            request(Method::SessionRead, 1_000)
        ),
        Err(Refusal::MembershipUnusable {
            refusal: MembershipRefusal::NoLease
        })
    );
}

/// KR-REQ-09.18: a paired device whose request reads the clock while this host's clock floor is
/// owed its record is refused with `STORAGE_UNAVAILABLE`: a transient failure of this host's store,
/// not a verdict on the device's authority, which the device may ask about again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_refused_while_the_floor_is_owed_is_told_storage_is_unavailable() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner).await;
    let device = net_support::Device::create().await;
    let paired = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(&[ActionRight::SessionView]),
    )
    .await;
    let raw = net_support::RawDevice::connect(&host, &device, &paired).await;
    raw.claim();
    let listing = kr_protocol::session::SessionListParams {
        environment_id: Nullable::null(),
        include_closed: false,
    };
    raw.read(Method::SessionList, &listing)
        .await
        .expect("the device lists its sessions");

    // The owner bounds remote personal access in time, so the device's requests read the clock.
    host.controller()
        .update_policy(|policy| {
            policy.set_offline_validity(Some(OfflineValidityPolicy {
                maximum_offline_ms: kr_protocol::scalars::DurationMs::new(60 * 60 * 1000),
                last_synchronised_at_ms: Nullable::some(TimestampMs::new(kr_ipc::now_ms().get())),
            }));
        })
        .expect("the owner chooses an offline bound");
    raw.read(Method::SessionList, &listing)
        .await
        .expect("inside the bound");

    // The store refuses the policy, and a decision of the owner's stands on a floor it cannot write.
    let registry =
        rusqlite::Connection::open(host.registry_database()).expect("opens the registry");
    registry
        .busy_timeout(Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_policy BEFORE INSERT ON host_authority
             WHEN NEW.key = 'policy'
             BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the fault is in place");
    let mut client = host.client().await;
    client
        .request(
            Method::GrantList,
            &kr_protocol::sharing::GrantListParams {
                session_id: Nullable::null(),
                include_resolved: true,
            },
        )
        .await
        .expect("the daemon answers")
        .expect("the owner's listing is answered");

    let refusal = raw
        .read(Method::SessionList, &listing)
        .await
        .expect_err("a request that reads the clock waits for the floor's record");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::StorageUnavailable,
        "{refusal:?}"
    );

    // The store recovers, and the owner's next decision writes the floor down.
    registry
        .execute_batch("DROP TRIGGER refuse_policy;")
        .expect("the fault is cleared");
    client
        .request(
            Method::GrantList,
            &kr_protocol::sharing::GrantListParams {
                session_id: Nullable::null(),
                include_resolved: true,
            },
        )
        .await
        .expect("the daemon answers")
        .expect("the owner's listing is answered");
    raw.read(Method::SessionList, &listing)
        .await
        .expect("once the floor is written down, the request is decided on its merits");
    raw.close();
    host.stop().await;
}

/// The stored policy is what a host reads back, and a restored old policy cannot revive authority.
///
/// The store is the durable path a restart takes; this exercises that path rather than restarting
/// a `Controller`, which would need a daemon and a worker directory to say nothing more about the
/// policy than this does.
#[test]
fn a_stored_policy_is_read_back_with_its_restrictions_and_its_floors() {
    let directory = GrantDirectory::in_memory().expect("a grant store");

    let mut policy = HostPolicy::personal(AuthorityRevision::new(3));
    policy.set_exclusively_managed(true);
    let organisation = enrolled_organisation(&mut policy, 0x21);
    let organisation_id = organisation.organisation_id;
    install_lease_for(
        &mut policy,
        &organisation,
        device_id(0xf1),
        &account(),
        T,
        VIEW,
    );
    policy.set_offline_validity(Some(OfflineValidityPolicy {
        maximum_offline_ms: kr_protocol::scalars::DurationMs::new(60_000),
        last_synchronised_at_ms: Nullable::some(TimestampMs::new(100_000)),
    }));
    policy.observe_utc(T + 500_000);
    policy.advance_authority_revision(AuthorityRevision::new(9));
    directory
        .store_policy(&policy.snapshot())
        .expect("the policy is written down");

    // A restart reads it back. The registry's own revision is lower, and the floor does not move
    // down to meet it.
    let stored = directory
        .stored_policy()
        .expect("readable")
        .expect("present");
    let restored = HostPolicy::restore(
        &stored,
        AuthorityRevision::new(3),
        Arc::new(UtcFloor::at(stored.utc_floor_ms.get())),
    );
    assert!(
        restored.is_exclusively_managed(),
        "a restart is not an amnesty"
    );
    assert!(restored.offline_validity().is_some());
    assert!(restored.enrolment(organisation_id).is_some());
    assert_eq!(restored.accepted_floor(), AuthorityRevision::new(9));
    assert_eq!(restored.utc_floor_ms(), T + 500_000);

    // The lease is deliberately not restored: a fifteen-minute deadline the organisation may have
    // withdrawn is not a thing to bring back.
    assert!(
        restored
            .enrolment(organisation_id)
            .expect("enrolled")
            .installed_for(&account())
            .next()
            .is_none()
    );
}

/// One member's lease does not answer for another member.
#[test]
fn one_members_lease_does_not_sustain_another_members_access() {
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let organisation = enrolled_organisation(&mut policy, 0x21);
    let held = organisation_grant(organisation.organisation_id, 1, VIEW);
    let stored = record(held.clone());
    // A lease for somebody else entirely, on that member's own device.
    let other = AccountId::new("8f14e45f-ea1e-4b9e-9f3a-0a3a9b0d2f61").expect("an account");
    install_lease_for(&mut policy, &organisation, device_id(0xf2), &other, T, VIEW);

    assert_eq!(
        decide(
            &held,
            &stored,
            &mut policy,
            request(Method::SessionRead, T + 1_000)
        ),
        Err(Refusal::MembershipUnattributed),
        "a valid member's lease does not answer for a device bound to nobody"
    );

    // With this recipient's own lease it decides. Once that lease has run out it stops again,
    // while the other member's lease still has time on it.
    install_lease_for(
        &mut policy,
        &organisation,
        device_id(0xf1),
        &account(),
        T - 5 * 60 * 1000,
        VIEW,
    );
    decide(
        &held,
        &stored,
        &mut policy,
        request(Method::SessionRead, T + 1_000),
    )
    .expect("this member's own lease answers");
    assert_eq!(
        decide(
            &held,
            &stored,
            &mut policy,
            request(Method::SessionRead, T + 12 * 60 * 1000)
        ),
        Err(Refusal::MembershipUnusable {
            refusal: MembershipRefusal::LeaseExpired
        })
    );

    // And a grant whose device is bound to nobody is refused rather than answered by a lease
    // this host happens to hold.
    let unbound = Grant {
        recipient_device_id: device_id(0xf3),
        ..held.clone()
    };
    assert_eq!(
        decide(
            &unbound,
            &record(unbound.clone()),
            &mut policy,
            request(Method::SessionRead, T + 1_000)
        ),
        Err(Refusal::MembershipUnattributed)
    );
}

/// A delegated organisation grant answers to its own recipient's binding and lease, never to its
/// parent recipient's. The control: once the child's recipient binds on its own lease, the child
/// answers.
#[test]
fn a_delegated_organisation_grant_needs_its_own_recipients_lease() {
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let organisation = enrolled_organisation(&mut policy, 0x21);
    let parent = organisation_grant(organisation.organisation_id, 1, VIEW);
    let child = Grant {
        grant_id: grant_id(2),
        parent_grant_id: Nullable::some(parent.grant_id),
        issuer_device_id: parent.recipient_device_id,
        recipient_device_id: device_id(0xf4),
        ..parent.clone()
    };
    assert!(
        child.narrows(&parent),
        "it inherits its parent's requirement"
    );
    install_lease_for(
        &mut policy,
        &organisation,
        device_id(0xf1),
        &account(),
        T,
        VIEW,
    );
    decide(
        &parent,
        &record(parent.clone()),
        &mut policy,
        request(Method::SessionRead, T + 1_000),
    )
    .expect("the parent's recipient holds a live lease");
    assert_eq!(
        decide(
            &child,
            &record(child.clone()),
            &mut policy,
            request(Method::SessionRead, T + 1_000)
        ),
        Err(Refusal::MembershipUnattributed),
        "the parent recipient's lease does not answer for the child's recipient"
    );

    let delegate = AccountId::new("5b0e1c7d-2f4a-4c1e-8d3b-6a9f0e2c4b71").expect("an account");
    install_lease_for(
        &mut policy,
        &organisation,
        device_id(0xf4),
        &delegate,
        T,
        VIEW,
    );
    decide(
        &child,
        &record(child.clone()),
        &mut policy,
        request(Method::SessionRead, T + 1_000),
    )
    .expect("the child's recipient's own lease answers");
}

/// The lease that answers for an organisation grant is found through its recipient device's
/// binding, by a workflow's dispatch and by a push rule alike, neither of which has a presenting
/// connection. A live lease of the same member for another device's key answers nothing for this
/// device. The control: this device's own lease answers both.
#[test]
fn the_intersection_finds_the_lease_through_the_bindings_key() {
    use kr_delivery::producer::RecipientAuthority as _;

    const AT_MS: u64 = T + 6 * 60 * 1000;
    let clock = ManualClock::new();
    let sharing = Arc::new(
        kr_controller::sharing::SharingService::in_memory(device_id(0xf0)).expect("a grant store"),
    );
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let organisation = enrolled_organisation(&mut policy, 0x21);
    let held = organisation_grant(organisation.organisation_id, 1, VIEW);
    let stored = record(held.clone());
    sharing
        .grants()
        .issue(&stored, || Ok(()))
        .expect("the grant is written");

    // This device binds on a lease that ends five minutes after `T`; the same member's other
    // device holds a lease for its own key that runs to fifteen.
    let (phone, laptop) = (
        organisation_support::device(),
        organisation_support::device(),
    );
    let ending = organisation.lease(2, &account(), *phone.public(), T - 10 * 60 * 1000, VIEW);
    policy
        .install_lease(LeasePresentation {
            device_id: device_id(0xf1),
            ..presented(&ending, phone.public(), T, clock.now(), 1)
        })
        .expect("this device's lease installs");
    let other = organisation.lease(2, &account(), *laptop.public(), T, VIEW);
    policy
        .install_lease(LeasePresentation {
            device_id: device_id(0xf5),
            ..presented(&other, laptop.public(), T, clock.now(), 1)
        })
        .expect("the other device's lease installs");

    let standing = |policy: &mut HostPolicy| {
        kr_controller::grants::standing_at_dispatch(
            &stored,
            policy,
            environment_id(0xe0),
            ActorIngress::PairedDevice,
            AT_MS,
            clock.now(),
        )
    };
    assert_eq!(
        standing(&mut policy).map(|intersection| intersection.rights),
        Err(Refusal::MembershipUnusable {
            refusal: MembershipRefusal::LeaseExpired
        }),
        "the member's other device's live lease answers nothing for this device"
    );
    let shared = Arc::new(std::sync::Mutex::new(policy.clone()));
    let recipients = kr_controller::push::authority::GrantedRecipients::at(
        Arc::clone(&sharing),
        Arc::clone(&shared),
        environment_id(0xe0),
        Arc::new(clock.clone()),
        || AT_MS,
    );
    let rule = kr_delivery::destination::DeliveryRule {
        name: "on a question".to_owned(),
        grant_id: Some(held.grant_id),
    };
    assert!(
        policy.utc_floor().written() < AT_MS,
        "nothing has written the floor down yet"
    );
    assert!(
        recipients.scope_for(&rule).is_none(),
        "nor for a push rule naming its grant"
    );
    // The lease the push rule found run out wrote down the floor it was found at, as a device's
    // refusal does, so nothing is left owed.
    assert!(
        policy.utc_floor().written() >= AT_MS,
        "the lapse is written down"
    );
    assert!(!policy.utc_floor().is_owed(), "and nothing is left owed");

    // The control: this device's own renewal answers both, once the policy holding it is
    // published as a daemon publishes it.
    let renewed = organisation.lease(2, &account(), *phone.public(), AT_MS, VIEW);
    let before = policy.clone();
    policy
        .install_lease(LeasePresentation {
            device_id: device_id(0xf1),
            ..presented(&renewed, phone.public(), AT_MS, clock.now(), 1)
        })
        .expect("the renewal installs");
    policy.publish_unanchored(&before);
    let answered = standing(&mut policy).expect("this device's own lease answers");
    assert_eq!(answered.rights, VIEW.iter().copied().collect());
    assert_eq!(
        answered
            .lease
            .as_ref()
            .and_then(kr_controller::grants::policy::HeldBound::utc_deadline_ms),
        Some(AT_MS + organisation_support::LEASE_MS),
        "and the decision carries that lease's deadlines"
    );
    *shared.lock().expect("the policy") = policy.clone();
    assert!(recipients.scope_for(&rule).is_some(), "and a push rule's");
}

/// A grant answering to an enrolment revision this host did not record is refused.
#[test]
fn a_grant_naming_another_policy_revision_is_refused() {
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let organisation = enrolled_organisation(&mut policy, 0x21);
    let held = organisation_grant(organisation.organisation_id, 3, VIEW);
    install_lease_for(
        &mut policy,
        &organisation,
        device_id(0xf1),
        &account(),
        T,
        VIEW,
    );
    assert_eq!(
        decide(
            &held,
            &record(held.clone()),
            &mut policy,
            request(Method::SessionRead, T + 1_000)
        ),
        Err(Refusal::MembershipUnusable {
            refusal: MembershipRefusal::WrongAuthority
        })
    );
    // The control: the grant naming the revision this host enrolled at decides.
    let current = organisation_grant(organisation.organisation_id, 1, VIEW);
    decide(
        &current,
        &record(current.clone()),
        &mut policy,
        request(Method::SessionRead, T + 1_000),
    )
    .expect("the enrolment's own revision answers");
}

/// Enrolling in a second organisation does not undo the exclusive-management restriction.
#[test]
fn a_second_enrolment_does_not_undo_exclusive_management() {
    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    policy.set_exclusively_managed(true);
    enrolled_organisation(&mut policy, 0x21);
    enrolled_organisation(&mut policy, 0x22);
    assert!(policy.is_exclusively_managed());
}

/// A lease outside section 17's own rules is not installed at all: not for an organisation this
/// host is not enrolled in, not longer than fifteen minutes, not above its role's ceiling.
#[test]
fn a_lease_outside_its_own_rules_is_refused_before_it_is_stored() {
    use kr_controller::grants::LeaseRefused;

    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let device = organisation_support::device();
    let now = ManualClock::new().now();
    let mut elsewhere = Organisation::new(0x22, T - DAY_MS);
    elsewhere.rotate(T - 60_000);
    let unenrolled = elsewhere.lease(2, &account(), *device.public(), T, VIEW);
    assert_eq!(
        policy.install_lease(presented(&unenrolled, device.public(), T, now, 1)),
        Err(LeaseRefused::NotEnrolled)
    );

    let organisation = enrolled_organisation(&mut policy, 0x21);
    assert_eq!(
        policy.install_lease(presented(&unenrolled, device.public(), T, now, 1)),
        Err(LeaseRefused::NotEnrolled),
        "another organisation's lease, while this host is enrolled in one"
    );
    // Longer than the fifteen minutes section 17 permits.
    let long = organisation.sign(
        2,
        organisation.payload(
            2,
            &account(),
            *device.public(),
            T,
            HostPolicy::maximum_lease_lifetime_ms() + 1,
            VIEW,
        ),
    );
    assert_eq!(
        policy.install_lease(presented(&long, device.public(), T, now, 1)),
        Err(LeaseRefused::TooLong)
    );
    // More than the role's own ceiling.
    let wide = organisation.lease(2, &account(), *device.public(), T, ActionRight::ALL);
    assert_eq!(
        policy.install_lease(presented(&wide, device.public(), T, now, 1)),
        Err(LeaseRefused::AboveRoleCeiling)
    );
    assert!(
        policy
            .lease_record(organisation.organisation_id, &account(), device.public())
            .is_none(),
        "nothing refused is recorded"
    );

    // The control: the conforming lease installs.
    let conforming = organisation.lease(2, &account(), *device.public(), T, VIEW);
    policy
        .install_lease(presented(&conforming, device.public(), T, now, 1))
        .expect("the conforming lease installs");
}

/// KR-REQ-17.53: a host that pinned an organisation's policy-signing authority installs only a
/// lease that authority signed. A lease that names an authenticated revision and is inside every
/// other rule, but whose signature that revision's key did not make, is refused before it is
/// stored; the same payload signed by that key installs.
#[test]
fn a_lease_the_pinned_policy_signing_authority_did_not_sign_is_refused() {
    use kr_controller::grants::LeaseRefused;

    let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
    let organisation = enrolled_organisation(&mut policy, 0x21);
    let device = organisation_support::device();
    let now = ManualClock::new().now();
    let signed = organisation.lease(2, &account(), *device.public(), T, VIEW);

    let mut unsigned = signed.clone();
    unsigned.signature = Signature64::from_bytes([0; 64]);
    assert_eq!(
        policy.install_lease(presented(&unsigned, device.public(), T, now, 1)),
        Err(LeaseRefused::BadSignature),
        "a lease the pinned policy-signing authority did not sign is refused"
    );
    let forged = MembershipLease {
        signature: organisation_support::sign(
            &organisation_support::device(),
            kr_protocol::account::MEMBERSHIP_LEASE_DOMAIN,
            signed.payload.signing_input(),
        ),
        ..signed.clone()
    };
    assert_eq!(
        policy.install_lease(presented(&forged, device.public(), T, now, 1)),
        Err(LeaseRefused::BadSignature),
        "nor one another key signed over the same payload"
    );
    assert!(
        policy
            .lease_record(organisation.organisation_id, &account(), device.public())
            .is_none(),
        "nothing is recorded"
    );

    // The control: the same payload signed by the pinned revision's key installs.
    policy
        .install_lease(presented(&signed, device.public(), T, now, 1))
        .expect("the pinned authority's own signature installs");
}

// ---------------------------------------------------------------------------------------------
// The remote authority feed's host-side half
// ---------------------------------------------------------------------------------------------

/// KR-REQ-10.46: the host's feed takes its revisions from the host's own registry and never from a
/// request, keeps a request's record until every enrolled host has acknowledged it, shows an
/// unreachable feed as stale, and gives back after a restart the revision it had accepted.
#[test]
fn only_the_host_issues_ordered_revisions_and_records_are_retained_until_acknowledged() {
    use kr_protocol::pairing::{RevocationRequest, RevocationTarget};

    let host = device_id(0xf0);
    let mut feed = AuthorityFeed::new(host, AuthorityRevision::new(3));

    let published = |byte: u8| RevocationRequest {
        request_id: RevocationRequestId::new(Uuid::from_bytes([byte; 16])),
        issuer_device_id: device_id(0xb0),
        host_device_id: host,
        target: RevocationTarget::Devices {
            device_ids: [device_id(0xc0)].into_iter().collect(),
        },
        issued_at_ms: TimestampMs::new(1_000),
        issuer_key_id: kr_protocol::scalars::KeyId::from_bytes([7; 32]),
        signature: Signature64::from_bytes([0; 64]),
    };

    // The request carries no revision at all. The daemon's registry allocates the number, from the
    // same sequence its own revocations use, and the feed is told of it as the revocation
    // completes.
    let basis = |at_ms: u64| Basis {
        origin: "https://feed.example",
        previous: AuthorityRevision::new(0),
        registry: AuthorityRevision::new(3),
        at_ms,
    };
    assert_eq!(
        feed.begin(published(1), basis(2_000))
            .map(|held| held.authority_revision),
        Ok(None)
    );
    assert_eq!(
        feed.record(published(1).request_id)
            .expect("taken")
            .authority_revision,
        None,
        "a request being applied has no revision yet, and is written down before it takes effect"
    );
    feed.note_revision(AuthorityRevision::new(4));
    feed.took_effect(published(1).request_id, AuthorityRevision::new(4));
    assert_eq!(feed.accepted_revision(), AuthorityRevision::new(4));

    // A republished request is the same revocation, not a second one.
    assert_eq!(
        feed.begin(published(1), basis(2_100))
            .map(|held| (held.authority_revision, held.applied_at_ms)),
        Ok((Some(AuthorityRevision::new(4)), 2_000)),
        "it keeps the revision it took and the basis it was first taken on"
    );
    assert_eq!(feed.accepted_revision(), AuthorityRevision::new(4));

    // A different request wearing an identity this host has already applied is refused rather
    // than answered with somebody else's revision.
    let impostor = RevocationRequest {
        issuer_device_id: device_id(0xbe),
        ..published(1)
    };
    assert_eq!(
        feed.begin(impostor, basis(2_150)).map(|_| ()),
        Err(FeedRefusal::AlreadyApplied)
    );

    // A request addressed to another host is refused.
    let elsewhere = RevocationRequest {
        host_device_id: device_id(0xee),
        ..published(2)
    };
    assert_eq!(
        feed.begin(elsewhere, basis(2_200)).map(|_| ()),
        Err(FeedRefusal::AnotherHost)
    );

    // A local revocation consumes a revision too, and the feed is told, so the number the feed
    // holds is never behind the registry's.
    feed.note_revision(AuthorityRevision::new(7));
    assert_eq!(feed.accepted_revision(), AuthorityRevision::new(7));

    // Retained until every enrolled host has acknowledged it.
    feed.enrol(device_id(0xd0));
    feed.enrol(device_id(0xd1));
    assert_eq!(feed.retained().len(), 1);
    let held = published(1);
    assert!(!feed.acknowledge(&held, device_id(0xd0)));
    assert_eq!(feed.retained().len(), 1, "one of two is not every one");
    assert!(feed.acknowledge(&held, device_id(0xd1)));
    assert!(
        feed.retained().is_empty(),
        "a settled record is no longer owed to anybody"
    );

    // What is not written down stays to be written until it has been, however little a later call
    // changes: a write that failed is made again by the next caller that asks. An acknowledgement
    // the record already holds changes nothing, and asks for no write of its own.
    assert!(feed.is_unwritten(), "the control: nothing was written yet");
    feed.acknowledge(&held, device_id(0xd1));
    assert!(
        feed.is_unwritten(),
        "a write that did not happen is still owed after a call that changed nothing"
    );
    feed.written();
    feed.acknowledge(&held, device_id(0xd1));
    assert!(
        !feed.is_unwritten(),
        "an acknowledgement the record already holds is not a reason to write"
    );
    feed.note_refusal(&held, device_id(0xd0));
    assert!(
        !feed.is_unwritten(),
        "nor a refusal of a request that took effect, which has a revision"
    );
    // A note that holds another request under the same identity is not that request's: neither an
    // acknowledgement nor a refusal changes it.
    let another = RevocationRequest {
        issuer_device_id: device_id(0xbe),
        ..published(1)
    };
    feed.acknowledge(&another, device_id(0xd0));
    feed.note_refusal(&another, device_id(0xd0));
    assert!(
        !feed.is_unwritten(),
        "a note of another request is left as it is"
    );

    // Settling is not forgetting: the identity that stops the request being applied a second time
    // survives it.
    assert_eq!(feed.applied().len(), 1);
    assert_eq!(
        feed.begin(published(1), basis(3_000))
            .map(|held| held.applied_at_ms),
        Ok(2_000),
        "a republished request after settlement is not taken as new"
    );

    // An unreachable feed is stale rather than silently current.
    let clock = ManualClock::new();
    feed.synchronised(3_000, clock.now());
    assert!(!feed.status(clock.now()).stale);
    feed.unreachable();
    assert!(feed.status(clock.now()).stale);

    // What is written down comes back, and a restarted host is stale whatever it last recorded.
    let stored = feed.snapshot();
    let restored = AuthorityFeed::restore(&stored, Some("https://feed.example"));
    assert_eq!(restored.accepted_revision(), feed.accepted_revision());
    assert_eq!(restored.applied().len(), 1);
    assert_eq!(
        AuthorityFeed::restore(&stored, Some("https://another.example"))
            .applied()
            .len(),
        0,
        "what was taken from one feed is left behind by a host that reads another"
    );
    assert_eq!(
        AuthorityFeed::restore(&stored, None).applied().len(),
        1,
        "a host that selects none, or cannot say, keeps what it took"
    );
    assert_eq!(
        restored
            .record(held.request_id)
            .map(|record| record.authority_revision),
        Some(Some(AuthorityRevision::new(4)))
    );
    assert!(restored.status(clock.now()).stale);
}

/// KR-REQ-10.46: a host keeps the latest revision it accepted through the store and a restart, and
/// never takes an older one: a number at or below the accepted revision leaves it where it was and
/// owes no write, the record read back from the store holds it, and a registry behind the store does
/// not lower it.
#[test]
fn a_host_keeps_the_latest_revision_it_accepted_through_a_restart_and_never_takes_an_older_one() {
    let directory = GrantDirectory::in_memory().expect("a grant store");
    let mut feed = AuthorityFeed::new(device_id(0xf0), AuthorityRevision::new(5));

    feed.note_revision(AuthorityRevision::new(6));
    assert_eq!(
        feed.accepted_revision(),
        AuthorityRevision::new(6),
        "a later revision is the one accepted"
    );
    feed.written();

    // An older number, and the number already held, change nothing and owe no write.
    feed.note_revision(AuthorityRevision::new(4));
    assert_eq!(
        feed.accepted_revision(),
        AuthorityRevision::new(6),
        "an older revision does not replace the accepted one"
    );
    assert!(
        !feed.is_unwritten(),
        "an older revision is not a reason to write"
    );
    feed.note_revision(AuthorityRevision::new(6));
    assert_eq!(
        feed.accepted_revision(),
        AuthorityRevision::new(6),
        "the revision already held is not a later one"
    );
    assert!(
        !feed.is_unwritten(),
        "the revision already held is not a reason to write"
    );

    // What the store holds is what a restart reads back.
    directory
        .store_feed(&feed.snapshot())
        .expect("the feed is written down");
    let stored = directory.stored_feed().expect("readable").expect("present");
    let mut restarted = AuthorityFeed::restore(&stored, None);
    assert_eq!(
        restarted.accepted_revision(),
        AuthorityRevision::new(6),
        "a restart brings back the revision the host accepted"
    );

    // The host's registry can be behind the stored record when it starts, and a later number can
    // arrive after the restart.
    restarted.note_revision(AuthorityRevision::new(3));
    assert_eq!(
        restarted.accepted_revision(),
        AuthorityRevision::new(6),
        "a registry behind the stored record does not lower the revision"
    );
    assert!(
        !restarted.is_unwritten(),
        "a number behind the stored record is not a reason to write"
    );
    restarted.note_revision(AuthorityRevision::new(8));
    assert_eq!(
        restarted.accepted_revision(),
        AuthorityRevision::new(8),
        "a later revision after the restart is the one accepted"
    );
    assert!(restarted.is_unwritten(), "a later revision is written down");
}

/// KR-REQ-10.46: the status is stale when the last synchronisation is older than three polls on the
/// continuous clock, current up to and including the bound, and stale where its age cannot be told:
/// the host has not synchronised since it started, or the instant it recorded is later than now.
#[test]
fn the_status_is_stale_past_three_polls_and_where_its_age_cannot_be_told() {
    use kr_controller::grants::feed::STALE_AFTER;

    let host = device_id(0xf0);
    let clock = ManualClock::new();
    let mut feed = AuthorityFeed::new(host, AuthorityRevision::new(3));
    assert_eq!(
        STALE_AFTER,
        Duration::from_secs(90),
        "three polls of thirty seconds"
    );
    assert!(
        feed.status(clock.now()).stale && feed.synchronised_ago(clock.now()).is_none(),
        "a host that has not synchronised has no age"
    );

    feed.synchronised(1_000, clock.now());
    clock.advance(Duration::from_secs(90));
    assert!(
        !feed.status(clock.now()).stale,
        "a synchronisation three polls old is not older than three polls"
    );
    assert_eq!(
        feed.synchronised_ago(clock.now()),
        Some(Duration::from_secs(90))
    );
    clock.advance(Duration::from_millis(1));
    assert!(
        feed.status(clock.now()).stale,
        "a millisecond past the bound"
    );

    feed.synchronised(2_000, clock.now());
    assert!(
        !feed.status(clock.now()).stale,
        "a synchronisation after the bound clears it"
    );
    assert_eq!(
        feed.status(clock.now()).last_synchronised_at_ms,
        Nullable::some(TimestampMs::new(2_000))
    );

    // An instant later than now is no age: a clock that reads earlier than the synchronisation
    // did cannot say how long ago it was.
    let earlier = ManualClock::new();
    let reading = feed.reading(earlier.now());
    assert!(reading.status.stale);
    assert_eq!(reading.synchronised_ago, None);

    // The carrier's word still stands inside the bound.
    feed.unreachable();
    assert!(feed.status(clock.now()).stale);
    assert_eq!(
        feed.synchronised_ago(clock.now()),
        Some(Duration::ZERO),
        "and the age is still the clock's"
    );

    // A host that restarted has no instant of this run, whatever time it wrote down.
    let restored = AuthorityFeed::restore(&feed.snapshot(), None);
    let reading = restored.reading(clock.now());
    assert!(reading.status.stale);
    assert_eq!(reading.synchronised_ago, None);
    assert_eq!(
        reading.status.last_synchronised_at_ms,
        Nullable::some(TimestampMs::new(2_000))
    );
}

/// A feed that answered that this host was removed from it says so, keeps the last
/// synchronisation before it, and settles what it was still owed. The removal is written down
/// apart from the record, and a record read back without it does not carry it.
#[test]
fn a_removal_the_feed_answered_is_shown_settles_what_was_owed_and_is_kept_apart() {
    let host = device_id(0xf0);
    let mut feed = AuthorityFeed::new(host, AuthorityRevision::new(3));
    feed.enrol(host);
    let clock = ManualClock::new();
    feed.synchronised(5_000, clock.now());
    let request = kr_protocol::pairing::RevocationRequest {
        request_id: RevocationRequestId::new(Uuid::from_bytes([9; 16])),
        issuer_device_id: device_id(0xb0),
        host_device_id: host,
        target: kr_protocol::pairing::RevocationTarget::Devices {
            device_ids: [device_id(0xc0)].into_iter().collect(),
        },
        issued_at_ms: TimestampMs::new(1_000),
        issuer_key_id: kr_protocol::scalars::KeyId::from_bytes([7; 32]),
        signature: Signature64::from_bytes([0; 64]),
    };
    feed.begin(
        request,
        Basis {
            origin: "https://feed.example",
            previous: AuthorityRevision::new(3),
            registry: AuthorityRevision::new(3),
            at_ms: 5_100,
        },
    )
    .expect("taken");
    assert_eq!(
        feed.retained().len(),
        1,
        "owed to the host until it answers"
    );
    assert!(!feed.is_removed());

    feed.removed_from("https://feed.example", 6_000);
    let status = feed.status(clock.now());
    assert_eq!(
        status.removed_at_ms,
        Nullable::some(TimestampMs::new(6_000))
    );
    assert_eq!(
        status.last_synchronised_at_ms,
        Nullable::some(TimestampMs::new(5_000)),
        "a removal is not a synchronisation"
    );
    assert!(status.stale);
    assert!(
        feed.retained().is_empty(),
        "the host was removed, so nothing is owed to it"
    );
    assert!(feed.is_removed_from("https://feed.example"));
    assert!(!feed.is_removed_from("https://another.example"));

    // The first answer is the one recorded.
    feed.removed_from("https://feed.example", 9_000);
    assert_eq!(
        feed.status(clock.now()).removed_at_ms,
        Nullable::some(TimestampMs::new(6_000))
    );

    let mut restored = AuthorityFeed::restore(&feed.snapshot(), None);
    assert!(
        !restored.is_removed(),
        "a removal is written down apart from the record"
    );
    restored.restore_removal("https://feed.example", 6_000);
    assert!(restored.is_removed_from("https://feed.example"));
    assert_eq!(
        restored.status(clock.now()).removed_at_ms,
        Nullable::some(TimestampMs::new(6_000))
    );
}

/// A request the host refused after it began to take it is refused again when the feed holds it
/// again, however long after and whatever the host has issued since: the refusal is kept with the
/// record, and a request that took effect is never taken for a refused one.
#[test]
fn a_request_the_host_refused_after_it_began_is_still_refused_when_it_is_read_back() {
    let host = device_id(0xf0);
    let other = device_id(0xf1);
    let mut feed = AuthorityFeed::new(host, AuthorityRevision::new(3));
    feed.enrol(host);
    let request = |byte: u8| kr_protocol::pairing::RevocationRequest {
        request_id: RevocationRequestId::new(kr_protocol::scalars::Uuid::from_bytes([byte; 16])),
        issuer_device_id: other,
        host_device_id: host,
        target: kr_protocol::pairing::RevocationTarget::Devices {
            device_ids: [device_id(0xc0)].into_iter().collect(),
        },
        issued_at_ms: TimestampMs::new(1_000),
        issuer_key_id: kr_protocol::scalars::KeyId::from_bytes([7; 32]),
        signature: Signature64::from_bytes([0; 64]),
    };
    let refused = request(1);
    let applied = request(2);
    let basis = Basis {
        origin: "https://feed.example",
        previous: AuthorityRevision::new(3),
        registry: AuthorityRevision::new(3),
        at_ms: 5_000,
    };
    feed.begin(refused.clone(), basis).expect("taken");
    feed.begin(applied.clone(), basis).expect("taken");
    feed.took_effect(applied.request_id, AuthorityRevision::new(4));

    feed.note_refusal(&refused, host);
    feed.note_refusal(&applied, host);

    let restored = AuthorityFeed::restore(&feed.snapshot(), None);
    assert!(
        restored
            .record(refused.request_id)
            .expect("kept")
            .is_refused_by(host),
        "refused, and still refused after a restart"
    );
    assert!(
        !restored
            .record(applied.request_id)
            .expect("kept")
            .is_refused_by(host),
        "a request that took effect has a revision and is not a refused one"
    );
}

/// A host that stored its feed before the feed's removal was kept reads it back. The host's data on
/// disk is not rewritten for it: this is the record as the earlier build wrote it.
#[test]
fn a_feed_stored_before_removals_were_kept_reads_back() {
    #[derive(serde::Serialize)]
    struct EarlierFeed {
        host_device_id: DeviceId,
        accepted: AuthorityRevision,
        enrolled: CanonicalSet<DeviceId>,
        records: Vec<()>,
        last_synchronised_at_ms: Nullable<TimestampMs>,
    }
    let host = device_id(0xf0);
    let written = kr_cbor::to_canonical_vec(&EarlierFeed {
        host_device_id: host,
        accepted: AuthorityRevision::new(7),
        enrolled: [host].into_iter().collect(),
        records: Vec::new(),
        last_synchronised_at_ms: Nullable::some(TimestampMs::new(5_000)),
    })
    .expect("the earlier record encodes");
    let stored: kr_controller::grants::StoredFeed =
        kr_cbor::from_canonical_slice(&written, &kr_cbor::Limits::DEFAULT)
            .expect("the earlier record is read by this build");
    let feed = AuthorityFeed::restore(&stored, None);
    assert!(!feed.is_removed());
    assert_eq!(feed.accepted_revision(), AuthorityRevision::new(7));
    assert_eq!(
        feed.status(ManualClock::new().now())
            .last_synchronised_at_ms,
        Nullable::some(TimestampMs::new(5_000))
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.45 and KR-REQ-23.27: a local revocation through the daemon
// ---------------------------------------------------------------------------------------------

/// A supervisor that starts nothing.
///
/// These tests are about grants rather than about sessions, so nothing here creates one. A
/// supervisor that refused by pretending to have started something would make a later failure
/// look like a grant problem.
#[derive(Debug)]
struct SilentSupervisor;

impl WorkerSupervisor for SilentSupervisor {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: "this test starts no worker".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that starts nothing"
    }
}

async fn daemon() -> (kr_ipc::testing::TempHost, Arc<Controller>) {
    let temp = kr_ipc::testing::TempHost::create();
    let controller = start_daemon(&temp).await;
    (temp, controller)
}

/// Starts a daemon over an environment tree that may already hold another daemon's records,
/// waiting out a daemon this test let go that still holds the environment
/// ([`kr_controller::testing::taken_over`]).
async fn start_daemon(temp: &kr_ipc::testing::TempHost) -> Arc<Controller> {
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    kr_controller::testing::taken_over(|| {
        let secrets = environment.secrets_dir();
        Controller::start(ControllerSetup {
            paths: environment.clone(),
            environment_id,
            identity: Box::new(move || {
                let store =
                    open_store_in(&secrets).expect("a secret store for the test environment");
                Ok(
                    ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                        .expect("an identity"),
                )
            }),
            secret_store: StoreSelection::File,
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            supervisor: Box::new(SilentSupervisor),
            worker_program: std::path::PathBuf::from("/nonexistent/kr-worker"),
            build_id: BuildId::new("kr-test/0").expect("a build identifier"),
            release: "0".to_owned(),
            shell_packages: None,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
        })
    })
    .await
    .expect("the daemon starts")
}

#[tokio::test]
async fn a_local_revocation_advances_the_revision_and_answers_through_the_barrier() {
    let (_temp, controller) = daemon().await;
    let before = controller.policy().authority_revision();

    let held = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        GrantExpiry::Never,
    );
    controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("the grant is written");

    let result = tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_grant(held.grant_id, Audience::Host, None, None),
    )
    .await
    .expect("the revocation completes")
    .expect("it succeeds");

    assert!(
        result.authority_revision.get() > before.get(),
        "a local revocation advances the authority revision"
    );
    assert!(result.revoked_grants.contains(&held.grant_id));
    assert_eq!(
        result.barrier.authority_revision, result.authority_revision,
        "the barrier reports the revision the revocation advanced to"
    );
    // This daemon has no workers, so there is nothing for the barrier to be pending on. What this
    // establishes is the daemon's half: the revision moved, the answer carries the per-worker
    // report rather than only the revision, and the policy every later request is decided against
    // moved with it. The worker half — a paused worker reporting `pending`, and what its fence
    // rejected — is `crates/kr-controller/tests/barrier.rs`, against a real worker.
    assert!(result.barrier.workers.is_empty());
    assert_eq!(
        controller.policy().authority_revision(),
        result.authority_revision,
    );

    // The grant decides nothing afterwards.
    let stored = controller
        .sharing()
        .grants()
        .record(held.grant_id)
        .expect("readable")
        .expect("present");
    assert_eq!(
        decide(
            &held,
            &stored,
            &mut HostPolicy::personal(before),
            request(Method::SessionRead, 1_000)
        ),
        Err(Refusal::Revoked {
            grant_id: held.grant_id
        })
    );

    // And the revision survives a restart of the policy, because it was written down.
    let stored = controller
        .sharing()
        .grants()
        .stored_policy()
        .expect("readable")
        .expect("present");
    let restored = HostPolicy::restore(
        &stored,
        before,
        Arc::new(UtcFloor::at(stored.utc_floor_ms.get())),
    );
    assert_eq!(restored.accepted_floor(), result.authority_revision);
}

/// An authority change carrying an admission that no longer stands withdraws nothing.
#[tokio::test]
async fn a_revocation_whose_admission_no_longer_stands_withdraws_nothing() {
    let (_temp, controller) = daemon().await;
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");

    // An admission from a connection this daemon holds no registration for. Whatever the clock
    // says, it stands for nothing, and the withdrawal it was carrying does not happen.
    let lapsed = kr_controller::authority::AdmittedMutation {
        connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([1; 16])),
        admitted_revision: controller.policy().authority_revision(),
        deadline: None,
    };
    let refused = tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_grant(held.grant_id, Audience::Host, Some(&lapsed), None),
    )
    .await
    .expect("completes")
    .expect_err("an admission that no longer stands withdraws nothing");
    assert!(
        refused.to_string().contains("registration")
            || refused.to_string().contains("registered")
            || refused.to_string().contains("withdrawn"),
        "unexpected refusal: {refused}"
    );
    let stored = controller
        .sharing()
        .grants()
        .record(held.grant_id)
        .expect("readable")
        .expect("present");
    assert!(stored.revoked_at_ms.is_none(), "the grant still stands");
    assert!(
        controller
            .sharing()
            .grants()
            .fence_owed()
            .expect("readable")
            .is_empty(),
        "and nothing is owed a fence"
    );

    // The same revocation, carrying nothing, is the local owner's own and goes through.
    tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_grant(held.grant_id, Audience::Host, None, None),
    )
    .await
    .expect("completes")
    .expect("succeeds");
}

/// Revoking the same grant twice withdraws nothing the second time, and fences nothing.
#[tokio::test]
async fn a_repeated_revocation_withdraws_nothing_and_advances_nothing() {
    let (_temp, controller) = daemon().await;
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");

    let first = tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_grant(held.grant_id, Audience::Host, None, None),
    )
    .await
    .expect("completes")
    .expect("succeeds");
    assert!(!first.revoked_grants.is_empty());

    let second = tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_grant(held.grant_id, Audience::Host, None, None),
    )
    .await
    .expect("completes")
    .expect("succeeds");
    assert!(
        second.revoked_grants.is_empty(),
        "the second call withdrew nothing"
    );
    assert_eq!(
        second.authority_revision, first.authority_revision,
        "so it advanced no revision, and fenced nobody"
    );

    // A revocation that withdraws nothing still answers with **one** revision. Something else
    // advances the host's revision here, which is what the network half does when it revokes a
    // device; the repeat that follows must not name one revision and carry a barrier for another.
    controller
        .revoke_authority()
        .await
        .expect("the host advances its own revision");
    let third = tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_grant(held.grant_id, Audience::Host, None, None),
    )
    .await
    .expect("completes")
    .expect("succeeds");
    assert!(third.revoked_grants.is_empty(), "still nothing to withdraw");
    assert_eq!(
        third.authority_revision, third.barrier.authority_revision,
        "the answer and its barrier are the same moment"
    );
    assert!(
        third.authority_revision.get() > first.authority_revision.get(),
        "and it is the revision now in force, not the one this daemon last wrote down"
    );

    // The record of the first revocation is untouched: its moment and its ancestor stand.
    let stored = controller
        .sharing()
        .grants()
        .record(held.grant_id)
        .expect("readable")
        .expect("present");
    assert!(stored.revoked_at_ms.is_some());
}

#[tokio::test]
async fn a_device_revocation_takes_every_grant_that_device_held() {
    let (_temp, controller) = daemon().await;
    let recipient = device_id(0xf1);

    let first = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let second = grant(2, None, &[ActionRight::FilesRead], GrantExpiry::Never);
    let delegated = Grant {
        grant_id: grant_id(3),
        parent_grant_id: Nullable::some(first.grant_id),
        recipient_device_id: device_id(0xf2),
        ..first.clone()
    };
    for held in [&first, &second, &delegated] {
        controller
            .sharing()
            .grants()
            .issue(&record(held.clone()), || Ok(()))
            .expect("written");
    }

    let result = tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_device_authority(recipient, None, None),
    )
    .await
    .expect("the revocation completes")
    .expect("it succeeds");

    assert!(result.revoked_grants.contains(&first.grant_id));
    assert!(result.revoked_grants.contains(&second.grant_id));
    assert!(
        result.revoked_grants.contains(&delegated.grant_id),
        "a grant delegated from a revoked device's grant goes with it, wherever it landed"
    );
    assert_eq!(
        result.barrier.authority_revision, result.authority_revision,
        "the device method group completes through the dispatch barrier"
    );

    // A second revocation of the same device withdraws nothing and advances nothing.
    let again = tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_device_authority(recipient, None, None),
    )
    .await
    .expect("completes")
    .expect("succeeds");
    assert!(again.revoked_grants.is_empty());
    assert_eq!(again.authority_revision, result.authority_revision);
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.08: one action identifier, one withdrawal
// ---------------------------------------------------------------------------------------------

/// A daemon serving local clients on its own socket, for a test that submits an action the way a
/// caller does and then submits the same action again.
struct Serving {
    controller: Arc<Controller>,
    clients: tokio::task::JoinHandle<kr_controller::error::Result<()>>,
    _ending: kr_ipc::testing::Serving,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
}

impl Serving {
    async fn start() -> Self {
        Self::start_on(kr_ipc::testing::TempHost::create()).await
    }

    async fn start_on(temp: kr_ipc::testing::TempHost) -> Self {
        let controller = start_daemon(&temp).await;
        let endpoint = temp
            .environment()
            .controller_endpoint()
            .expect("an endpoint");
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds the endpoint");
        let clients = tokio::spawn(Arc::clone(&controller).serve_clients(listener));
        let ending = kr_ipc::testing::Serving::guarding(&clients);
        Self {
            temp,
            controller,
            clients,
            _ending: ending,
        }
    }

    /// Stops this daemon and starts another on the same environment tree, the way a restart of the
    /// host does: every durable record stays, and nothing held in memory does.
    async fn restart(self) -> Self {
        let Self {
            temp,
            controller,
            clients,
            ..
        } = self;
        clients.abort();
        let _ = clients.await;
        // Each connection's task holds the daemon, and the daemon holds its environment's lock
        // until the last of them ends. The daemon's own tasks can hold it a moment longer through
        // a reference this count does not see, which the start waits out.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while Arc::strong_count(&controller) > 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the stopped daemon is still held"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(controller);
        Self::start_on(temp).await
    }

    /// Takes one action's recorded answer back out of the store, as a daemon that stopped between
    /// the action's effect and its record would have left it.
    fn forget_answer(&self, action_id: kr_protocol::ids::ActionId) {
        let registry = rusqlite::Connection::open(self.temp.environment().registry_database())
            .expect("opens the registry");
        registry
            .busy_timeout(Duration::from_secs(5))
            .expect("waits for the daemon's writes");
        let changed = registry
            .execute(
                "UPDATE authority_receipts SET result = NULL, recorded_at_ms = NULL
                  WHERE action_id = ?1",
                rusqlite::params![action_id.get().as_bytes().as_slice()],
            )
            .expect("the answer is taken out");
        assert_eq!(changed, 1, "one action's answer");
    }

    /// A local caller on the daemon's own socket.
    async fn client(&self) -> kr_ipc::client::LocalClient {
        kr_ipc::client::LocalClient::connect(
            &self
                .temp
                .environment()
                .controller_endpoint()
                .expect("an endpoint"),
            kr_protocol::local::LocalClientKind::Cli,
            BuildId::new("kr-test/0").expect("a build identifier"),
        )
        .await
        .expect("connects to the control endpoint")
    }

    /// The device revocation a local caller composes under `action_id`, and the claim the host's
    /// own dispatch takes for it, taken as a first attempt that did so at `claimed_at_ms` and has
    /// not gone on to its effect.
    async fn claim_first_revocation(
        &self,
        client: &mut kr_ipc::client::LocalClient,
        action_id: kr_protocol::ids::ActionId,
        device: DeviceId,
        claimed_at_ms: u64,
    ) -> (
        kr_protocol::envelope::MutationRequest,
        kr_controller::grants::ActionClaim,
    ) {
        let mutation = client
            .compose(
                Method::DeviceRevoke,
                action_id,
                kr_protocol::envelope::ActionTarget::environment(self.temp.environment_id()),
                &kr_protocol::sharing::DeviceRevokeParams { device_id: device },
            )
            .await
            .expect("the revocation is composed");
        // A caller on this machine acts as the operating-system account it runs under.
        let actor =
            kr_protocol::ids::ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
                .expect("a principal");
        let digest =
            kr_protocol::digest::mutation_digest(&mutation, &actor).expect("the payload digest");
        let claim = self
            .controller
            .sharing()
            .grants()
            .claim_action(&actor, action_id, &digest, claimed_at_ms)
            .expect("the first attempt claims its action");
        (mutation, claim)
    }
}

/// KR-REQ-09.08: one action identifier never withdraws authority twice.
///
/// The first attempt at a device revocation claims its action and stops before its effect, as a
/// daemon task does when it is descheduled or waits on its store, and it stays stopped for longer
/// than any mutation may be admitted for. A retry of the same action is told the first attempt has
/// not finished and withdraws nothing. The device is granted something else meanwhile, and when
/// the first attempt goes on it withdraws both grants in one withdrawal: the revision moves once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_revocation_is_performed_once_however_long_its_first_attempt_waits() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let recipient = device_id(0xf1);
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");
    let before = controller.policy().authority_revision();
    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x5a; 16]));

    let stopped_since =
        kr_ipc::now_ms().get() - kr_protocol::limits::MAX_MUTATION_TTL.get() - 1_000;
    let (mutation, first) = host
        .claim_first_revocation(&mut client, action_id, recipient, stopped_since)
        .await;
    let kr_controller::grants::ActionClaim::Claimed { hold: first } = first else {
        panic!("the first attempt claims its action: {first:?}");
    };

    let retried = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers the retry");
    let after_the_retry = controller
        .sharing()
        .grants()
        .record(held.grant_id)
        .expect("readable")
        .expect("present");

    // Authority the device is given while the first attempt waits.
    let later = grant(2, None, &[ActionRight::FilesRead], GrantExpiry::Never);
    controller
        .sharing()
        .grants()
        .issue(&record(later.clone()), || Ok(()))
        .expect("written");

    // The first attempt goes on to its effect.
    let performed = tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_device_authority(recipient, None, Some(&first)),
    )
    .await
    .expect("the revocation completes")
    .expect("it succeeds");
    drop(first);

    assert!(
        after_the_retry.revoked_at_ms.is_none(),
        "the retry withdrew nothing: {retried:?}"
    );
    let refusal = retried.expect_err("the retry is answered rather than performed");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{refusal:?}"
    );
    assert!(performed.revoked_grants.contains(&held.grant_id));
    assert!(performed.revoked_grants.contains(&later.grant_id));
    assert_eq!(
        controller.policy().authority_revision().get(),
        before.get() + 1,
        "one action, one withdrawal"
    );
}

/// KR-REQ-09.08: a retry while the first attempt at a device revocation is running is told the
/// first attempt has not finished, and withdraws nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_while_a_device_revocation_runs_is_told_it_has_not_finished() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let recipient = device_id(0xf1);
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");
    let before = controller.policy().authority_revision();
    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x5b; 16]));

    let (mutation, first) = host
        .claim_first_revocation(&mut client, action_id, recipient, kr_ipc::now_ms().get())
        .await;
    assert!(
        matches!(first, kr_controller::grants::ActionClaim::Claimed { .. }),
        "{first:?}"
    );
    let refusal = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers the retry")
        .expect_err("the retry is answered rather than performed");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{refusal:?}"
    );
    let stored = controller
        .sharing()
        .grants()
        .record(held.grant_id)
        .expect("readable")
        .expect("present");
    assert!(stored.revoked_at_ms.is_none(), "nothing was withdrawn");
    assert_eq!(controller.policy().authority_revision(), before);
    drop(first);
}

/// The target a share names: the session it shares, in this environment.
fn shared_session(
    environment: EnvironmentId,
    session: SessionId,
) -> kr_protocol::envelope::ActionTarget {
    kr_protocol::envelope::ActionTarget {
        environment_id: environment,
        session_id: Nullable::some(session),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

/// What a local caller asks to share one session with one device, under the viewer role.
fn share_params(
    session: SessionId,
    recipient: DeviceId,
    parent: Option<GrantId>,
) -> kr_protocol::sharing::GrantCreateParams {
    let selection =
        kr_protocol::sharing::RoleSelection::plain(kr_protocol::sharing::SessionRole::Viewer);
    kr_protocol::sharing::GrantCreateParams {
        session_id: session,
        recipient_device_id: recipient,
        parent_grant_id: Nullable(parent),
        accepted_notices: kr_protocol::sharing::AuthorityNotice::for_actions(&selection.actions()),
        selection,
        lifetime_ms: Nullable::null(),
        owner_confirmation: Nullable::null(),
    }
}

/// KR-REQ-09.08: a share whose daemon stopped between its effect and its record is answered, after
/// a restart and with the freshness window it was sent under long gone, from the grant and the
/// invitation it wrote, and nothing is written again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_whose_record_was_never_written_is_answered_from_what_it_wrote_after_a_restart() {
    let host = Serving::start().await;
    let session = open_session(&host).await;
    host.controller
        .devices()
        .commit(&paired_record(device_id(0xf3)))
        .expect("the recipient is paired");
    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x61; 16]));
    let mutation = client
        .compose(
            Method::GrantCreate,
            action_id,
            shared_session(host.temp.environment_id(), session),
            &share_params(session, device_id(0xf3), None),
        )
        .await
        .expect("the share is composed");
    let first: kr_protocol::sharing::GrantCreateResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the grant and its invitation are written")
        .to_typed()
        .expect("a share result");
    drop(client);
    host.forget_answer(action_id);
    let written = host
        .controller
        .sharing()
        .grants()
        .records()
        .expect("readable")
        .len();

    let host = host.restart().await;
    let mut client = host.client().await;
    let again: kr_protocol::sharing::GrantCreateResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the share is answered from what it wrote, not refused as stale")
        .to_typed()
        .expect("a share result");
    assert_eq!(
        again, first,
        "the answer the first attempt would have given"
    );
    assert_eq!(
        host.controller
            .sharing()
            .grants()
            .records()
            .expect("readable")
            .len(),
        written,
        "nothing was written again"
    );
}

/// What a selection held before it could carry an earlier-history span: the six members of the
/// release before, as a type that this build's encoder never touches.
#[derive(serde::Serialize)]
struct EarlierSelection {
    role: kr_protocol::sharing::SessionRole,
    history_from_cursor_ms: Nullable<kr_protocol::scalars::TimestampMs>,
    include_live_screen: bool,
    include_question_respond: bool,
    named_questions: Vec<()>,
    named_approvals: Vec<()>,
}

/// What a share request held before its selection could carry an earlier-history span.
#[derive(serde::Serialize)]
struct EarlierShare {
    session_id: SessionId,
    recipient_device_id: DeviceId,
    parent_grant_id: Nullable<GrantId>,
    selection: EarlierSelection,
    lifetime_ms: Nullable<kr_protocol::scalars::DurationMs>,
    accepted_notices: Vec<()>,
    owner_confirmation: Nullable<GrantId>,
}

/// A share of a viewer role to one device in the shape of the release before.
fn earlier_share(session: SessionId, recipient: DeviceId) -> EarlierShare {
    EarlierShare {
        session_id: session,
        recipient_device_id: recipient,
        parent_grant_id: Nullable::null(),
        selection: EarlierSelection {
            role: kr_protocol::sharing::SessionRole::Viewer,
            history_from_cursor_ms: Nullable::null(),
            include_live_screen: false,
            include_question_respond: false,
            named_questions: Vec::new(),
            named_approvals: Vec::new(),
        },
        lifetime_ms: Nullable::null(),
        accepted_notices: Vec::new(),
        owner_confirmation: Nullable::null(),
    }
}

/// `params` with `span` added to its selection as the earlier-history span.
fn with_the_span(
    params: &impl serde::Serialize,
    span: kr_cbor::CanonicalValue,
) -> kr_protocol::envelope::ParamsValue {
    use kr_cbor::{CanonicalMap, CanonicalValue};

    let CanonicalValue::Map(whole) = kr_cbor::to_canonical_value(params).expect("a value") else {
        panic!("parameters are a map");
    };
    let entries = whole.into_entries().into_iter().map(|(key, value)| {
        let CanonicalValue::Map(selection) = value else {
            return (key, value);
        };
        if key != "selection" {
            return (key, CanonicalValue::Map(selection));
        }
        let mut members = selection.into_entries();
        members.push(("history_back_ms".to_owned(), span.clone()));
        (
            key,
            CanonicalValue::Map(CanonicalMap::from_entries(members).expect("distinct members")),
        )
    });
    CanonicalValue::Map(CanonicalMap::from_entries(entries).expect("distinct members")).into()
}

/// A share request in the shape of the release before, with a selection of six members, is
/// taken, and the same bytes again under the same action are answered from the answer the daemon
/// kept: the same grant and invitation, and nothing is written again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_request_of_the_earlier_shape_is_taken_and_its_repeat_is_answered_from_the_kept_answer()
 {
    let host = Serving::start().await;
    let session = open_session(&host).await;
    host.controller
        .devices()
        .commit(&paired_record(device_id(0xf3)))
        .expect("the recipient is paired");
    let grants = || {
        host.controller
            .sharing()
            .grants()
            .records()
            .expect("readable")
            .len()
    };
    let before = grants();
    let mut client = host.client().await;

    let earlier = client
        .compose(
            Method::GrantCreate,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x62; 16])),
            shared_session(host.temp.environment_id(), session),
            &earlier_share(session, device_id(0xf3)),
        )
        .await
        .expect("the request is composed");
    let first: kr_protocol::sharing::GrantCreateResult = client
        .repeat(&earlier)
        .await
        .expect("the daemon answers")
        .expect("a share request of the earlier shape is taken")
        .to_typed()
        .expect("a share result");
    assert_eq!(grants(), before + 1, "it wrote one grant");

    let again: kr_protocol::sharing::GrantCreateResult = client
        .repeat(&earlier)
        .await
        .expect("the daemon answers")
        .expect("the same bytes again are answered, not refused")
        .to_typed()
        .expect("a share result");
    assert_eq!(again, first, "answered from the kept answer, as it was");
    assert_eq!(grants(), before + 1, "nothing was written again");
}

/// A null span is not a way to say no span: a share request whose selection carries the member
/// as null is refused as an invalid argument and writes nothing, and the same request with the
/// member left out is taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_request_whose_selection_carries_a_null_earlier_history_span_is_refused_and_writes_nothing()
 {
    let host = Serving::start().await;
    let session = open_session(&host).await;
    host.controller
        .devices()
        .commit(&paired_record(device_id(0xf3)))
        .expect("the recipient is paired");
    let grants = || {
        host.controller
            .sharing()
            .grants()
            .records()
            .expect("readable")
            .len()
    };
    let before = grants();
    let mut client = host.client().await;
    let earlier = earlier_share(session, device_id(0xf3));

    let nulled = client
        .compose(
            Method::GrantCreate,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x64; 16])),
            shared_session(host.temp.environment_id(), session),
            &with_the_span(&earlier, kr_cbor::CanonicalValue::Null),
        )
        .await
        .expect("the request is composed");
    let refusal = client
        .repeat(&nulled)
        .await
        .expect("the daemon answers")
        .expect_err("a null span is refused");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::InvalidArgument,
        "{refusal:?}"
    );
    assert_eq!(grants(), before, "nothing was written");

    let left_out = client
        .compose(
            Method::GrantCreate,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x63; 16])),
            shared_session(host.temp.environment_id(), session),
            &earlier,
        )
        .await
        .expect("the request is composed");
    client
        .repeat(&left_out)
        .await
        .expect("the daemon answers")
        .expect("the member left out is taken");
    assert_eq!(grants(), before + 1, "the control wrote one grant");
}

/// KR-REQ-09.08: a revocation whose daemon stopped between its effect and its record is never
/// performed again. After a restart, and with the freshness window it was sent under long gone, its
/// retry is answered from the rows: the grant stands revoked, its fence ran, and the revision does
/// not move again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revocation_whose_record_was_never_written_is_answered_from_the_rows_after_a_restart() {
    let host = Serving::start().await;
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    host.controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");
    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x62; 16]));
    let mutation = client
        .compose(
            Method::GrantRevoke,
            action_id,
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::sharing::GrantRevokeParams {
                grant_id: held.grant_id,
            },
        )
        .await
        .expect("the revocation is composed");
    let first: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the grant is revoked")
        .to_typed()
        .expect("a revocation result");
    drop(client);
    host.forget_answer(action_id);

    let host = host.restart().await;
    let mut client = host.client().await;
    let again: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the revocation is answered from the rows")
        .to_typed()
        .expect("a revocation result");
    assert!(again.revoked_grants.contains(&held.grant_id), "{again:?}");
    assert_eq!(
        again.authority_revision, first.authority_revision,
        "its fence ran, so the revision did not move again"
    );
    assert_eq!(
        again.barrier.authority_revision, again.authority_revision,
        "the answer and its barrier are one moment"
    );
}

/// KR-REQ-09.08, 09.12 and 10.45: a revocation that withdrew more grants than one message's
/// collection bound, and ended before its fence, still has its withdrawal read back whole, its
/// retry settles the fence it owes, and the caller is given an answer it can decode.
///
/// The attempt stops with the daemon that made it, and the next start raises that fence. The
/// answer names the first of the grants in identity order, as many as one collection holds, and
/// says how many there were: a frame that named them all would be one the caller's decoder
/// refuses, so the revocation would have taken effect and its caller never been told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_withdrawal_larger_than_one_message_is_read_back_and_its_fence_settled() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let parent = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    controller
        .sharing()
        .grants()
        .issue(&record(parent.clone()), || Ok(()))
        .expect("written");
    // A share from before the limit holds more than a collection of a message does: the tree is
    // filled to the limit, and the rest is written as an earlier build wrote it.
    let children = kr_cbor::Limits::DEFAULT.max_collection_len + 4;
    let kept = MAX_GRANTS_PER_TREE - 1;
    for index in 0..kept {
        let child = Grant {
            grant_id: GrantId::new(Uuid::from_bytes(
                (0x1000_u128 + index as u128).to_be_bytes(),
            )),
            parent_grant_id: Nullable::some(parent.grant_id),
            recipient_device_id: device_id(0xf2),
            ..parent.clone()
        };
        controller
            .sharing()
            .grants()
            .issue(&record(child), || Ok(()))
            .expect("written");
    }
    let earlier = rusqlite::Connection::open(host.temp.environment().registry_database())
        .expect("the registry opens");
    for index in kept..children {
        let child = Grant {
            grant_id: GrantId::new(Uuid::from_bytes(
                (0x1000_u128 + index as u128).to_be_bytes(),
            )),
            parent_grant_id: Nullable::some(parent.grant_id),
            recipient_device_id: device_id(0xf2),
            ..parent.clone()
        };
        let stored = record(child.clone());
        earlier
            .execute(
                "INSERT INTO grants (grant_id, parent_grant_id, recipient_device_id, session_id,
                                     grant, issued_at_ms, activated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    child.grant_id.get().as_bytes().as_slice(),
                    parent.grant_id.get().as_bytes().as_slice(),
                    child.recipient_device_id.get().as_bytes().as_slice(),
                    stored
                        .session_id
                        .map(|session| session.get().as_bytes().to_vec()),
                    kr_cbor::to_canonical_vec(&child).expect("a grant encodes"),
                    1_000_i64,
                    1_000_i64,
                ],
            )
            .expect("a grant written before the limit");
    }
    drop(earlier);
    let before = controller.policy().authority_revision();
    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x71; 16]));
    let mutation = client
        .compose(
            Method::GrantRevoke,
            action_id,
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::sharing::GrantRevokeParams {
                grant_id: parent.grant_id,
            },
        )
        .await
        .expect("the revocation is composed");
    let actor = kr_protocol::ids::ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
        .expect("a principal");
    let digest =
        kr_protocol::digest::mutation_digest(&mutation, &actor).expect("the payload digest");
    let kr_controller::grants::ActionClaim::Claimed { hold } = controller
        .sharing()
        .grants()
        .claim_action(&actor, action_id, &digest, kr_ipc::now_ms().get())
        .expect("the attempt claims its action")
    else {
        panic!("the attempt claims its action");
    };
    controller
        .sharing()
        .grants()
        .revoke_claimed(
            parent.grant_id,
            kr_controller::grants::Scope::Host,
            kr_ipc::now_ms().get(),
            || Ok(()),
            Some(&hold),
        )
        .expect("the rows are withdrawn");
    drop(hold);
    assert_eq!(
        controller
            .sharing()
            .grants()
            .recorded_withdrawal(&actor, action_id)
            .expect("the record reads back")
            .expect("the claim holds one")
            .len(),
        children + 1,
        "every grant the revocation withdrew"
    );

    drop(client);
    let host = host.restart().await;
    let controller = &host.controller;
    let mut client = host.client().await;
    let answered: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the revocation is answered from the rows")
        .to_typed()
        .expect("an answer the caller's decoder reads");
    assert_eq!(
        answered.revoked_grants_total.get(),
        children as u64 + 1,
        "the answer says how many grants the revocation withdrew"
    );
    assert!(
        answered.revoked_grants.len() <= kr_cbor::Limits::DEFAULT.max_collection_len,
        "and names as many as one collection holds"
    );
    let first = GrantId::new(Uuid::from_bytes(0x1000_u128.to_be_bytes()));
    assert!(
        answered.revoked_grants.contains(&first)
            && !answered.revoked_grants.contains(&parent.grant_id),
        "from the front of the identity order: the parent's identity sorts after every child's"
    );
    assert!(answered.fits_a_frame());
    assert_eq!(
        controller.policy().authority_revision().get(),
        before.get() + 1,
        "the fence the withdrawal owed ran, once"
    );
    assert!(
        controller
            .sharing()
            .grants()
            .fence_owed()
            .expect("readable")
            .is_empty(),
        "and nothing is owed now"
    );
}

/// KR-REQ-09.08 and 10.45: a revocation whose attempt withdrew its grant and stopped before its
/// fence ran is answered once that fence has run. The attempt stops with the daemon that made it,
/// so the fence the withdrawal owed is raised by the next start, once, before anything is served;
/// the retry is answered from the rows, carries the revision that fence advanced to, and raises no
/// second one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unfinished_revocation_pays_the_fence_it_still_owes_before_it_is_answered() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let parent = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let child = Grant {
        grant_id: grant_id(2),
        parent_grant_id: Nullable::some(parent.grant_id),
        recipient_device_id: device_id(0xf2),
        ..parent.clone()
    };
    for held in [&parent, &child] {
        controller
            .sharing()
            .grants()
            .issue(&record(held.clone()), || Ok(()))
            .expect("written");
    }
    let before = controller.policy().authority_revision();
    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x66; 16]));
    let mutation = client
        .compose(
            Method::GrantRevoke,
            action_id,
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::sharing::GrantRevokeParams {
                grant_id: parent.grant_id,
            },
        )
        .await
        .expect("the revocation is composed");
    let actor = kr_protocol::ids::ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
        .expect("a principal");
    let digest =
        kr_protocol::digest::mutation_digest(&mutation, &actor).expect("the payload digest");

    // The attempt claims, withdraws the rows with the fence they owe under its claim, and ends
    // before the fence.
    let kr_controller::grants::ActionClaim::Claimed { hold } = controller
        .sharing()
        .grants()
        .claim_action(&actor, action_id, &digest, kr_ipc::now_ms().get())
        .expect("the attempt claims its action")
    else {
        panic!("the attempt claims its action");
    };
    controller
        .sharing()
        .grants()
        .revoke_claimed(
            parent.grant_id,
            kr_controller::grants::Scope::Host,
            kr_ipc::now_ms().get(),
            || Ok(()),
            Some(&hold),
        )
        .expect("the rows are withdrawn");
    drop(hold);
    assert!(
        !controller
            .sharing()
            .grants()
            .fence_owed()
            .expect("readable")
            .is_empty(),
        "the withdrawal owes its fence"
    );
    // The attempt stops before its fence, with the daemon that made it.
    drop(client);
    let host = host.restart().await;
    let controller = &host.controller;
    assert_eq!(
        controller.policy().authority_revision().get(),
        before.get() + 1,
        "the start raised the fence the withdrawal owed"
    );

    let mut client = host.client().await;
    let answered: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the revocation is answered from the rows")
        .to_typed()
        .expect("a revocation result");
    assert!(answered.revoked_grants.contains(&parent.grant_id));
    assert!(
        answered.revoked_grants.contains(&child.grant_id),
        "the named grant and its descendants"
    );
    assert_eq!(
        answered.authority_revision.get(),
        before.get() + 1,
        "the fence the withdrawal owed ran once, and not again for the answer"
    );
    assert!(
        controller
            .sharing()
            .grants()
            .fence_owed()
            .expect("readable")
            .is_empty(),
        "and nothing is owed now"
    );
}

/// KR-REQ-09.08: a revocation whose attempt ended before it withdrew anything is not performed
/// again: the grant it names still stands, and its retry is told the outcome is not known.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unfinished_revocation_of_a_grant_still_standing_is_unknown() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");
    let before = controller.policy().authority_revision();
    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x67; 16]));
    let mutation = client
        .compose(
            Method::GrantRevoke,
            action_id,
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::sharing::GrantRevokeParams {
                grant_id: held.grant_id,
            },
        )
        .await
        .expect("the revocation is composed");
    let actor = kr_protocol::ids::ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
        .expect("a principal");
    let digest =
        kr_protocol::digest::mutation_digest(&mutation, &actor).expect("the payload digest");
    drop(
        controller
            .sharing()
            .grants()
            .claim_action(&actor, action_id, &digest, kr_ipc::now_ms().get())
            .expect("the attempt claims its action"),
    );

    let refusal = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect_err("an unfinished revocation is not performed again");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{refusal:?}"
    );
    let stored = controller
        .sharing()
        .grants()
        .record(held.grant_id)
        .expect("readable")
        .expect("present");
    assert!(stored.revoked_at_ms.is_none(), "nothing was withdrawn");
    assert_eq!(controller.policy().authority_revision(), before);
}

/// KR-REQ-09.08: an authority change whose attempt ended in this daemon without recording what it
/// did is not performed again. A retry under a fresh window is told the outcome is not known, and
/// nothing is withdrawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_authority_change_whose_attempt_ended_unrecorded_is_not_performed_again() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let recipient = device_id(0xf1);
    let held = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");
    let before = controller.policy().authority_revision();
    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x63; 16]));
    let (mutation, first) = host
        .claim_first_revocation(&mut client, action_id, recipient, kr_ipc::now_ms().get())
        .await;
    assert!(
        matches!(first, kr_controller::grants::ActionClaim::Claimed { .. }),
        "{first:?}"
    );
    // The attempt ends, and records nothing.
    drop(first);

    let refusal = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers the retry")
        .expect_err("the retry is answered rather than performed");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{refusal:?}"
    );
    let stored = controller
        .sharing()
        .grants()
        .record(held.grant_id)
        .expect("readable")
        .expect("present");
    assert!(stored.revoked_at_ms.is_none(), "nothing was withdrawn");
    assert_eq!(controller.policy().authority_revision(), before);
}

/// One notification-preview key registration, as a paired device sends it.
fn key_registration(
    environment_id: EnvironmentId,
    action: u8,
    device: DeviceId,
    key: kr_protocol::scalars::NotificationPreviewKey,
    revision: u64,
) -> kr_protocol::envelope::MutationRequest {
    kr_protocol::envelope::MutationRequest {
        action_id: kr_protocol::ids::ActionId::new(Uuid::from_bytes([action; 16])),
        request_id: kr_protocol::ids::RequestId::new(u64::from(action)),
        method: Method::DevicePreviewKeyUpdate.into(),
        method_version: kr_protocol::method::MethodVersion::V1,
        grant_id: Nullable::null(),
        target: kr_protocol::envelope::ActionTarget::environment(environment_id),
        expected: kr_protocol::envelope::ParamsValue::empty(),
        action_window_id: kr_protocol::ids::ActionWindowId::new("window-1").expect("a window"),
        requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
        params: kr_protocol::envelope::ParamsValue::from_typed(
            &kr_protocol::sharing::DevicePreviewKeyUpdateParams {
                device_id: device,
                notification_preview: key,
                revision: kr_protocol::ids::DeviceKeyRevision::new(revision),
            },
        )
        .expect("the parameters encode"),
    }
}

/// An admission that stands, on a connection this daemon holds a registration for, which the
/// returned client keeps for as long as it is held.
async fn standing_admission(
    temp: &kr_ipc::testing::TempHost,
    controller: &Arc<Controller>,
) -> (
    kr_ipc::client::LocalClient,
    kr_controller::authority::AdmittedMutation,
    kr_ipc::testing::Serving,
) {
    let endpoint = temp
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds the endpoint");
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(controller).serve_clients(listener));
    let client = kr_ipc::client::LocalClient::connect(
        &endpoint,
        kr_protocol::local::LocalClientKind::Cli,
        BuildId::new("kr-test/0").expect("a build identifier"),
    )
    .await
    .expect("connects");
    let admission = kr_controller::authority::AdmittedMutation {
        connection_id: client.acknowledgement().connection_id,
        admitted_revision: controller.policy().authority_revision(),
        deadline: controller
            .continuous_now()
            .checked_add(Duration::from_secs(120)),
    };
    (client, admission, serving)
}

/// KR-REQ-09.08: a key registration whose attempt ended unrecorded is not answered with what
/// another action did. The first action's attempt claimed it and ended with nothing written, as an
/// attempt refused by the delivery journal does when the daemon stops before it records the
/// refusal. A second action then registers the same key at the same revision. The first action,
/// sent again, is told its outcome is not known: the device's record holds that key because of the
/// second action, and nothing this host keeps says the first one did anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unfinished_key_registration_is_not_answered_with_another_actions_registration() {
    let (temp, controller) = daemon().await;
    let (_client, admission, _serving) = standing_admission(&temp, &controller).await;
    let environment_id = temp.environment_id();
    let device = device_id(0xd1);
    let actor = kr_transport::listener::device_principal(&device);
    let initial = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    let rotated = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a keypair");
    controller
        .devices()
        .commit(&kr_controller::service::net::devices::DeviceRecord {
            device_id: device,
            endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([1; 32]),
            device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
            authorisation: kr_protocol::scalars::AuthorisationKey::from_bytes([2; 32]),
            stored_envelope: None,
            device_name: kr_protocol::pairing::DeviceName::new("phone").expect("a name"),
            platform: kr_protocol::pairing::DevicePlatform::Ios,
            grant: Grant {
                recipient_device_id: device,
                ..grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never)
            },
            paired_at_ms: TimestampMs::new(1_000),
            revoked_at_ms: None,
            expired_at_ms: None,
            committed_invitation_id: None,
            notification_preview: Some(*initial.public()),
        })
        .expect("a paired device");

    // The first action's attempt claims it and ends with nothing written and nothing recorded.
    let first = key_registration(environment_id, 0x71, device, *rotated.public(), 2);
    let digest = kr_protocol::digest::mutation_digest(&first, &actor).expect("a digest");
    let claimed = controller
        .sharing()
        .grants()
        .claim_action(&actor, first.action_id, &digest, kr_ipc::now_ms().get())
        .expect("the first attempt claims its action");
    assert!(
        matches!(claimed, kr_controller::grants::ActionClaim::Claimed { .. }),
        "{claimed:?}"
    );
    drop(claimed);

    // Another action registers the same key at the same revision.
    let second = key_registration(environment_id, 0x72, device, *rotated.public(), 2);
    controller
        .preview_key_update_action(&actor, &second, admission)
        .await
        .into_answer_for_test()
        .expect("the second action registers the key");

    let refusal = controller
        .preview_key_update_action(&actor, &first, admission)
        .await
        .into_answer_for_test()
        .expect_err("the first action is not answered with the second one's registration");
    assert_eq!(
        refusal.code(),
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{refusal}"
    );
}

/// KR-REQ-09.18: a delegation from a parent the clock says has expired is not refused as expired
/// while this host cannot write down the reading that says so.
///
/// The store refuses every write of the host's policy, and with it the clock floor. The parent ran
/// out an hour ago by the wall clock, and the floor on disk says nothing about that hour. A
/// delegation from it is refused as unrecorded: were it refused as expired, a daemon that stopped
/// before the floor was written and started with its clock wound back would decide the other way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delegation_is_not_refused_as_expired_on_a_reading_this_host_could_not_write() {
    let host = Serving::start().await;
    let session = open_session(&host).await;
    let host_device = DeviceId::new(host.temp.environment_id().get());
    let now_ms = kr_ipc::now_ms().get();
    let parent = Grant {
        recipient_device_id: host_device,
        issuer_device_id: host_device,
        environment_selector: EnvironmentSelector::These {
            environment_ids: [host.temp.environment_id()].into_iter().collect(),
        },
        session_selector: SessionSelector::These {
            session_ids: [session].into_iter().collect(),
        },
        history: HistoryScope {
            lower_bound_ms: Nullable::some(TimestampMs::new(now_ms - 2 * 60 * 60 * 1000)),
            ..no_history()
        },
        authority_revision: host.controller.policy().authority_revision(),
        expiry: GrantExpiry::At {
            expires_at_ms: TimestampMs::new(now_ms - 60 * 60 * 1000),
        },
        ..grant(
            0x31,
            None,
            &[ActionRight::SessionView, ActionRight::SessionShare],
            GrantExpiry::Never,
        )
    };
    host.controller
        .sharing()
        .grants()
        .issue(
            &GrantRecord {
                issued_at_ms: now_ms - 2 * 60 * 60 * 1000,
                activated_at_ms: Some(now_ms - 2 * 60 * 60 * 1000),
                session_id: Some(session),
                ..record(parent.clone())
            },
            || Ok(()),
        )
        .expect("the parent");

    let registry = rusqlite::Connection::open(host.temp.environment().registry_database())
        .expect("opens the registry");
    registry
        .busy_timeout(Duration::from_secs(5))
        .expect("waits for the daemon's writes");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_policy BEFORE INSERT ON host_authority
             WHEN NEW.key = 'policy'
             BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the fault is in place");

    host.controller
        .devices()
        .commit(&paired_record(device_id(0xf3)))
        .expect("the recipient is paired");
    let mut client = host.client().await;
    let refusal = client
        .mutate(
            Method::GrantCreate,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x65; 16])),
            shared_session(host.temp.environment_id(), session),
            &share_params(session, device_id(0xf3), Some(parent.grant_id)),
        )
        .await
        .expect("the daemon answers")
        .expect_err("a delegation from an expired parent is refused");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::StorageUnavailable,
        "{refusal:?}"
    );
    registry
        .execute_batch("DROP TRIGGER refuse_policy;")
        .expect("the fault is cleared");
}

/// A session this host's registry holds as open and whose worker the daemon has reached, with no
/// worker running behind it: what a share is about.
async fn open_session(host: &Serving) -> SessionId {
    use kr_controller::registry::{LaunchPhase, Registry};

    let mut registry = Registry::open(
        host.temp.environment().registry_database(),
        host.temp.environment_id(),
    )
    .expect("the registry opens beside the daemon's own handle");
    let admitted = registry
        .reserve(
            &kr_protocol::ids::ActorId::new("local:501").expect("an actor"),
            kr_ipc::new_uuid(),
            kr_protocol::scalars::Digest256::from_bytes([0x5e; 32]),
            &[0xa0],
            TimestampMs::new(kr_ipc::now_ms().get()),
        )
        .expect("the session is reserved");
    registry
        .set_phase(admitted.reservation.reservation_id, LaunchPhase::Live)
        .expect("the session is live");
    let session = admitted.reservation.session_id;
    host.controller.list_worker_for_tests(session).await;
    session
}

/// A paired device's record, as this host commits one when a pairing completes.
fn paired_record(device: DeviceId) -> kr_controller::service::net::devices::DeviceRecord {
    kr_controller::service::net::devices::DeviceRecord {
        device_id: device,
        endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes(kr_cbor::sha256(
            device.get().as_bytes(),
        )),
        device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
        authorisation: kr_protocol::scalars::AuthorisationKey::from_bytes([2; 32]),
        stored_envelope: None,
        device_name: kr_protocol::pairing::DeviceName::new("phone").expect("a name"),
        platform: kr_protocol::pairing::DevicePlatform::Ios,
        grant: Grant {
            recipient_device_id: device,
            ..grant(0x40, None, &[ActionRight::SessionView], GrantExpiry::Never)
        },
        paired_at_ms: TimestampMs::new(1_000),
        revoked_at_ms: None,
        expired_at_ms: None,
        committed_invitation_id: None,
        notification_preview: None,
    }
}

/// The device revocation a local caller composes under `action`, and the hold of the first attempt
/// that claimed it, which goes on to act under it.
async fn device_revocation_claimed(
    host: &Serving,
    client: &mut kr_ipc::client::LocalClient,
    action: u8,
    device: DeviceId,
) -> (
    kr_protocol::envelope::MutationRequest,
    kr_controller::grants::ClaimHold,
) {
    let (mutation, claimed) = host
        .claim_first_revocation(
            client,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([action; 16])),
            device,
            kr_ipc::now_ms().get(),
        )
        .await;
    let kr_controller::grants::ActionClaim::Claimed { hold } = claimed else {
        panic!("the first attempt claims its action: {claimed:?}");
    };
    (mutation, hold)
}

/// KR-REQ-09.08 and 23.27: a device revocation whose attempt ended unrecorded is answered from the
/// rows only once the device's own record stands revoked, its last write.
///
/// One attempt withdrew the device's grants and ended before its record: grants withdrawn beside a
/// record still live are not a finished withdrawal, and the retry is told the outcome is not
/// known. Another withdrew everything, its record too, and ended before its answer: the retry is
/// answered with what it withdrew.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unfinished_device_revocation_is_answered_only_once_the_device_record_is_revoked() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let mut client = host.client().await;

    let partial = device_id(0xd2);
    let partial_grant = Grant {
        recipient_device_id: partial,
        ..grant(0x41, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    controller
        .devices()
        .commit(&paired_record(partial))
        .expect("a paired device");
    controller
        .sharing()
        .grants()
        .issue(&record(partial_grant.clone()), || Ok(()))
        .expect("written");
    let (unfinished, hold) = device_revocation_claimed(&host, &mut client, 0x68, partial).await;
    controller
        .sharing()
        .grants()
        .revoke_device(partial, kr_ipc::now_ms().get(), || Ok(()), Some(&hold))
        .expect("the grants are withdrawn");
    drop(hold);
    let refusal = client
        .repeat(&unfinished)
        .await
        .expect("the daemon answers")
        .expect_err("a withdrawal short of the device's record is not called finished");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{refusal:?}"
    );
    assert!(
        controller
            .devices()
            .record_for_device(partial)
            .expect("readable")
            .expect("present")
            .revoked_at_ms
            .is_none(),
        "and it is not finished for it"
    );

    let whole = device_id(0xd3);
    let whole_grant = Grant {
        recipient_device_id: whole,
        ..grant(0x42, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    controller
        .devices()
        .commit(&paired_record(whole))
        .expect("a paired device");
    controller
        .sharing()
        .grants()
        .issue(&record(whole_grant.clone()), || Ok(()))
        .expect("written");
    let (finished, hold) = device_revocation_claimed(&host, &mut client, 0x69, whole).await;
    let performed = tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_device_authority(whole, None, Some(&hold)),
    )
    .await
    .expect("the withdrawal completes")
    .expect("it succeeds");
    drop(hold);
    let mut client = host.client().await;
    let answered: kr_protocol::sharing::RevocationResult = client
        .repeat(&finished)
        .await
        .expect("the daemon answers")
        .expect("the revocation is answered from the rows")
        .to_typed()
        .expect("a revocation result");
    assert_eq!(
        answered.revoked_grants, performed.revoked_grants,
        "what the attempt withdrew"
    );
    assert!(answered.revoked_grants.contains(&whole_grant.grant_id));
    assert_eq!(
        answered.authority_revision, performed.authority_revision,
        "its fence ran, so the revision did not move again"
    );
}

/// KR-REQ-09.08 and 23.27: a device whose record was revoked some other way, with its grants still
/// standing, is not a finished device revocation. An unfinished revocation of it is told the
/// outcome is not known, and nothing is withdrawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unfinished_device_revocation_is_not_answered_while_the_device_holds_live_grants() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let mut client = host.client().await;
    let device = device_id(0xd5);
    let held = Grant {
        recipient_device_id: device,
        ..grant(0x45, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    controller
        .devices()
        .commit(&paired_record(device))
        .expect("a paired device");
    controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");
    let before = controller.policy().authority_revision();
    let (unfinished, hold) = device_revocation_claimed(&host, &mut client, 0x6e, device).await;
    drop(hold);
    // The record alone, as the network half's own revocation of a device writes it.
    assert!(
        controller
            .devices()
            .revoke(device, TimestampMs::new(kr_ipc::now_ms().get()))
            .expect("the record is written"),
        "the record is revoked"
    );

    let refusal = client
        .repeat(&unfinished)
        .await
        .expect("the daemon answers")
        .expect_err("a device holding live grants is not a finished revocation");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{refusal:?}"
    );
    let stored = controller
        .sharing()
        .grants()
        .record(held.grant_id)
        .expect("readable")
        .expect("present");
    assert!(stored.revoked_at_ms.is_none(), "nothing was withdrawn");
    assert_eq!(controller.policy().authority_revision(), before);
}

/// KR-REQ-09.08 and 23.27: what a device revocation answered from its claim withdrew is told apart
/// from an earlier revocation by the claim. On a clock floor ahead of this machine's clock, one of
/// the device's grants withdrawn on its own and the device's revocation are given moments one after
/// the other; the retry names only what the device's revocation withdrew.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_revocation_on_a_floor_ahead_of_the_clock_names_only_what_it_withdrew() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let device = device_id(0xd6);
    controller
        .devices()
        .commit(&paired_record(device))
        .expect("a paired device");
    let earlier = Grant {
        recipient_device_id: device,
        ..grant(0x46, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    let later = Grant {
        recipient_device_id: device,
        ..grant(0x47, None, &[ActionRight::FilesRead], GrantExpiry::Never)
    };
    for held in [&earlier, &later] {
        controller
            .sharing()
            .grants()
            .issue(&record(held.clone()), || Ok(()))
            .expect("written");
    }
    // A reading an hour ahead of this machine's clock, so every reading after it is held there.
    let ahead = kr_ipc::now_ms().get() + 60 * 60 * 1000;
    controller
        .update_policy(|policy| policy.observe_utc(ahead))
        .expect("the floor is written");
    tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_grant(earlier.grant_id, Audience::Host, None, None),
    )
    .await
    .expect("the earlier revocation completes")
    .expect("it succeeds");

    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x6f; 16]));
    let mutation = client
        .compose(
            Method::DeviceRevoke,
            action_id,
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::sharing::DeviceRevokeParams { device_id: device },
        )
        .await
        .expect("the revocation is composed");
    let first: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the device is revoked")
        .to_typed()
        .expect("a revocation result");
    let moments: Vec<Option<u64>> = [&earlier, &later]
        .iter()
        .map(|held| {
            controller
                .sharing()
                .grants()
                .record(held.grant_id)
                .expect("readable")
                .expect("present")
                .revoked_at_ms
        })
        .collect();
    // The clock is behind the floor, so both withdrawals are made at moments the floor holds up;
    // each change has a moment of its own, and the earlier withdrawal is the one before.
    assert!(
        moments[0].is_some() && moments[0] < moments[1],
        "both are withdrawn, the earlier first: {moments:?}"
    );
    assert!(!first.revoked_grants.contains(&earlier.grant_id));
    drop(client);
    host.forget_answer(action_id);

    let mut client = host.client().await;
    let again: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the revocation is answered from its claim")
        .to_typed()
        .expect("a revocation result");
    assert_eq!(
        again.revoked_grants, first.revoked_grants,
        "the answer the first attempt gave"
    );
    assert_eq!(again.authority_revision, first.authority_revision);
}

/// The claim a local caller's action takes, taken by a first attempt that then ended without
/// recording anything, as the host's own dispatch takes it.
fn claimed_and_left(host: &Serving, mutation: &kr_protocol::envelope::MutationRequest) {
    let actor = kr_protocol::ids::ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
        .expect("a principal");
    let digest =
        kr_protocol::digest::mutation_digest(mutation, &actor).expect("the payload digest");
    let claimed = host
        .controller
        .sharing()
        .grants()
        .claim_action(&actor, mutation.action_id, &digest, kr_ipc::now_ms().get())
        .expect("the attempt claims its action");
    assert!(
        matches!(claimed, kr_controller::grants::ActionClaim::Claimed { .. }),
        "{claimed:?}"
    );
}

/// KR-REQ-09.08: a revocation answered from the rows names what the rows say it withdrew, which is
/// the answer its first attempt gave: not a descendant an earlier revocation had withdrawn already.
/// A revocation of a grant that went with its ancestor names nothing, as a repeat does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revocation_answered_from_the_rows_names_only_what_it_withdrew() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let parent = grant(1, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let earlier = Grant {
        grant_id: grant_id(2),
        parent_grant_id: Nullable::some(parent.grant_id),
        recipient_device_id: device_id(0xf2),
        ..parent.clone()
    };
    let later = Grant {
        grant_id: grant_id(3),
        parent_grant_id: Nullable::some(parent.grant_id),
        recipient_device_id: device_id(0xf3),
        ..parent.clone()
    };
    for held in [&parent, &earlier, &later] {
        controller
            .sharing()
            .grants()
            .issue(&record(held.clone()), || Ok(()))
            .expect("written");
    }
    tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_grant(earlier.grant_id, Audience::Host, None, None),
    )
    .await
    .expect("the earlier revocation completes")
    .expect("it succeeds");

    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x6b; 16]));
    let mutation = client
        .compose(
            Method::GrantRevoke,
            action_id,
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::sharing::GrantRevokeParams {
                grant_id: parent.grant_id,
            },
        )
        .await
        .expect("the revocation is composed");
    let first: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the grant is revoked")
        .to_typed()
        .expect("a revocation result");
    assert!(first.revoked_grants.contains(&parent.grant_id));
    assert!(first.revoked_grants.contains(&later.grant_id));
    assert!(!first.revoked_grants.contains(&earlier.grant_id));
    drop(client);
    host.forget_answer(action_id);

    // The fence the first attempt ran withdrew that connection's registration.
    let mut client = host.client().await;
    let again: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the revocation is answered from the rows")
        .to_typed()
        .expect("a revocation result");
    assert_eq!(
        again.revoked_grants, first.revoked_grants,
        "the answer the first attempt gave"
    );
    assert_eq!(again.authority_revision, first.authority_revision);

    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x6c; 16]));
    let mutation = client
        .compose(
            Method::GrantRevoke,
            action_id,
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::sharing::GrantRevokeParams {
                grant_id: later.grant_id,
            },
        )
        .await
        .expect("the revocation is composed");
    claimed_and_left(&host, &mutation);
    let answered: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the revocation is answered from the rows")
        .to_typed()
        .expect("a revocation result");
    assert!(
        answered.revoked_grants.is_empty(),
        "the grant went with its ancestor, so a revocation naming it withdrew nothing: \
         {answered:?}"
    );
    assert_eq!(
        answered.authority_revision, first.authority_revision,
        "and it advanced nothing"
    );
}

/// KR-REQ-09.08 and 23.27: a device revocation answered from the rows names the grants withdrawn
/// with the device's record, which is the answer its first attempt gave: not a grant of the
/// device's that an earlier revocation had withdrawn already.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_revocation_answered_from_the_rows_names_only_what_it_withdrew() {
    let host = Serving::start().await;
    let controller = &host.controller;
    let device = device_id(0xd4);
    controller
        .devices()
        .commit(&paired_record(device))
        .expect("a paired device");
    let earlier = Grant {
        recipient_device_id: device,
        ..grant(0x43, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    let later = Grant {
        recipient_device_id: device,
        ..grant(0x44, None, &[ActionRight::FilesRead], GrantExpiry::Never)
    };
    for held in [&earlier, &later] {
        controller
            .sharing()
            .grants()
            .issue(&record(held.clone()), || Ok(()))
            .expect("written");
    }
    tokio::time::timeout(
        Duration::from_secs(20),
        controller.revoke_grant(earlier.grant_id, Audience::Host, None, None),
    )
    .await
    .expect("the earlier revocation completes")
    .expect("it succeeds");

    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x6d; 16]));
    let mutation = client
        .compose(
            Method::DeviceRevoke,
            action_id,
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::sharing::DeviceRevokeParams { device_id: device },
        )
        .await
        .expect("the revocation is composed");
    let first: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the device is revoked")
        .to_typed()
        .expect("a revocation result");
    assert!(first.revoked_grants.contains(&later.grant_id));
    assert!(!first.revoked_grants.contains(&earlier.grant_id));
    drop(client);
    host.forget_answer(action_id);

    let mut client = host.client().await;
    let again: kr_protocol::sharing::RevocationResult = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect("the revocation is answered from the rows")
        .to_typed()
        .expect("a revocation result");
    assert_eq!(
        again.revoked_grants, first.revoked_grants,
        "the answer the first attempt gave"
    );
    assert_eq!(again.authority_revision, first.authority_revision);
}

/// KR-REQ-09.08: a destination's credential whose attempt ended unrecorded is not set again.
/// Nothing this host keeps says which request set a credential, so the retry is told the outcome
/// is not known.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unfinished_destination_credential_is_unknown() {
    let host = Serving::start().await;
    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x6a; 16]));
    let mutation = client
        .compose(
            Method::DeliveryDestinationSecretSet,
            action_id,
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::delivery::DeliveryDestinationSecretSetParams {
                destination_id: "alerts".to_owned(),
                secret: kr_protocol::delivery::DestinationSecret::Slack {
                    webhook_url: kr_protocol::delivery::SecretText::new(
                        "https://hooks.slack.com/services/T000/B000/XXXXXXXXXXXXXXXX",
                    )
                    .expect("a credential"),
                },
            },
        )
        .await
        .expect("the credential is composed");
    let actor = kr_protocol::ids::ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
        .expect("a principal");
    let digest =
        kr_protocol::digest::mutation_digest(&mutation, &actor).expect("the payload digest");
    drop(
        host.controller
            .sharing()
            .grants()
            .claim_action(&actor, action_id, &digest, kr_ipc::now_ms().get())
            .expect("the attempt claims its action"),
    );

    let refusal = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect_err("an unfinished credential is not set again");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{refusal:?}"
    );
}

/// KR-REQ-09.08: an authority change refused before its effect is refused the same way when the
/// same action is sent again, rather than performed or reported as running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_authority_change_is_refused_the_same_way_when_it_is_sent_again() {
    let host = Serving::start().await;
    let mut client = host.client().await;
    let action_id = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x64; 16]));
    // A delegation from a grant this host does not hold.
    let mutation = client
        .compose(
            Method::GrantCreate,
            action_id,
            shared_session(host.temp.environment_id(), session_id(0xa1)),
            &share_params(session_id(0xa1), device_id(0xf3), Some(grant_id(0x77))),
        )
        .await
        .expect("the share is composed");
    let first = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect_err("a delegation from nothing is refused");
    assert_eq!(first.code, kr_protocol::error::ErrorCode::PermissionDenied);
    let again = client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .expect_err("the same action is refused again");
    assert_eq!(again.code, first.code, "{again:?}");
    assert_eq!(again.message, first.message);
    assert!(
        host.controller
            .sharing()
            .grants()
            .records()
            .expect("readable")
            .is_empty(),
        "nothing was written"
    );
}

/// KR-REQ-09.08, KR-REQ-22.09: a description setting that was written, and the stopping of a fetch,
/// are answered from their records when the same action is sent again with the freshness window it
/// was sent under gone, as the other host settings are, and the setting is not written again. The
/// control is the same retry before the restart, under the window that still stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_description_setting_that_was_written_is_answered_from_its_record_after_a_restart() {
    use kr_protocol::describe::{DescriptionConfigureParams, DescriptionSetup};

    let host = Serving::start().await;
    let mut client = host.client().await;
    let environment = kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id());
    let battery = |on_battery: bool| DescriptionConfigureParams {
        enabled: Nullable::null(),
        on_battery: Nullable::some(on_battery),
    };
    let allowed = client
        .compose(
            Method::DescriptionConfigure,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x66; 16])),
            environment.clone(),
            &battery(true),
        )
        .await
        .expect("the setting is composed");
    let first: DescriptionSetup = client
        .repeat(&allowed)
        .await
        .expect("the daemon answers")
        .expect("the setting is written")
        .to_typed()
        .expect("a setup");
    assert!(first.on_battery);

    // The control: the same action under the window that stands is answered from its record.
    let same: DescriptionSetup = client
        .repeat(&allowed)
        .await
        .expect("the daemon answers")
        .expect("the same action is answered")
        .to_typed()
        .expect("a setup");
    assert_eq!(same, first);

    // The stopping of a fetch that is not running writes nothing and answers with the setup, which
    // is its record.
    let stop = client
        .compose(
            Method::DescriptionDownload,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x68; 16])),
            environment.clone(),
            &kr_protocol::describe::DescriptionDownloadParams {
                action: kr_protocol::describe::DescriptionDownloadAction::Cancel,
            },
        )
        .await
        .expect("the stop is composed");
    let stopped: DescriptionSetup = client
        .repeat(&stop)
        .await
        .expect("the daemon answers")
        .expect("a fetch that is not running is stopped")
        .to_typed()
        .expect("a setup");

    // Another action takes it back, so that a second write of the first would show.
    let forbidden = client
        .compose(
            Method::DescriptionConfigure,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x67; 16])),
            environment,
            &battery(false),
        )
        .await
        .expect("the setting is composed");
    let second: DescriptionSetup = client
        .repeat(&forbidden)
        .await
        .expect("the daemon answers")
        .expect("the setting is written")
        .to_typed()
        .expect("a setup");
    assert!(!second.on_battery);
    drop(client);

    let host = host.restart().await;
    let mut client = host.client().await;
    let again: DescriptionSetup = client
        .repeat(&allowed)
        .await
        .expect("the daemon answers")
        .expect("the setting is answered from its record, not refused as stale")
        .to_typed()
        .expect("a setup");
    assert_eq!(again, first, "the answer the first attempt gave");
    let stopped_again: DescriptionSetup = client
        .repeat(&stop)
        .await
        .expect("the daemon answers")
        .expect("the stop is answered from its record, not refused as stale")
        .to_typed()
        .expect("a setup");
    assert_eq!(stopped_again, stopped, "the answer the first attempt gave");
    let standing: DescriptionSetup = client
        .request(
            Method::DescriptionSetup,
            &kr_protocol::describe::DescriptionSetupParams {},
        )
        .await
        .expect("the daemon answers")
        .expect("setup reads")
        .to_typed()
        .expect("a setup");
    assert!(!standing.on_battery, "the setting was not written again");
}

/// Issuing and revoking the same subtree from two threads leaves a consistent store.
///
/// A smoke test rather than a regression test for the read-then-write gap: it starts two threads
/// and does not control which reaches the store first, so both serial orders pass. What the
/// property actually rests on is [`GrantDirectory`]'s immediate transaction, which holds the write
/// lock from before the subtree is read until after it is updated. This checks that the two orders
/// are both *consistent*, which is what a caller can observe.
#[test]
fn issuing_and_revoking_one_subtree_at_once_leaves_a_consistent_store() {
    use std::sync::Arc;

    let directory = Arc::new(GrantDirectory::in_memory().expect("a grant store"));
    let parent = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::FilesRead],
        GrantExpiry::Never,
    );
    directory
        .issue(&record(parent.clone()), || Ok(()))
        .expect("the parent");

    // Two threads: one revoking the parent, one delegating from it. Whichever order the store
    // settles them in, the outcome has to be consistent — either the child was written and the
    // cascade took it, or the child was refused because its parent had gone.
    let child = Grant {
        grant_id: grant_id(2),
        parent_grant_id: Nullable::some(parent.grant_id),
        actions: [ActionRight::SessionView].into_iter().collect(),
        ..parent.clone()
    };
    let revoking = {
        let directory = Arc::clone(&directory);
        let parent_id = parent.grant_id;
        std::thread::spawn(move || directory.revoke(parent_id, 4_000, || Ok(())))
    };
    let issuing = {
        let directory = Arc::clone(&directory);
        let child = child.clone();
        std::thread::spawn(move || directory.issue(&record(child), || Ok(())))
    };
    let revocation = revoking.join().expect("the revoking thread finishes");
    let issued = issuing.join().expect("the issuing thread finishes");
    revocation.expect("the revocation succeeds");

    match directory.record(child.grant_id).expect("readable") {
        Some(written) => {
            assert!(
                issued.is_ok(),
                "a child that is in the store was written successfully"
            );
            assert!(
                written.revoked_at_ms.is_some(),
                "a child written before the cascade ran is revoked with its parent"
            );
        }
        None => assert!(
            issued.is_err(),
            "a child that is not in the store was refused"
        ),
    }
}

/// Raw SQL against the host's registry, past what the store's own writers take.
fn registry_statement(host: &Serving, sql: &str) {
    let registry = rusqlite::Connection::open(host.temp.environment().registry_database())
        .expect("opens the registry");
    registry
        .busy_timeout(Duration::from_secs(10))
        .expect("waits for the daemon's own writes");
    registry.execute_batch(sql).expect("the statement runs");
}

fn key_literal(grant_id: GrantId) -> String {
    let hex: String = grant_id
        .get()
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("X'{hex}'")
}

/// A device's revocation through the `device.revoke` method, with the admission a real caller
/// carries: the answer, or the daemon's refusal.
async fn device_revoke_method(
    host: &Serving,
    action: u8,
    device: DeviceId,
) -> Result<kr_protocol::sharing::RevocationResult, kr_protocol::error::ProtocolError> {
    let mut client = host.client().await;
    let mutation = client
        .compose(
            Method::DeviceRevoke,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([action; 16])),
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::sharing::DeviceRevokeParams { device_id: device },
        )
        .await
        .expect("the revocation is composed");
    client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .map(|value| value.to_typed().expect("a revocation result"))
}

/// A device whose only grants row cannot be read is revoked by the `device.revoke` method: the
/// grants transaction marks the row and writes its debt, which counts as a withdrawal, so the
/// admission is not asked again after a fence is already published, and the device's record is
/// marked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_whose_only_row_is_damaged_is_revoked_through_the_device_revoke_method() {
    let host = Serving::start().await;
    let device = device_id(0xd7);
    host.controller
        .devices()
        .commit(&paired_record(device))
        .expect("a paired device");
    let held = Grant {
        recipient_device_id: device,
        ..grant(0x48, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    host.controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");
    registry_statement(
        &host,
        &format!(
            "UPDATE grants SET grant = X'00' WHERE grant_id = {};",
            key_literal(held.grant_id)
        ),
    );
    if let Err(error) = device_revoke_method(&host, 0x71, device).await {
        panic!("a row that cannot be read does not stop the revocation: {error:?}");
    }
    let record = host
        .controller
        .devices()
        .record_for_device(device)
        .expect("the directory reads")
        .expect("the device is recorded");
    assert!(record.revoked_at_ms.is_some(), "the device is revoked");
}

/// The device's readable grant is withdrawn and another device's damaged row is marked revoked,
/// in the one call, with the admission the method carries.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_revoke_beside_another_devices_damaged_row_withdraws_the_grant_and_marks_the_row()
{
    let host = Serving::start().await;
    let device = device_id(0xd8);
    host.controller
        .devices()
        .commit(&paired_record(device))
        .expect("a paired device");
    let held = Grant {
        recipient_device_id: device,
        ..grant(0x49, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    let other = Grant {
        recipient_device_id: device_id(0xd9),
        ..grant(0x4a, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    for row in [&held, &other] {
        host.controller
            .sharing()
            .grants()
            .issue(&record(row.clone()), || Ok(()))
            .expect("written");
    }
    registry_statement(
        &host,
        &format!(
            "UPDATE grants SET parent_grant_id = X'00' WHERE grant_id = {};",
            key_literal(other.grant_id)
        ),
    );
    let answer = device_revoke_method(&host, 0x72, device)
        .await
        .expect("the revocation is not stopped by another device's row");
    assert!(answer.revoked_grants.contains(&held.grant_id));
    let marked: bool = rusqlite::Connection::open(host.temp.environment().registry_database())
        .expect("opens the registry")
        .query_row(
            &format!(
                "SELECT revoked_at_ms IS NOT NULL FROM grants WHERE grant_id = {}",
                key_literal(other.grant_id)
            ),
            [],
            |row| row.get(0),
        )
        .expect("the row reads");
    assert!(marked, "the damaged row is marked revoked");
}

/// The owner's `grant.revoke` through the method, with the admission a real caller carries.
async fn grant_revoke_method(
    host: &Serving,
    action: u8,
    grant: GrantId,
) -> Result<kr_protocol::sharing::RevocationResult, kr_protocol::error::ProtocolError> {
    let mut client = host.client().await;
    let mutation = client
        .compose(
            Method::GrantRevoke,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([action; 16])),
            kr_protocol::envelope::ActionTarget::environment(host.temp.environment_id()),
            &kr_protocol::sharing::GrantRevokeParams { grant_id: grant },
        )
        .await
        .expect("the revocation is composed");
    client
        .repeat(&mutation)
        .await
        .expect("the daemon answers")
        .map(|value| value.to_typed().expect("a revocation result"))
}

/// A device whose row names another device in its recipient column is still revoked by the method,
/// with its record marked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_whose_row_names_another_device_in_its_column_is_still_revoked_through_the_method()
{
    let host = Serving::start().await;
    let device = device_id(0xda);
    host.controller
        .devices()
        .commit(&paired_record(device))
        .expect("a paired device");
    let held = Grant {
        recipient_device_id: device,
        ..grant(0x4b, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    host.controller
        .sharing()
        .grants()
        .issue(&record(held.clone()), || Ok(()))
        .expect("written");
    registry_statement(
        &host,
        &format!(
            "UPDATE grants SET recipient_device_id = X'{}' WHERE grant_id = {};",
            "ee".repeat(16),
            key_literal(held.grant_id)
        ),
    );
    device_revoke_method(&host, 0x73, device)
        .await
        .expect("a row whose column names another device does not stop the revocation");
    assert!(
        host.controller
            .devices()
            .record_for_device(device)
            .expect("the directory reads")
            .expect("the device is recorded")
            .revoked_at_ms
            .is_some(),
        "the device is revoked"
    );
}

/// The owner's `grant.revoke` beside a row that names no grant ends the owner's own connection
/// with the fence of the whole host, and is still answered: the proof of the withdrawal tells the
/// local door to answer before its own connection is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owners_grant_revoke_beside_a_row_with_no_name_is_answered() {
    let host = Serving::start().await;
    let held = grant(0x4c, None, &[ActionRight::SessionView], GrantExpiry::Never);
    let other = grant(0x4d, None, &[ActionRight::SessionView], GrantExpiry::Never);
    for row in [&held, &other] {
        host.controller
            .sharing()
            .grants()
            .issue(&record(row.clone()), || Ok(()))
            .expect("written");
    }
    registry_statement(
        &host,
        &format!(
            "UPDATE grants SET grant_id = X'00', grant = X'00' WHERE grant_id = {};",
            key_literal(other.grant_id)
        ),
    );
    let answer = match grant_revoke_method(&host, 0x74, held.grant_id).await {
        Ok(answer) => answer,
        Err(error) => panic!("the revocation is answered, not left unknown: {error:?}"),
    };
    assert!(answer.revoked_grants.contains(&held.grant_id));
}

// --- Where each grant's access began (KR-REQ-23.45) ---------------------------------------------

/// A counter a case sets by hand: it can go down, which a real one does not. It counts the
/// readings of the order counter.
#[derive(Debug)]
struct SetClock(std::sync::atomic::AtomicU64, std::sync::atomic::AtomicU64);

impl SetClock {
    fn at(ms: u64) -> Arc<Self> {
        Arc::new(Self(
            std::sync::atomic::AtomicU64::new(ms),
            std::sync::atomic::AtomicU64::new(0),
        ))
    }

    fn set(&self, ms: u64) {
        self.0.store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    fn reads(&self) -> u64 {
        self.1.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl kr_ipc::clock::SharedClock for SetClock {
    fn boot_elapsed_ms(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn order_elapsed_ms(&self) -> u64 {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.boot_elapsed_ms()
    }
}

/// The counter `clock` reads, in the boot `epoch`.
fn boot_in(clock: &Arc<SetClock>, epoch: u64) -> kr_controller::boots::BootClock {
    kr_controller::boots::BootClock::new(
        Arc::clone(clock) as Arc<dyn kr_ipc::clock::SharedClock>,
        kr_protocol::ids::BootEpoch::new(epoch),
    )
}

/// The start point a grant has: the wall moment, the boot's epoch and the counter reading.
fn start_of(database: &std::path::Path, grant: GrantId) -> Option<(u64, u64, u64)> {
    rusqlite::Connection::open(database)
        .expect("the store opens")
        .query_row(
            "SELECT wall_ms, boot_epoch, boot_ms FROM grant_starts WHERE grant_id = ?1",
            rusqlite::params![grant.get().as_bytes().as_slice()],
            |row| {
                let epoch: Vec<u8> = row.get(1)?;
                Ok((
                    row.get::<_, i64>(0)?.try_into().unwrap_or_default(),
                    u64::from_be_bytes(epoch.try_into().unwrap_or_default()),
                    row.get::<_, i64>(2)?.try_into().unwrap_or_default(),
                ))
            },
        )
        .ok()
}

/// The boot's row: its high and whether it is spoiled.
fn boot_row(database: &std::path::Path, epoch: u64) -> Option<(i64, i64)> {
    rusqlite::Connection::open(database)
        .expect("the store opens")
        .query_row(
            "SELECT high_ms, spoiled FROM boots WHERE boot_epoch = ?1",
            rusqlite::params![epoch.to_be_bytes().as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()
}

fn sql(database: &std::path::Path, statement: &str) {
    rusqlite::Connection::open(database)
        .expect("the store opens")
        .execute_batch(statement)
        .expect("the statement runs");
}

/// A share nobody has redeemed, with the invitation that carries it.
fn a_share(
    root: GrantId,
    id: u32,
    invitation: u8,
    redeemer: DeviceId,
    now: u64,
) -> (GrantRecord, kr_protocol::sharing::InvitationPreview) {
    let mut carried = delegated(id, root);
    carried.grant.recipient_device_id = redeemer;
    carried.activated_at_ms = None;
    let preview = kr_protocol::sharing::InvitationPreview {
        invitation_id: kr_protocol::ids::InvitationId::new(Uuid::from_bytes([invitation; 16])),
        session_id: session_id(0xa0),
        environment_id: environment_id(0xe0),
        role: kr_protocol::sharing::SessionRole::Viewer,
        actions: carried.grant.actions.clone(),
        history: no_history(),
        expires_at_ms: TimestampMs::new(now + DAY_MS),
        live_screen: Nullable::null(),
        named_questions: Vec::new(),
        named_approvals: Vec::new(),
        notices: CanonicalSet::from_iter([]),
        historical_attachment_keys: false,
        single_use: true,
    };
    (carried, preview)
}

/// A store with a root grant in it, and the root's identity.
fn a_store_with_a_root() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    GrantDirectory,
    GrantId,
) {
    let temp = tempfile::tempdir().expect("a directory on the internal disk");
    let database = temp.path().join("grants.db");
    let directory = GrantDirectory::open(&database).expect("the grant store");
    let root = grant(
        1,
        None,
        &[ActionRight::SessionView, ActionRight::TerminalInput],
        GrantExpiry::Never,
    );
    directory
        .issue(&record(root.clone()), || Ok(()))
        .expect("root");
    (temp, database, directory, root.grant_id)
}

/// KR-REQ-23.45: a share takes the point of its issue, with the grant's own moment, in the
/// transaction that writes the proposal; its redemption leaves that point; a share that has none
/// takes the redemption's.
#[test]
fn a_share_takes_the_point_of_its_issue_and_a_redemption_leaves_it() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(1_000);
    let boot = boot_in(&clock, 7);
    let now = kr_ipc::now_ms().get();
    let redeemer = device_id(0x31);

    let (first, first_preview) = a_share(root, 2_000_000, 0x91, redeemer, now);
    directory
        .issue_shared(
            &first,
            &first_preview,
            device_id(0xf0),
            now,
            &boot,
            None,
            || Ok(()),
        )
        .expect("issued");
    assert_eq!(
        start_of(&database, first.grant.grant_id),
        Some((first.issued_at_ms, 7, 1_000)),
        "the issue's own moment and the counter read at it"
    );
    clock.set(2_000);
    directory
        .redeem(
            first_preview.invitation_id,
            redeemer,
            now,
            &boot,
            &reached(),
            || Ok(()),
            None,
        )
        .expect("redeemed");
    assert_eq!(
        start_of(&database, first.grant.grant_id),
        Some((first.issued_at_ms, 7, 1_000)),
        "the first point of a grant stands"
    );
    assert_eq!(
        boot_row(&database, 7),
        Some((2_000, 0)),
        "the redemption raised the high"
    );

    // A share an earlier release wrote has no point: its redemption's is the first.
    let (second, second_preview) = a_share(root, 2_000_001, 0x92, redeemer, now);
    directory
        .issue_shared(
            &second,
            &second_preview,
            device_id(0xf0),
            now,
            &boot,
            None,
            || Ok(()),
        )
        .expect("issued");
    sql(&database, "DELETE FROM grant_starts");
    clock.set(4_000);
    directory
        .redeem(
            second_preview.invitation_id,
            redeemer,
            now,
            &boot,
            &reached(),
            || Ok(()),
            None,
        )
        .expect("redeemed");
    assert_eq!(
        start_of(&database, second.grant.grant_id),
        Some((now, 7, 4_000)),
        "a grant with none takes the redemption's"
    );
}

/// KR-REQ-23.45: a point is written with its grant or not at all. A fault at the
/// point's write leaves neither the grant nor the point, and the reading that raised the boot's
/// high is rolled back with them.
#[test]
fn a_point_that_cannot_be_written_leaves_neither_the_grant_nor_the_point_nor_a_raised_high() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(1_000);
    let boot = boot_in(&clock, 7);
    let now = kr_ipc::now_ms().get();
    sql(
        &database,
        "CREATE TRIGGER a_fault BEFORE INSERT ON grant_starts
         BEGIN SELECT RAISE(ABORT, 'a fault at the point'); END;",
    );
    let (share, preview) = a_share(root, 2_000_000, 0x91, device_id(0x31), now);
    let refused =
        directory.issue_shared(&share, &preview, device_id(0xf0), now, &boot, None, || {
            Ok(())
        });
    assert!(refused.is_err(), "the issue fails with its point");
    assert!(
        directory
            .record(share.grant.grant_id)
            .expect("readable")
            .is_none(),
        "the grant was rolled back"
    );
    assert_eq!(start_of(&database, share.grant.grant_id), None);
    assert_eq!(
        boot_row(&database, 7),
        None,
        "the observation was rolled back too"
    );
}

/// KR-REQ-23.45: a transfer gives its replacement the point of the transfer.
#[test]
fn a_transfer_takes_the_point_of_its_replacement() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(5_000);
    let boot = boot_in(&clock, 7);
    let now = kr_ipc::now_ms().get();
    let replacement = record(Grant {
        grant_id: grant_id(9),
        ..grant(9, None, &[ActionRight::SessionView], GrantExpiry::Never)
    });
    directory
        .transfer(root, &replacement, now, &boot, &reached(), |_| Ok(()), None)
        .expect("transferred");
    assert_eq!(
        start_of(&database, replacement.grant.grant_id),
        Some((now, 7, 5_000))
    );
}

/// KR-REQ-23.45: in a boot the host can no longer tell from another no point is
/// written. The grant commits without one, the regular pass and the next-start pass write nothing,
/// and a second grant written later in the same boot has none either.
#[test]
fn no_point_is_written_in_a_boot_the_host_can_no_longer_tell_apart() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(50_000);
    let boot = boot_in(&clock, 7);
    let now = kr_ipc::now_ms().get();
    directory.observe_boot(&boot).expect("the boot is recorded");
    // The counter goes back inside the boot: the next point finds that.
    clock.set(1_000);
    let (first, first_preview) = a_share(root, 2_000_000, 0x91, device_id(0x31), now);
    directory
        .issue_shared(
            &first,
            &first_preview,
            device_id(0xf0),
            now,
            &boot,
            None,
            || Ok(()),
        )
        .expect("the grant commits without a point");
    assert!(
        directory
            .record(first.grant.grant_id)
            .expect("readable")
            .is_some()
    );
    assert_eq!(start_of(&database, first.grant.grant_id), None);
    assert_eq!(
        boot_row(&database, 7),
        Some((50_000, 1)),
        "the spoil is stored"
    );
    // Later in the same boot, the counter is above its high again; the boot stays spoiled.
    clock.set(90_000);
    let (second, second_preview) = a_share(root, 2_000_001, 0x92, device_id(0x31), now);
    directory
        .issue_shared(
            &second,
            &second_preview,
            device_id(0xf0),
            now,
            &boot,
            None,
            || Ok(()),
        )
        .expect("issued");
    assert_eq!(start_of(&database, second.grant.grant_id), None);
    directory.observe_boot(&boot).expect("the regular pass");
    let seen = directory
        .start_points_at_start(&boot, now, &reached())
        .expect("the next-start pass");
    assert_eq!(
        seen.state,
        kr_controller::attention::order::BootState::Spoiled
    );
    assert_eq!(start_of(&database, first.grant.grant_id), None);
    assert_eq!(start_of(&database, second.grant.grant_id), None);
}

/// KR-REQ-23.45: rows as an earlier release wrote them have no point. The pass at a start
/// gives each active grant the start's reading, with the wall moment `max(settled, the grant's own
/// bound)`, so a bound above the settled reading is not left later than its own start; a proposal
/// gets none; a grant that has a point keeps it; and a second pass changes nothing.
#[test]
fn the_pass_at_a_start_gives_each_active_grant_without_a_point_the_start() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(9_000);
    let boot = boot_in(&clock, 7);
    let held = Grant {
        grant_id: grant_id(0x41),
        ..grant(
            0x41,
            Some(root),
            &[ActionRight::SessionView],
            GrantExpiry::Never,
        )
    };
    let mut later = Grant {
        grant_id: grant_id(0x42),
        ..grant(0x42, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    later.history.lower_bound_ms = Nullable::some(TimestampMs::new(7_000_000));
    let proposed = Grant {
        grant_id: grant_id(0x43),
        ..grant(
            0x43,
            Some(root),
            &[ActionRight::SessionView],
            GrantExpiry::Never,
        )
    };
    for carried in [&held, &later] {
        directory
            .issue(&record((*carried).clone()), || Ok(()))
            .expect("an active grant an earlier release wrote");
    }
    // A share with no history cursor that was redeemed after the settled reading.
    let redeemed_later = Grant {
        grant_id: grant_id(0x44),
        ..grant(0x44, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    directory
        .issue(
            &GrantRecord {
                activated_at_ms: Some(8_000_000),
                ..record(redeemed_later.clone())
            },
            || Ok(()),
        )
        .expect("a share redeemed late");
    directory
        .issue(&proposal(proposed.clone()), || Ok(()))
        .expect("a proposal");
    // `held` already has a point from an earlier start.
    sql(
        &database,
        &format!(
            "INSERT INTO grant_starts (grant_id, wall_ms, boot_epoch, boot_ms)
             VALUES (x'{}', 11, x'0000000000000003', 12)",
            "41".repeat(16)
        ),
    );
    let observed = directory
        .start_points_at_start(&boot, 5_000_000, &reached())
        .expect("the pass");
    assert_eq!(observed.reading, 9_000);
    assert_eq!(
        start_of(&database, held.grant_id),
        Some((11, 3, 12)),
        "a point that was there stands"
    );
    assert_eq!(
        start_of(&database, later.grant_id),
        Some((7_000_000, 7, 9_000)),
        "a bound above the settled reading is the point's own moment, not later than it"
    );
    assert_eq!(
        start_of(&database, root),
        Some((5_000_000, 7, 9_000)),
        "a share with no history bound reaches from its redemption, at 1,000, which is below the \
         settled reading, so it takes the settled reading"
    );
    assert_eq!(
        start_of(&database, redeemed_later.grant_id),
        Some((8_000_000, 7, 9_000)),
        "a share redeemed after the settled reading starts at its redemption, not before it"
    );
    assert_eq!(
        start_of(&database, proposed.grant_id),
        None,
        "a proposal has none"
    );
    clock.set(9_500);
    directory
        .start_points_at_start(&boot, 6_000_000, &reached())
        .expect("a second pass");
    assert_eq!(
        start_of(&database, root),
        Some((5_000_000, 7, 9_000)),
        "the first point stands"
    );
}

/// KR-REQ-23.45: the first start in a boot the host can tell apart re-points every
/// grant whose point is in a boot it can no longer tell apart, and keeps the points of known boots.
#[test]
fn the_first_start_in_a_known_boot_replaces_the_points_of_a_spoiled_boot() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(100);
    let now = kr_ipc::now_ms().get();
    // Three boots recorded in order: 4, 7 and the current 9. Boot 7 is found spoiled.
    directory.observe_boot(&boot_in(&clock, 4)).expect("boot 4");
    directory.observe_boot(&boot_in(&clock, 7)).expect("boot 7");
    sql(
        &database,
        "UPDATE boots SET spoiled = 1 WHERE boot_epoch = x'0000000000000007'",
    );
    let spoiled_point = grant_id(0x51);
    let known_point = grant_id(0x52);
    for (carried, epoch) in [(spoiled_point, 7_u64), (known_point, 4)] {
        directory
            .issue(
                &record(Grant {
                    grant_id: carried,
                    ..grant(
                        0x51,
                        Some(root),
                        &[ActionRight::SessionView],
                        GrantExpiry::Never,
                    )
                }),
                || Ok(()),
            )
            .expect("an active grant");
        sql(
            &database,
            &format!(
                "INSERT INTO grant_starts (grant_id, wall_ms, boot_epoch, boot_ms)
                 VALUES (x'{}', 21, x'{epoch:016x}', 22)",
                format!("{:02x}", carried.get().as_bytes()[0]).repeat(16)
            ),
        );
    }
    clock.set(300);
    let observed = directory
        .start_points_at_start(&boot_in(&clock, 9), now, &reached())
        .expect("the pass");
    assert_eq!(
        observed.state,
        kr_controller::attention::order::BootState::Known(3)
    );
    assert_eq!(
        start_of(&database, spoiled_point),
        Some((now, 9, 300)),
        "a point of a spoiled boot is replaced by the start's"
    );
    assert_eq!(
        start_of(&database, known_point),
        Some((21, 4, 22)),
        "a point of a known boot stands"
    );
}

/// KR-REQ-23.45: a pass that fails writes and deletes nothing, and the grants that had no
/// point have none still; the next pass completes.
#[test]
fn a_pass_that_fails_writes_and_deletes_nothing_and_the_next_pass_completes() {
    let (_temp, database, directory, _root) = a_store_with_a_root();
    let clock = SetClock::at(100);
    let boot = boot_in(&clock, 7);
    sql(
        &database,
        "CREATE TRIGGER a_fault BEFORE INSERT ON grant_starts
         BEGIN SELECT RAISE(ABORT, 'a fault at the point'); END;",
    );
    assert!(
        directory
            .start_points_at_start(&boot, 1_000, &reached())
            .is_err()
    );
    assert_eq!(
        start_of(&database, grant_id(1)),
        None,
        "no point was written"
    );
    assert_eq!(boot_row(&database, 7), None, "and the reading was not kept");
    sql(&database, "DROP TRIGGER a_fault");
    directory
        .start_points_at_start(&boot, 1_000, &reached())
        .expect("the next pass completes");
    assert_eq!(start_of(&database, grant_id(1)), Some((1_000, 7, 100)));
}

/// A device row of the table the pass at a start reads, with the columns it reads and no more: the
/// device's grant, with a history cursor or none, the moment its pairing was committed and the
/// moment it was revoked.
fn a_device_row(
    database: &std::path::Path,
    byte: u8,
    paired_at_ms: i64,
    cursor_ms: Option<u64>,
    revoked_at_ms: Option<i64>,
) -> GrantId {
    let mut paired = Grant {
        grant_id: grant_id(byte),
        ..grant(byte, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    if let Some(cursor) = cursor_ms {
        paired.history.lower_bound_ms = Nullable::some(TimestampMs::new(cursor));
    }
    let connection = rusqlite::Connection::open(database).expect("the store opens");
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS network_devices (
                 grant_id BLOB PRIMARY KEY NOT NULL,
                 grant BLOB NOT NULL,
                 paired_at_ms INTEGER NOT NULL,
                 revoked_at_ms INTEGER
             );",
        )
        .expect("the device table");
    connection
        .execute(
            "INSERT INTO network_devices (grant_id, grant, paired_at_ms, revoked_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                paired.grant_id.get().as_bytes().as_slice(),
                kr_cbor::to_canonical_vec(&paired).expect("the grant encodes"),
                paired_at_ms,
                revoked_at_ms,
            ],
        )
        .expect("a device row");
    paired.grant_id
}

/// KR-REQ-23.45: a device whose grant has no history cursor reaches from the moment its
/// pairing was committed, as every reader of the device decides, so the pass at a start never
/// gives it a point below that moment, even when the settled reading is below it. A cursor the
/// device's grant holds is the bound as it stands.
#[test]
fn the_pass_at_a_start_does_not_place_a_device_before_its_own_pairing() {
    let (_temp, database, directory, _root) = a_store_with_a_root();
    let clock = SetClock::at(9_000);
    let boot = boot_in(&clock, 7);
    let paired_later = a_device_row(&database, 0x61, 7_000_000, None, None);
    let paired_earlier = a_device_row(&database, 0x62, 3_000_000, None, None);
    let with_a_cursor = a_device_row(&database, 0x63, 7_000_000, Some(6_000_000), None);
    directory
        .start_points_at_start(&boot, 5_000_000, &reached())
        .expect("the pass");
    assert_eq!(
        start_of(&database, paired_later),
        Some((7_000_000, 7, 9_000)),
        "a pairing later than the settled reading is the point's own moment, not later than it"
    );
    assert_eq!(
        start_of(&database, paired_earlier),
        Some((5_000_000, 7, 9_000)),
        "a pairing before the settled reading takes the settled reading"
    );
    assert_eq!(
        start_of(&database, with_a_cursor),
        Some((6_000_000, 7, 9_000)),
        "a history cursor is the bound, whatever the pairing moment"
    );
}

/// KR-REQ-23.45: the pass at a start gives a revoked grant no point, a share or a device,
/// and gives the grants that stand theirs.
#[test]
fn the_pass_at_a_start_gives_a_revoked_grant_no_point() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(9_000);
    let boot = boot_in(&clock, 7);
    let revoked_share = Grant {
        grant_id: grant_id(0x45),
        ..grant(0x45, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    directory
        .issue(&record(revoked_share.clone()), || Ok(()))
        .expect("a share");
    sql(
        &database,
        &format!(
            "UPDATE grants SET revoked_at_ms = 2000 WHERE grant_id = x'{}'",
            "45".repeat(16)
        ),
    );
    let revoked_device = a_device_row(&database, 0x64, 1_000, None, Some(2_000));
    let live_device = a_device_row(&database, 0x65, 1_000, None, None);
    directory
        .start_points_at_start(&boot, 5_000_000, &reached())
        .expect("the pass");
    assert_eq!(start_of(&database, revoked_share.grant_id), None);
    assert_eq!(start_of(&database, revoked_device), None);
    assert!(
        start_of(&database, root).is_some() && start_of(&database, live_device).is_some(),
        "the grants that stand have theirs"
    );
}

/// KR-REQ-23.45: a pass that fails after it deleted the points of a spoiled boot
/// puts them back with everything else, because the delete and the inserts are one transaction;
/// the next pass replaces them.
#[test]
fn a_pass_that_fails_after_it_deleted_the_points_of_a_spoiled_boot_keeps_them() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(100);
    directory.observe_boot(&boot_in(&clock, 4)).expect("boot 4");
    directory.observe_boot(&boot_in(&clock, 7)).expect("boot 7");
    sql(
        &database,
        "UPDATE boots SET spoiled = 1 WHERE boot_epoch = x'0000000000000007'",
    );
    sql(
        &database,
        &format!(
            "INSERT INTO grant_starts (grant_id, wall_ms, boot_epoch, boot_ms)
             VALUES (x'{}', 21, x'0000000000000007', 22)",
            "01".repeat(16)
        ),
    );
    let without = Grant {
        grant_id: grant_id(0x52),
        ..grant(0x52, None, &[ActionRight::SessionView], GrantExpiry::Never)
    };
    directory
        .issue(&record(without.clone()), || Ok(()))
        .expect("a grant with no point");
    sql(
        &database,
        "CREATE TRIGGER a_fault BEFORE INSERT ON grant_starts
         BEGIN SELECT RAISE(ABORT, 'a fault at the point'); END;",
    );
    clock.set(300);
    let boot = boot_in(&clock, 9);
    assert!(
        directory
            .start_points_at_start(&boot, 1_000_000, &reached())
            .is_err()
    );
    assert_eq!(
        start_of(&database, root),
        Some((21, 7, 22)),
        "the delete was rolled back with the failed insert"
    );
    assert_eq!(start_of(&database, without.grant_id), None);
    assert_eq!(boot_row(&database, 9), None, "and so was the observation");
    sql(&database, "DROP TRIGGER a_fault");
    directory
        .start_points_at_start(&boot, 1_000_000, &reached())
        .expect("the next pass completes");
    assert_eq!(
        start_of(&database, root),
        Some((1_000_000, 9, 300)),
        "the next pass replaces the point of the spoiled boot"
    );
}

/// KR-REQ-23.45: a redemption's point is written with the redemption or not at all.
/// A fault at the point's write leaves the grant a proposal, and the high is as it was.
#[test]
fn a_redemption_whose_point_cannot_be_written_leaves_the_share_a_proposal() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(1_000);
    let boot = boot_in(&clock, 7);
    let now = kr_ipc::now_ms().get();
    let redeemer = device_id(0x31);
    let (share, preview) = a_share(root, 2_000_000, 0x91, redeemer, now);
    directory
        .issue_shared(&share, &preview, device_id(0xf0), now, &boot, None, || {
            Ok(())
        })
        .expect("issued");
    // A share an earlier release wrote has no point, so the redemption writes the first.
    sql(&database, "DELETE FROM grant_starts");
    sql(
        &database,
        "CREATE TRIGGER a_fault BEFORE INSERT ON grant_starts
         BEGIN SELECT RAISE(ABORT, 'a fault at the point'); END;",
    );
    clock.set(4_000);
    let refused = directory.redeem(
        preview.invitation_id,
        redeemer,
        now,
        &boot,
        &reached(),
        || Ok(()),
        None,
    );
    assert!(refused.is_err(), "the redemption fails with its point");
    let stored = directory
        .record(share.grant.grant_id)
        .expect("readable")
        .expect("the proposal is still there");
    assert_eq!(
        stored.activated_at_ms, None,
        "the activation was rolled back"
    );
    assert_eq!(start_of(&database, share.grant.grant_id), None);
    assert_eq!(
        boot_row(&database, 7),
        Some((1_000, 0)),
        "the reading of the failed redemption was rolled back with it"
    );
}

/// KR-REQ-23.45: a transfer's point is written with the replacement or not at all.
/// A fault at the point's write leaves the grant it would have replaced standing, and no replacement.
#[test]
fn a_transfer_whose_point_cannot_be_written_replaces_nothing() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(5_000);
    let boot = boot_in(&clock, 7);
    let now = kr_ipc::now_ms().get();
    let replacement = record(Grant {
        grant_id: grant_id(9),
        ..grant(9, None, &[ActionRight::SessionView], GrantExpiry::Never)
    });
    sql(
        &database,
        "CREATE TRIGGER a_fault BEFORE INSERT ON grant_starts
         BEGIN SELECT RAISE(ABORT, 'a fault at the point'); END;",
    );
    let refused = directory.transfer(root, &replacement, now, &boot, &reached(), |_| Ok(()), None);
    assert!(refused.is_err(), "the transfer fails with its point");
    assert!(
        directory
            .record(replacement.grant.grant_id)
            .expect("readable")
            .is_none(),
        "no replacement was written"
    );
    assert_eq!(
        directory
            .record(root)
            .expect("readable")
            .expect("the grant is still there")
            .revoked_at_ms,
        None,
        "the grant it would have replaced was not revoked"
    );
    assert_eq!(
        boot_row(&database, 7),
        None,
        "the observation was rolled back too"
    );
}

/// KR-REQ-23.45: a daemon whose configuration does not put it on the network has no
/// regular pass: the pass is a turn of the task that the network's registration starts, and there
/// is no registration. Its start is recorded once, and nothing records its boot again until the
/// next point or the next start.
#[tokio::test]
async fn a_daemon_that_is_off_the_network_has_no_regular_pass() {
    let (temp, controller) = daemon().await;
    assert!(
        controller.network_guard().is_none(),
        "no registration, so no task to turn: the regular pass lives and ends with the guard"
    );
    let database = temp.environment().registry_database();
    let rows: i64 = rusqlite::Connection::open(&database)
        .expect("the registry opens")
        .query_row("SELECT COUNT(*) FROM boots", [], |row| row.get(0))
        .expect("a count");
    assert_eq!(rows, 1, "the start recorded its boot");
}

/// KR-REQ-23.45: the counter is read after a site's refusal checks, as the last statement
/// before the point's write, so a refused issue reads it never and leaves the boot's row alone.
#[test]
fn a_refused_issue_reads_no_counter_and_leaves_the_boot_alone() {
    let (_temp, database, directory, root) = a_store_with_a_root();
    let clock = SetClock::at(1_000);
    let boot = boot_in(&clock, 7);
    let now = kr_ipc::now_ms().get();
    let (share, preview) = a_share(root, 2_000_000, 0x91, device_id(0x31), now);
    let refused =
        directory.issue_shared(&share, &preview, device_id(0xf0), now, &boot, None, || {
            Err(kr_controller::error::ControllerError::InvalidArgument(
                "refused".to_owned(),
            ))
        });
    assert!(refused.is_err(), "the issue is refused");
    assert_eq!(
        clock.reads(),
        0,
        "the counter was read before the refusal check"
    );
    assert_eq!(boot_row(&database, 7), None);
}
