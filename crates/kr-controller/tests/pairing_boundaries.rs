//! The edges of the served pairing methods: what an approval covers, when the authority behind it
//! is checked, what a repeated mutation is owed, and what a candidate is told.

#![cfg(unix)]

mod net_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kr_client::error::ClientError;
use kr_controller::error::ControllerError;
use kr_controller::service::net::invitations::Admission;
use kr_controller::service::net::owner::Caller;
use kr_controller::service::net::pairing::AUTHENTICATION_FAILED;
use kr_controller::service::net::rendezvous::Life;
use kr_crypto::keys::DeviceKeys;
use kr_pairing::direct::redeem_proof;
use kr_protocol::confirmation::{
    ConfirmationSubject, OwnerConfirmationCompleteParams, OwnerConfirmationRequestParams,
    OwnerConfirmationRequestResult,
};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{ActionId, ActorId};
use kr_protocol::invitation::{
    InviteGrantKind, InviteMode, InviteModeKind, PairCancelParams, PairConfirmParams,
    PairInviteParams, PairInviteResult, default_rendezvous_origin,
};
use kr_protocol::method::Method;
use kr_protocol::pairing::{PairStatus, PairingConsumedReason, ProposedGrant, SensitiveAction};
use kr_protocol::preauth::{
    PairRedeemParams, PairRedeemResult, PairStatusParams, PairStatusResult,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Digest256, Nullable, SecretBytes32};
use kr_protocol::sharing::{DeviceRevokeParams, RevocationResult};
use kr_transport::handshake;
use net_support::pairing::{self as calls, HostPeer, Signer, direct_payload, host_addr};
use net_support::{Device, Host, connect, pair_with, proposal};

/// A mutation with a whole default lifetime left.
fn life() -> Life {
    Arc::new(|| std::time::Duration::from_secs(120))
}

fn keys() -> DeviceKeys {
    DeviceKeys::generate().expect("keys")
}

fn viewer() -> ProposedGrant {
    proposal(&[ActionRight::SessionView])
}

fn issue(mode: InviteModeKind, grant: &ProposedGrant) -> ConfirmationSubject {
    ConfirmationSubject::IssueInvitation {
        mode,
        rendezvous_origin: Nullable::null(),
        grant_kind: InviteGrantKind::SessionInvitation,
        proposed_grant: grant.clone(),
    }
}

fn direct(grant: &ProposedGrant) -> PairInviteParams {
    PairInviteParams {
        mode: InviteMode::Direct,
        grant_kind: InviteGrantKind::SessionInvitation,
        proposed_grant: grant.clone(),
    }
}

fn code<T: std::fmt::Debug>(outcome: Result<T, ProtocolError>) -> ErrorCode {
    match outcome {
        Ok(value) => panic!("refused, not {value:?}"),
        Err(error) => error.code,
    }
}

/// KR-REQ-10.05: an approval to issue an invitation names its mode and origin as well as its
/// grant. One given for a code invitation issues no direct invitation, and a direct invitation
/// names no origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approval_issues_exactly_the_mode_it_names() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let grant = viewer();

    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Code, &grant),
        &owner,
    )
    .await
    .expect("answered for a code invitation");
    assert_eq!(
        code(
            calls::mutate::<_, PairInviteResult>(
                environment,
                &mut client,
                Method::PairInvite,
                &direct(&grant)
            )
            .await
        ),
        ErrorCode::OwnerConfirmationRequired
    );
    // A direct invitation contacts no rendezvous service, so it names no origin.
    assert_eq!(
        code(
            calls::request(
                environment,
                &mut client,
                ConfirmationSubject::IssueInvitation {
                    mode: InviteModeKind::Direct,
                    rendezvous_origin: Nullable::some(default_rendezvous_origin()),
                    grant_kind: InviteGrantKind::SessionInvitation,
                    proposed_grant: grant.clone(),
                },
            )
            .await
        ),
        ErrorCode::InvalidArgument
    );
    // The approval for the direct invitation issues it.
    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &owner,
    )
    .await
    .expect("answered for a direct invitation");
    let _: PairInviteResult = calls::mutate(
        environment,
        &mut client,
        Method::PairInvite,
        &direct(&grant),
    )
    .await
    .expect("the direct invitation");
    host.stop().await;
}

/// KR-REQ-10.05, KR-REQ-10.06: the authority behind an answer is checked again when the answer is
/// spent. An owner device that answered and was then revoked authorises nothing; its answer stays
/// on record as answered and never consumed, and another owner device's answer still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_from_a_revoked_owner_device_authorises_nothing() {
    let first_keys = keys();
    let host = Host::start(&first_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let first = Signer::OwnerDevice(&first_keys);
    let first_record = host.owner.clone().expect("the first owner device");

    // A second owner device, paired under the first one's confirmations.
    let second_keys = keys();
    let second_device = Device::with_keys(second_keys.clone()).await;
    let owner_grant = kr_pairing::grants::personal_owner_grant();
    let invited = calls::invite_direct(
        environment,
        &mut client,
        InviteGrantKind::PersonalOwner,
        &owner_grant,
        &first,
    )
    .await
    .expect("an owner invitation");
    let (connection, _candidate, _value) =
        calls::redeem(&second_device.candidate(), &invited).await;
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &first)
        .await
        .expect("the second owner device");
    connection.close(0u32.into(), b"paired");

    // The first device answers, and is then revoked before its answer is spent.
    let grant = viewer();
    let answered = calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &first,
    )
    .await
    .expect("answered");
    let _: RevocationResult = calls::mutate(
        environment,
        &mut client,
        Method::DeviceRevoke,
        &DeviceRevokeParams {
            device_id: first_record.device_id,
        },
    )
    .await
    .expect("revoked");
    // A revocation withdraws every registration, the owner's own socket included, so the owner
    // reconnects before its next action.
    let mut client = host.client().await;
    assert_eq!(
        code(
            calls::mutate::<_, PairInviteResult>(
                environment,
                &mut client,
                Method::PairInvite,
                &direct(&grant)
            )
            .await
        ),
        ErrorCode::OwnerConfirmationRequired
    );
    let acceptance = host
        .network()
        .pairing()
        .rows()
        .acceptance(answered.confirmation_id)
        .expect("readable")
        .expect("the acceptance record");
    assert!(acceptance.consumed_at_ms.is_none(), "never consumed");

    // The remaining owner device's answer works.
    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &Signer::OwnerDevice(&second_keys),
    )
    .await
    .expect("answered by the remaining owner");
    let _: PairInviteResult = calls::mutate(
        environment,
        &mut client,
        Method::PairInvite,
        &direct(&grant),
    )
    .await
    .expect("issued");
    host.stop().await;
}

/// KR-REQ-10.05: a mutation's admission is asked again immediately before its transition. One
/// whose registration or deadline lapsed while it waited for a thread and for the invitation's
/// lock spends nothing and issues nothing; the answer it would have spent is still there for the
/// next admitted attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mutation_whose_admission_lapses_while_it_waits_changes_nothing() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let grant = viewer();
    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &Signer::OwnerDevice(&owner_keys),
    )
    .await
    .expect("answered");

    let pairing = host.network().pairing();
    let lapsed: Admission = Arc::new(|| {
        Err(ControllerError::WindowExpired {
            detail: "the deadline passed while this waited".to_owned(),
        })
    });
    let refused = pairing.invite(
        &Caller::local(ActorId::new("local:test").expect("a principal")),
        &direct(&grant),
        (
            ActionId::new(kr_ipc::new_uuid()),
            Digest256::from_bytes([1; 32]),
        ),
        host.network().network_config().expect("a configuration"),
        &lapsed,
        &life(),
    );
    assert!(
        matches!(refused, Err(ControllerError::WindowExpired { .. })),
        "{refused:?}"
    );
    let pending = calls::pending(&mut client).await.expect("readable");
    assert!(
        pending.pending.iter().any(|pending| pending.answered),
        "the answer is still waiting to be spent"
    );
    let _: PairInviteResult = calls::mutate(
        environment,
        &mut client,
        Method::PairInvite,
        &direct(&grant),
    )
    .await
    .expect("the next admitted attempt issues it");
    host.stop().await;
}

/// KR-REQ-10.05: the admission is asked once more inside the transaction that writes the effect,
/// after every wait before it: the owner's confirmation, the invitation's lock and the database. A
/// mutation whose admission lapses after its answer was taken writes nothing, neither the
/// invitation nor the answer's consumption. The answer it took goes with it, so the owner confirms
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_admission_that_lapses_inside_the_write_writes_nothing() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let grant = viewer();
    let answered = calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &owner,
    )
    .await
    .expect("answered");

    // Admitted when the invitation's lock is taken, lapsed by the time the database is.
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let lapsing: Admission = Arc::new(move || {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(())
        } else {
            Err(ControllerError::WindowExpired {
                detail: "the deadline passed while this waited for the database".to_owned(),
            })
        }
    });
    let pairing = host.network().pairing();
    let actor = ActorId::new("local:test").expect("a principal");
    let action = ActionId::new(kr_ipc::new_uuid());
    let refused = pairing.invite(
        &Caller::local(actor.clone()),
        &direct(&grant),
        (action, Digest256::from_bytes([2; 32])),
        host.network().network_config().expect("a configuration"),
        &lapsing,
        &life(),
    );
    assert!(
        matches!(refused, Err(ControllerError::WindowExpired { .. })),
        "{refused:?}"
    );
    assert!(
        asked.load(Ordering::SeqCst) >= 2,
        "asked again inside the write"
    );
    assert!(
        pairing
            .rows()
            .action(&actor, action)
            .expect("readable")
            .is_none(),
        "no invitation was written, and no record of the action"
    );
    let acceptance = pairing
        .rows()
        .acceptance(answered.confirmation_id)
        .expect("readable")
        .expect("the acceptance record");
    assert!(
        acceptance.consumed_at_ms.is_none(),
        "nothing consumed it on record"
    );

    assert_eq!(
        code(
            calls::mutate::<_, PairInviteResult>(
                environment,
                &mut client,
                Method::PairInvite,
                &direct(&grant)
            )
            .await
        ),
        ErrorCode::OwnerConfirmationRequired
    );
    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &owner,
    )
    .await
    .expect("answered again");
    let _: PairInviteResult = calls::mutate(
        environment,
        &mut client,
        Method::PairInvite,
        &direct(&grant),
    )
    .await
    .expect("issued under the new answer");
    host.stop().await;
}

/// KR-REQ-10.06: a proof is accepted once, for the caller that completed it and exactly as it was
/// accepted. The same caller completing it again under a new action, while its challenge is
/// outstanding, is answered with the acceptance as it stands, and not for a proof with its
/// signature altered. Another paired device submitting that proof gets no success, whatever it
/// changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proof_is_accepted_once_and_only_as_it_was_accepted() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let challenge = calls::request(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &viewer()),
    )
    .await
    .expect("a challenge");
    let (proof, presented) = calls::sign(&challenge.request, &Signer::OwnerDevice(&owner_keys));
    let first = calls::complete(environment, &mut client, proof.clone(), presented)
        .await
        .expect("answered");

    // The same caller, on a new action, is answered with the acceptance as it stands.
    let again = calls::complete(environment, &mut client, proof.clone(), presented)
        .await
        .expect("its own answer again");
    assert_eq!(again, first);
    let mut altered = proof.clone();
    let mut signature = *altered.signature.as_bytes();
    signature[0] ^= 0x01;
    altered.signature = kr_protocol::scalars::Signature64::from_bytes(signature);
    assert!(
        calls::complete(environment, &mut client, altered.clone(), presented)
            .await
            .is_err(),
        "an altered proof is a new completion, and it fails"
    );

    // Another paired device submits the accepted proof, and then the altered one.
    let device = Device::create().await;
    let record = pair_with(&host, &device, &owner_keys, viewer()).await;
    let session = connect(&host, &device, &record).await;
    for submitted in [proof, altered] {
        let refused = session
            .mutate(
                Method::OwnerConfirmationComplete,
                ActionTarget::environment(environment),
                None,
                &kr_protocol::envelope::ParamsValue::empty(),
                &OwnerConfirmationCompleteParams {
                    proof: submitted,
                    bootstrap_signer: Nullable::null(),
                },
                kr_protocol::scalars::DurationMs::new(120_000),
            )
            .await;
        assert!(
            refused.is_err(),
            "another device is not answered: {refused:?}"
        );
    }
    host.stop().await;
}

/// KR-REQ-10.19: a candidate is told how its invitation ended after the host has moved on to the
/// next one. A denied candidate asks after a new invitation replaced the one it redeemed, and is
/// told it was denied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_denied_candidate_is_told_so_after_the_next_invitation() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let denied = calls::invite_direct(
        environment,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &viewer(),
        &owner,
    )
    .await
    .expect("an invitation");
    let device = Device::create().await;
    let (connection, mut candidate, _value) = calls::redeem(&device.candidate(), &denied).await;
    calls::cancel(environment, &mut client, denied.invitation_id, true)
        .await
        .expect("denied");
    let next = calls::invite_direct(
        environment,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &viewer(),
        &owner,
    )
    .await
    .expect("the next invitation");
    assert_ne!(next.invitation_id, denied.invitation_id);

    let status: PairStatusResult = candidate
        .call(
            Method::PairStatus,
            &PairStatusParams {
                invitation_id: denied.invitation_id,
            },
        )
        .await
        .expect("the candidate is answered");
    assert_eq!(
        status.status,
        PairStatus::Consumed {
            reason: PairingConsumedReason::Denied
        }
    );
    assert!(status.owner.0.is_none(), "a candidate sees no owner view");
    connection.close(0u32.into(), b"ended");
    host.stop().await;
}

/// A repeated `pair.invite` is owed its own answer. The original envelope, sent again over a new
/// connection whose window is not the one it quotes, gets the same invitation; the same action with
/// another payload is `ID_CONFLICT`; after a restart the repeat is told the invitation it issued is
/// no longer open, and nothing new is issued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_invitation_is_answered_across_connections_and_a_restart() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let grant = viewer();
    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &Signer::OwnerDevice(&owner_keys),
    )
    .await
    .expect("answered");
    let action = ActionId::new(kr_ipc::new_uuid());
    let original = client
        .compose(
            Method::PairInvite,
            action,
            ActionTarget::environment(environment),
            &direct(&grant),
        )
        .await
        .expect("an envelope");
    let first: PairInviteResult = client
        .repeat(&original)
        .await
        .expect("the daemon answers")
        .expect("an invitation")
        .to_typed()
        .expect("decodes");

    let mut other = host.client().await;
    let again: PairInviteResult = other
        .repeat(&original)
        .await
        .expect("the daemon answers")
        .expect("the same invitation")
        .to_typed()
        .expect("decodes");
    assert_eq!(again, first);
    let conflicting = other
        .compose(
            Method::PairInvite,
            action,
            ActionTarget::environment(environment),
            &direct(&proposal(&[
                ActionRight::SessionView,
                ActionRight::TerminalInput,
            ])),
        )
        .await
        .expect("an envelope");
    let refused = other
        .repeat(&conflicting)
        .await
        .expect("the daemon answers");
    assert_eq!(code(refused), ErrorCode::IdConflict);

    drop(client);
    drop(other);
    let host = host.restart().await;
    let mut after = host.client().await;
    let refused = after.repeat(&original).await.expect("the daemon answers");
    let error = refused.expect_err("the invitation is no longer open");
    assert_eq!(error.code, ErrorCode::PairingRejected);
    assert!(
        error.message.contains("no longer open"),
        "{}",
        error.message
    );
    host.stop().await;
}

/// KR-REQ-09.09: a repeated `pair.invite` whose record cannot be read is told that what became of
/// the action is not known. The registry holds the record of every pairing action it answered, so
/// a record it cannot read is not one that is absent: the invitation may have been issued, and a
/// transient word would say that nothing took effect. Once the record can be read the repeat is
/// answered from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_invitation_whose_record_cannot_be_read_is_told_the_outcome_is_unknown() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let grant = viewer();
    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &Signer::OwnerDevice(&owner_keys),
    )
    .await
    .expect("answered");
    let original = client
        .compose(
            Method::PairInvite,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(environment),
            &direct(&grant),
        )
        .await
        .expect("an envelope");
    let first: PairInviteResult = client
        .repeat(&original)
        .await
        .expect("the daemon answers")
        .expect("an invitation")
        .to_typed()
        .expect("decodes");

    // The table that holds the record of every pairing action is moved aside, as a registry that
    // fails to read it would leave it.
    let registry =
        rusqlite::Connection::open(host.registry_database()).expect("opens the registry");
    registry
        .busy_timeout(std::time::Duration::from_secs(10))
        .expect("waits for the daemon's own writes");
    registry
        .execute_batch("ALTER TABLE pairing_actions RENAME TO pairing_actions_aside;")
        .expect("the record cannot be read");
    let mut other = host.client().await;
    let told = other.repeat(&original).await.expect("the daemon answers");
    registry
        .execute_batch("ALTER TABLE pairing_actions_aside RENAME TO pairing_actions;")
        .expect("the record can be read again");
    assert_eq!(code(told), ErrorCode::OutcomeUnknown);

    let again: PairInviteResult = other
        .repeat(&original)
        .await
        .expect("the daemon answers")
        .expect("the repeat is answered once the record can be read")
        .to_typed()
        .expect("decodes");
    assert_eq!(again, first);
    host.stop().await;
}

/// A repeated `owner.confirmation.request` gets the challenge its action was given, before and
/// after that challenge is spent, and the same action with another subject is `ID_CONFLICT`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_confirmation_request_gets_its_own_challenge() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let grant = viewer();
    let action = ActionId::new(kr_ipc::new_uuid());
    let original = client
        .compose(
            Method::OwnerConfirmationRequest,
            action,
            ActionTarget::environment(environment),
            &OwnerConfirmationRequestParams {
                subject: issue(InviteModeKind::Direct, &grant),
            },
        )
        .await
        .expect("an envelope");
    let asked = |outcome: Result<kr_protocol::envelope::ParamsValue, ProtocolError>| {
        outcome
            .expect("a challenge")
            .to_typed::<OwnerConfirmationRequestResult>()
            .expect("decodes")
    };
    let first = asked(client.repeat(&original).await.expect("the daemon answers"));
    let again = asked(client.repeat(&original).await.expect("the daemon answers"));
    assert_eq!(again.request, first.request);

    let other = client
        .compose(
            Method::OwnerConfirmationRequest,
            action,
            ActionTarget::environment(environment),
            &OwnerConfirmationRequestParams {
                subject: ConfirmationSubject::EstablishClock,
            },
        )
        .await
        .expect("an envelope");
    assert_eq!(
        code(client.repeat(&other).await.expect("the daemon answers")),
        ErrorCode::IdConflict
    );

    // Answered and spent, the action still gets its own challenge back, not a new one.
    let (proof, _) = calls::sign(&first.request, &Signer::OwnerDevice(&owner_keys));
    calls::complete(environment, &mut client, proof, None)
        .await
        .expect("answered");
    let _: PairInviteResult = calls::mutate(
        environment,
        &mut client,
        Method::PairInvite,
        &direct(&grant),
    )
    .await
    .expect("spent");
    let after = asked(client.repeat(&original).await.expect("the daemon answers"));
    assert_eq!(after.request, first.request);
    host.stop().await;
}

/// KR-REQ-10.19: a candidate is told how its invitation ended. A denial reads as denied and a
/// withdrawal as cancelled, on the candidate's own unpaired connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_candidate_learns_it_was_denied_or_withdrawn() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    for (deny, reason) in [
        (true, PairingConsumedReason::Denied),
        (false, PairingConsumedReason::Cancelled),
    ] {
        let invited = calls::invite_direct(
            environment,
            &mut client,
            InviteGrantKind::SessionInvitation,
            &viewer(),
            &owner,
        )
        .await
        .expect("an invitation");
        let device = Device::create().await;
        let (connection, mut candidate, _value) =
            calls::redeem(&device.candidate(), &invited).await;
        calls::cancel(environment, &mut client, invited.invitation_id, deny)
            .await
            .expect("ended");
        let status: PairStatusResult = candidate
            .call(
                Method::PairStatus,
                &PairStatusParams {
                    invitation_id: invited.invitation_id,
                },
            )
            .await
            .expect("the candidate is answered");
        assert_eq!(status.status, PairStatus::Consumed { reason });
        assert!(status.owner.0.is_none(), "a candidate sees no owner view");
        connection.close(0u32.into(), b"ended");
    }
    host.stop().await;
}

/// KR-REQ-10.33, KR-REQ-23.26: a device that paired can reconnect as the device it became and ask
/// about its own invitation, and it is told about that one and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_reads_its_own_pairing_and_nothing_else() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let device = Device::create().await;
    let record = pair_with(&host, &device, &owner_keys, viewer()).await;
    let session = connect(&host, &device, &record).await;
    let own: PairStatusResult = session
        .read(
            Method::PairStatus,
            &PairStatusParams {
                invitation_id: record.committed_invitation_id.expect("its invitation"),
            },
        )
        .await
        .expect("its own pairing");
    assert_eq!(
        own.status,
        PairStatus::Committed {
            device_id: record.device_id,
            grant_id: record.grant.grant_id,
        }
    );
    let others = host
        .owner
        .as_ref()
        .and_then(|owner| owner.committed_invitation_id)
        .expect("the owner's invitation");
    let refused = session
        .read::<_, PairStatusResult>(
            Method::PairStatus,
            &PairStatusParams {
                invitation_id: others,
            },
        )
        .await;
    assert!(
        matches!(refused, Err(ClientError::Host(ref error)) if error.code == ErrorCode::PermissionDenied),
        "{refused:?}"
    );
    host.stop().await;
}

/// KR-REQ-10.19: an authentication failure is ambiguous. A redemption proved with the wrong secret
/// is told the pairing could not be authenticated, in exactly those words, and nothing about which
/// value was wrong.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_authentication_failure_says_nothing_more() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let invited = calls::invite_direct(
        environment,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &viewer(),
        &Signer::OwnerDevice(&owner_keys),
    )
    .await
    .expect("an invitation");
    let device = Device::create().await;
    let candidate = device.candidate();
    let mut payload = direct_payload(&invited);
    let connection = calls::dial_until_connected(candidate.endpoint, host_addr(&payload)).await;
    let mut unpaired = handshake::connect_unpaired(&connection, candidate.identity)
        .await
        .expect("an unpaired connection");
    let challenge: PairRedeemResult = unpaired
        .call(
            Method::PairRedeem,
            &PairRedeemParams::Challenge {
                invitation_id: payload.invitation_id,
            },
        )
        .await
        .expect("a challenge");
    let PairRedeemResult::Challenge(challenge) = challenge else {
        panic!("the first step answers with a challenge");
    };
    // The wrong secret.
    payload.secret = SecretBytes32::from_bytes([9; 32]);
    let (proof, _transcript) = redeem_proof(
        &payload,
        &challenge,
        &candidate.keys.authorisation,
        &candidate.declared,
        &HostPeer(*challenge.endpoint_id.as_bytes()),
    )
    .expect("a proof over the wrong secret");
    let refused = unpaired
        .call::<_, PairRedeemResult>(
            Method::PairRedeem,
            &PairRedeemParams::Direct(Box::new(proof)),
        )
        .await;
    let error = match refused {
        Err(kr_transport::TransportError::Refused(error)) => error,
        other => panic!("refused, not {other:?}"),
    };
    assert_eq!(error.code, ErrorCode::PairingAuthFailed);
    assert_eq!(error.message, AUTHENTICATION_FAILED);
    connection.close(0u32.into(), b"refused");
    host.stop().await;
}

/// An admission that also spends `action`'s identifier on a challenge request of `caller`'s the
/// first time it is asked, and admits every time.
///
/// It puts the race where it needs to be, every time: an issue or a confirmation asks its admission
/// first after it has looked for its action's record under the invitation lock and before it takes
/// the challenge lock to spend the owner's answer, and a request records its action under that
/// challenge lock.
fn racing_request(
    pairing: &Arc<kr_controller::service::net::pairing::PairingHost>,
    caller: &Caller,
    action: ActionId,
) -> Admission {
    let pairing = Arc::clone(pairing);
    let caller = caller.clone();
    let asked = AtomicUsize::new(0);
    Arc::new(move || {
        if asked.fetch_add(1, Ordering::SeqCst) == 0 {
            pairing
                .request_confirmation(
                    &caller,
                    &OwnerConfirmationRequestParams {
                        subject: ConfirmationSubject::EstablishClock,
                    },
                    (action, Digest256::from_bytes([9; 32])),
                    &|| Ok(()),
                    &AtomicBool::new(false),
                )
                .expect("the request records the identifier first");
        }
        Ok(())
    })
}

fn is_id_conflict<T: std::fmt::Debug>(outcome: &Result<T, ControllerError>) -> bool {
    matches!(
        outcome,
        Err(ControllerError::Refused {
            code: ErrorCode::IdConflict,
            ..
        })
    )
}

/// Section 9, KR-REQ-09.07: an identifier a request spends while an issue under the same
/// identifier is on its way to spending the owner's answer is found before that answer is spent.
/// The issue is `ID_CONFLICT` and writes nothing, and the answer is still there: the next action
/// issues the invitation with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_issue_whose_identifier_is_spent_meanwhile_spends_no_confirmation() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let grant = viewer();
    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &Signer::OwnerDevice(&owner_keys),
    )
    .await
    .expect("answered");

    let pairing = host.network().pairing();
    let caller = Caller::local(ActorId::new("local:test").expect("a principal")).landed_for_ever();
    let action = ActionId::new(kr_ipc::new_uuid());
    let refused = pairing.invite(
        &caller,
        &direct(&grant),
        (action, Digest256::from_bytes([1; 32])),
        host.network().network_config().expect("a configuration"),
        &racing_request(pairing, &caller, action),
        &life(),
    );
    assert!(is_id_conflict(&refused), "{refused:?}");
    let pending = calls::pending(&mut client).await.expect("readable");
    assert!(
        pending.pending.iter().any(|pending| pending.answered
            && pending.request.action == SensitiveAction::IssueInvitation),
        "the owner's answer is still waiting to be spent"
    );
    let _: PairInviteResult = calls::mutate(
        environment,
        &mut client,
        Method::PairInvite,
        &direct(&grant),
    )
    .await
    .expect("the next action issues the invitation with the same answer");
    host.stop().await;
}

/// Section 9, KR-REQ-09.07: the same for a confirmation. A request spends the confirmation's
/// identifier while the confirmation is on its way to spending the owner's answer for the
/// candidate; the confirmation is `ID_CONFLICT` and commits nothing, and the next action commits
/// the pairing with the same answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_whose_identifier_is_spent_meanwhile_spends_no_confirmation() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let grant = viewer();
    let pairing = host.network().pairing();
    let caller = Caller::local(ActorId::new("local:test").expect("a principal")).landed_for_ever();
    let admitted: Admission = Arc::new(|| Ok(()));

    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &owner,
    )
    .await
    .expect("answered");
    let invited = pairing
        .invite(
            &caller,
            &direct(&grant),
            (
                ActionId::new(kr_ipc::new_uuid()),
                Digest256::from_bytes([1; 32]),
            ),
            host.network().network_config().expect("a configuration"),
            &admitted,
            &life(),
        )
        .expect("an invitation");
    let device = Device::create().await;
    let (connection, _candidate, _value) = calls::redeem(&device.candidate(), &invited).await;
    let approval = pairing
        .owner_status(
            &caller,
            &PairStatusParams {
                invitation_id: invited.invitation_id,
            },
        )
        .expect("the owner's view")
        .owner
        .0
        .and_then(|view| view.approval.0)
        .expect("a bound candidate");
    calls::confirm_subject(
        environment,
        &mut client,
        ConfirmationSubject::ConfirmDevice {
            invitation_id: invited.invitation_id,
        },
        &owner,
    )
    .await
    .expect("the candidate's confirmation, answered");
    let params = PairConfirmParams {
        invitation_id: invited.invitation_id,
        approval,
    };
    let revision = host
        .controller()
        .authority_revision()
        .await
        .expect("a revision");

    let action = ActionId::new(kr_ipc::new_uuid());
    let copied = AtomicBool::new(false);
    let refused = pairing.confirm(
        &caller,
        &params,
        (action, Digest256::from_bytes([1; 32])),
        revision,
        &racing_request(pairing, &caller, action),
        &life(),
        &copied,
    );
    assert!(is_id_conflict(&refused), "{refused:?}");
    // The lookup that found the identifier spent is the service reading the record of the action,
    // as every early lookup is. What it found is a reused identifier, this host's word about the
    // identifier, which names no result: it is no copy.
    assert!(
        !copied.load(Ordering::Acquire),
        "a reused identifier is not flagged as an answer read from a record"
    );
    let committed = pairing
        .confirm(
            &caller,
            &params,
            (
                ActionId::new(kr_ipc::new_uuid()),
                Digest256::from_bytes([2; 32]),
            ),
            revision,
            &admitted,
            &life(),
            &AtomicBool::new(false),
        )
        .expect("the next action commits the pairing with the same answer");
    assert_eq!(committed.event.invitation_id, invited.invitation_id);
    connection.close(0u32.into(), b"paired");
    host.stop().await;
}

/// A repeat of a confirmation is answered from the record of the first, and the service says so: it
/// is a copy of what the first submission recorded, which the door tells a device as it tells any
/// such answer. The submission that committed the pairing says it is not.
///
/// A device never issues an invitation, so none can confirm one through the door: the service is
/// asked directly, on the host a daemon runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_confirmation_is_answered_as_a_copy_of_its_record() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let grant = viewer();
    let pairing = host.network().pairing();
    let caller = Caller::local(ActorId::new("local:test").expect("a principal")).landed_for_ever();
    let admitted: Admission = Arc::new(|| Ok(()));

    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &owner,
    )
    .await
    .expect("answered");
    let invited = pairing
        .invite(
            &caller,
            &direct(&grant),
            (
                ActionId::new(kr_ipc::new_uuid()),
                Digest256::from_bytes([1; 32]),
            ),
            host.network().network_config().expect("a configuration"),
            &admitted,
            &life(),
        )
        .expect("an invitation");
    let device = Device::create().await;
    let (connection, _candidate, _value) = calls::redeem(&device.candidate(), &invited).await;
    let approval = pairing
        .owner_status(
            &caller,
            &PairStatusParams {
                invitation_id: invited.invitation_id,
            },
        )
        .expect("the owner's view")
        .owner
        .0
        .and_then(|view| view.approval.0)
        .expect("a bound candidate");
    calls::confirm_subject(
        environment,
        &mut client,
        ConfirmationSubject::ConfirmDevice {
            invitation_id: invited.invitation_id,
        },
        &owner,
    )
    .await
    .expect("the candidate's confirmation, answered");
    let params = PairConfirmParams {
        invitation_id: invited.invitation_id,
        approval,
    };
    let revision = host
        .controller()
        .authority_revision()
        .await
        .expect("a revision");

    let action = (
        ActionId::new(kr_ipc::new_uuid()),
        Digest256::from_bytes([3; 32]),
    );
    let performed = AtomicBool::new(false);
    let first = pairing
        .confirm(
            &caller,
            &params,
            action,
            revision,
            &admitted,
            &life(),
            &performed,
        )
        .expect("the confirmation commits the pairing");
    assert!(
        !performed.load(Ordering::Acquire),
        "the submission that committed the pairing is not a copy"
    );
    let copied = AtomicBool::new(false);
    let again = pairing
        .confirm(
            &caller,
            &params,
            action,
            revision,
            &admitted,
            &life(),
            &copied,
        )
        .expect("the repeat is answered");
    assert_eq!(again, first);
    assert!(
        copied.load(Ordering::Acquire),
        "the repeat is answered from the record of the first"
    );
    // The identifier reused with another payload is this host's word about the identifier, which
    // names no result: it is no copy.
    let reused = AtomicBool::new(false);
    let refused = pairing.confirm(
        &caller,
        &params,
        (action.0, Digest256::from_bytes([30; 32])),
        revision,
        &admitted,
        &life(),
        &reused,
    );
    assert!(is_id_conflict(&refused), "{refused:?}");
    assert!(
        !reused.load(Ordering::Acquire),
        "a reused identifier is not a copy"
    );
    connection.close(0u32.into(), b"paired");
    host.stop().await;
}

/// As a repeated confirmation, for a withdrawal: the repeat is answered with how the invitation
/// ended, from the record of the submission that ended it, and says it is a copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_withdrawal_is_answered_as_a_copy_of_its_record() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let grant = viewer();
    let pairing = host.network().pairing();
    let caller = Caller::local(ActorId::new("local:test").expect("a principal")).landed_for_ever();
    let admitted: Admission = Arc::new(|| Ok(()));

    calls::confirm_subject(
        environment,
        &mut client,
        issue(InviteModeKind::Direct, &grant),
        &owner,
    )
    .await
    .expect("answered");
    let invited = pairing
        .invite(
            &caller,
            &direct(&grant),
            (
                ActionId::new(kr_ipc::new_uuid()),
                Digest256::from_bytes([1; 32]),
            ),
            host.network().network_config().expect("a configuration"),
            &admitted,
            &life(),
        )
        .expect("an invitation");
    let withdrawal = PairCancelParams {
        invitation_id: invited.invitation_id,
        deny: false,
    };

    let action = (
        ActionId::new(kr_ipc::new_uuid()),
        Digest256::from_bytes([4; 32]),
    );
    let performed = AtomicBool::new(false);
    let first = pairing
        .cancel(&caller, &withdrawal, action, &admitted, &life(), &performed)
        .expect("the withdrawal ends the invitation");
    assert!(
        !performed.load(Ordering::Acquire),
        "the submission that ended the invitation is not a copy"
    );
    let copied = AtomicBool::new(false);
    let again = pairing
        .cancel(&caller, &withdrawal, action, &admitted, &life(), &copied)
        .expect("the repeat is answered");
    assert_eq!(again, first);
    assert!(
        copied.load(Ordering::Acquire),
        "the repeat is answered from the record of the first"
    );
    let reused = AtomicBool::new(false);
    let refused = pairing.cancel(
        &caller,
        &withdrawal,
        (action.0, Digest256::from_bytes([31; 32])),
        &admitted,
        &life(),
        &reused,
    );
    assert!(is_id_conflict(&refused), "{refused:?}");
    assert!(
        !reused.load(Ordering::Acquire),
        "a reused identifier is not a copy"
    );
    host.stop().await;
}

/// What a service of the host says of an answer it reads from the record of an earlier submission of
/// the action is what the door tells a device by: the repeat of a request for a confirmation, of a
/// completion and of the establishment of the clock each say they are copies, and the submission that
/// performed does not.
///
/// A device reaches these lookups only when two copies of an action are served together, and one is
/// stopped between the door's own lookup and the service's, which no suite on a running daemon can
/// do; the service is asked directly here, on the host a daemon runs.
mod a_repeat_the_owner_authority_answers {
    use super::*;

    /// A resolved action of any kind, which an owner device is asked to confirm.
    fn resolved(digest: Digest256) -> kr_controller::service::net::owner::Resolved {
        kr_controller::service::net::owner::Resolved {
            action: SensitiveAction::TrustRepositoryRoot,
            digest,
            destination: None,
            rights: kr_protocol::scalars::CanonicalSet::new(),
            display: kr_protocol::confirmation::ConfirmationDisplay::Described(
                kr_protocol::confirmation::DescribedAction {
                    action: SensitiveAction::TrustRepositoryRoot,
                    action_digest: digest,
                    destination_keys: Nullable::null(),
                    destination_rights: kr_protocol::scalars::CanonicalSet::new(),
                },
            ),
            bootstrap: false,
        }
    }

    fn action(digest: u8) -> (ActionId, Digest256) {
        (
            ActionId::new(kr_ipc::new_uuid()),
            Digest256::from_bytes([digest; 32]),
        )
    }

    fn local() -> Caller {
        Caller::local(ActorId::new("local:test").expect("a principal"))
    }

    /// KR-REQ-09.09: the repeat of a request for a confirmation is given the challenge the first was
    /// given, as a copy; the first is not one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_repeated_request_for_a_confirmation_is_answered_as_a_copy_of_its_record() {
        let owner_keys = keys();
        let host = Host::start(&owner_keys).await;
        let pairing = host.network().pairing();
        let caller = local();
        let action = action(5);
        let params = OwnerConfirmationRequestParams {
            subject: ConfirmationSubject::EstablishClock,
        };

        let performed = AtomicBool::new(false);
        let first = pairing
            .request_confirmation(&caller, &params, action, &|| Ok(()), &performed)
            .expect("the request is answered with a challenge");
        assert!(!performed.load(Ordering::Acquire));
        let copied = AtomicBool::new(false);
        let again = pairing
            .request_confirmation(&caller, &params, action, &|| Ok(()), &copied)
            .expect("the repeat is answered");
        assert_eq!(again, first);
        assert!(
            copied.load(Ordering::Acquire),
            "the repeat is answered from the record of the first"
        );
        let reused = AtomicBool::new(false);
        let refused = pairing.request_confirmation(
            &caller,
            &params,
            (action.0, Digest256::from_bytes([32; 32])),
            &|| Ok(()),
            &reused,
        );
        assert!(is_id_conflict(&refused), "{refused:?}");
        assert!(
            !reused.load(Ordering::Acquire),
            "a reused identifier is not a copy"
        );
        host.stop().await;
    }

    /// KR-REQ-09.09: as the request above, for an action the daemon describes itself.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_repeated_request_for_a_described_confirmation_is_answered_as_a_copy_of_its_record() {
        let owner_keys = keys();
        let host = Host::start(&owner_keys).await;
        let pairing = host.network().pairing();
        let caller = local();
        let action = action(6);

        let performed = AtomicBool::new(false);
        let first = pairing
            .request_resolved(
                &caller,
                resolved(Digest256::from_bytes([7; 32])),
                action,
                &|| Ok(()),
                &performed,
            )
            .expect("the request is answered with a challenge");
        assert!(!performed.load(Ordering::Acquire));
        let copied = AtomicBool::new(false);
        let again = pairing
            .request_resolved(
                &caller,
                resolved(Digest256::from_bytes([7; 32])),
                action,
                &|| Ok(()),
                &copied,
            )
            .expect("the repeat is answered");
        assert_eq!(again, first);
        assert!(
            copied.load(Ordering::Acquire),
            "the repeat is answered from the record of the first"
        );
        let reused = AtomicBool::new(false);
        let refused = pairing.request_resolved(
            &caller,
            resolved(Digest256::from_bytes([7; 32])),
            (action.0, Digest256::from_bytes([33; 32])),
            &|| Ok(()),
            &reused,
        );
        assert!(is_id_conflict(&refused), "{refused:?}");
        assert!(
            !reused.load(Ordering::Acquire),
            "a reused identifier is not a copy"
        );
        // The owner authority's own lookup, which the request reaches when the service's finds
        // nothing, says the same of a reused identifier.
        let by_the_owner = AtomicBool::new(false);
        let refused = pairing.owner().request(
            &caller,
            resolved(Digest256::from_bytes([7; 32])),
            (action.0, Digest256::from_bytes([36; 32])),
            &|| Ok(()),
            &by_the_owner,
        );
        assert!(is_id_conflict(&refused), "{refused:?}");
        assert!(
            !by_the_owner.load(Ordering::Acquire),
            "a reused identifier is not a copy"
        );
        host.stop().await;
    }

    /// KR-REQ-09.09: the repeat of a completion is given the acceptance the first was given, as a
    /// copy.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_repeated_completion_is_answered_as_a_copy_of_its_record() {
        let owner_keys = keys();
        let host = Host::start(&owner_keys).await;
        let owner = host.network().pairing().owner();
        let caller = local();
        let request = owner
            .challenge(resolved(Digest256::from_bytes([8; 32])))
            .expect("a challenge");
        let params = OwnerConfirmationCompleteParams {
            proof: kr_pairing::confirm::sign_confirmation(
                &owner_keys.authorisation,
                &request,
                kr_protocol::pairing::ConfirmationChannel::OwnerDevicePresence,
            )
            .expect("a proof"),
            bootstrap_signer: Nullable::null(),
        };
        let action = action(8);

        let performed = AtomicBool::new(false);
        let first = owner
            .complete(&caller, &params, action, &|| Ok(()), &performed)
            .expect("the proof is accepted");
        assert!(!performed.load(Ordering::Acquire));
        let copied = AtomicBool::new(false);
        let again = owner
            .complete(&caller, &params, action, &|| Ok(()), &copied)
            .expect("the repeat is answered");
        assert_eq!(again, first);
        assert!(
            copied.load(Ordering::Acquire),
            "the repeat is answered from the record of the first"
        );
        let reused = AtomicBool::new(false);
        let refused = owner.complete(
            &caller,
            &params,
            (action.0, Digest256::from_bytes([34; 32])),
            &|| Ok(()),
            &reused,
        );
        assert!(is_id_conflict(&refused), "{refused:?}");
        assert!(
            !reused.load(Ordering::Acquire),
            "a reused identifier is not a copy"
        );
        host.stop().await;
    }

    /// KR-REQ-09.09: the repeat of the establishment of the clock is given the answer the first was
    /// given, as a copy.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_repeated_establishment_of_the_clock_is_answered_as_a_copy_of_its_record() {
        let owner_keys = keys();
        let host = Host::start(&owner_keys).await;
        let mut client = host.client().await;
        let owner = host.network().pairing().owner();
        let caller = local();
        calls::confirm_subject(
            host.environment_id,
            &mut client,
            ConfirmationSubject::EstablishClock,
            &Signer::OwnerDevice(&owner_keys),
        )
        .await
        .expect("the owner confirms the clock");
        let action = action(9);
        let boot = kr_protocol::ids::BootEpoch::new(1);
        let commit: &kr_controller::service::net::devices::CommitFn = &|commit| commit();

        let performed = AtomicBool::new(false);
        let first = owner
            .establish_clock(&caller, action, boot, commit, &|| Ok(()), &performed)
            .expect("the clock is established");
        assert!(!performed.load(Ordering::Acquire));
        let copied = AtomicBool::new(false);
        let again = owner
            .establish_clock(&caller, action, boot, commit, &|| Ok(()), &copied)
            .expect("the repeat is answered");
        assert_eq!(again, first);
        assert!(
            copied.load(Ordering::Acquire),
            "the repeat is answered from the record of the first"
        );
        let reused = AtomicBool::new(false);
        let refused = owner.establish_clock(
            &caller,
            (action.0, Digest256::from_bytes([35; 32])),
            boot,
            commit,
            &|| Ok(()),
            &reused,
        );
        assert!(is_id_conflict(&refused), "{refused:?}");
        assert!(
            !reused.load(Ordering::Acquire),
            "a reused identifier is not a copy"
        );
        host.stop().await;
    }
}

/// A restart while something the stopped daemon's reference count does not see still holds its
/// environment, as the daemon's own tasks can for a moment, meets the environment held and takes
/// it over once the holder lets go.
///
/// The holder is this test's own, and it lets go the first time the restart waits. A start takes
/// the environment's lock before it waits for anything, so that is after the restart's first
/// attempt met the environment held, and nothing here depends on timing. The control, a restart
/// with nothing held, is the restart every other suite makes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_takes_the_environment_over_once_its_holder_lets_go() {
    use kr_controller::singleton::SingletonLock;

    let stopped = Host::start_unowned().await.shut_down().await;
    let environment = stopped.tree().environment();
    let environment_id = stopped.tree().environment_id();
    // The stopped daemon's own tasks can still hold the environment for a moment, which is the
    // case under test, so this hold waits for them as a restart does.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let lock = loop {
        match SingletonLock::acquire(&environment.singleton_lock(), environment_id) {
            Ok(lock) => break lock,
            Err(ControllerError::AlreadyRunning { .. }) if std::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(error) => panic!("this test holds the environment: {error}"),
        }
    };
    let mut holder = Some(lock);

    let settings = stopped.settings().clone();
    let mut restart = std::pin::pin!(stopped.start(settings));
    let host = std::future::poll_fn(|context| {
        let polled = restart.as_mut().poll(context);
        if polled.is_pending() {
            holder = None;
        }
        polled
    })
    .await;
    assert!(
        holder.is_none(),
        "the restart waited while the environment was held"
    );

    let host = host.restart().await;
    host.stop().await;
}
