//! A paired device delegating a narrower grant from the one it holds, over real paired connections.
//!
//! What these demonstrate: delegation narrows what the delegator holds and no more, and a device
//! revokes only what descends from a grant it holds; the sharing method group over a paired device,
//! `grant.create`, `grant.revoke` and `grant.list`, each decided under a share the device holds.
//! Nothing here starts a worker, so every answer is the daemon's.

mod net_support;

use std::time::Duration;

use kr_controller::service::net::config::NetworkSettings;
use kr_controller::service::net::dispatch::GRANT_WATCH;
use kr_crypto::keys::DeviceKeys;
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::hostinfo::configuration::Change;
use kr_protocol::ids::{ActionId, GrantId, QuestionId, RequestId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{DurationMs, Nullable, Uuid};
use kr_protocol::sharing::{
    AuthorityNotice, GrantCreateParams, GrantCreateResult, GrantListParams, GrantListResult,
    GrantRedeemParams, GrantRevokeParams, RevocationResult, RoleSelection, SessionRole,
};
use net_support::{
    Host, RawDevice, delegated, holds, on_the_host, on_the_session, owned_by, recipient,
};

/// What a device sends to delegate `selection` of `session_id` to `recipient` from `parent`.
fn delegation(
    session_id: SessionId,
    recipient: kr_protocol::ids::DeviceId,
    parent: Option<GrantId>,
    selection: RoleSelection,
    lifetime_ms: u64,
) -> GrantCreateParams {
    GrantCreateParams {
        session_id,
        recipient_device_id: recipient,
        parent_grant_id: Nullable(parent),
        accepted_notices: AuthorityNotice::for_actions(&selection.actions()),
        selection,
        lifetime_ms: Nullable::some(DurationMs::new(lifetime_ms)),
        owner_confirmation: Nullable::null(),
    }
}

/// Sends `grant.create` from a device and returns what the host answered.
async fn create(
    host: &Host,
    from: &RawDevice,
    params: &GrantCreateParams,
) -> Result<GrantCreateResult, ProtocolError> {
    let listed = net_support::reach_the_worker_of(host, params.session_id).await;
    let answer = from
        .mutate(
            Method::GrantCreate,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_session(host, params.session_id),
            params,
        )
        .await;
    net_support::let_the_worker_go(host, params.session_id, listed).await;
    answer.map(|answer| answer.to_typed().expect("decodes"))
}

/// Sends `grant.revoke` from a device and returns what the host answered.
async fn revoke(
    host: &Host,
    from: &RawDevice,
    action: ActionId,
    grant_id: GrantId,
) -> Result<RevocationResult, ProtocolError> {
    from.mutate(
        Method::GrantRevoke,
        action,
        on_the_host(host),
        &GrantRevokeParams { grant_id },
    )
    .await
    .map(|answer| answer.to_typed().expect("decodes"))
}

/// KR-REQ-18.03 and KR-REQ-23.49: a device holding an owner's share delegates a viewer's share of
/// the session to another device over its own connection. The grant is the device's to issue, and
/// is delegated from the grant it holds; it authorises nothing until the other device redeems it;
/// the device lists what it issued and revokes it, which ends the connection acting under it, and
/// the grant it delegated from is untouched. A repeat of the revocation is answered as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_03_a_device_delegates_a_narrower_grant_and_revokes_what_it_delegated() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (boss, boss_record) = recipient(&host, &owner).await;
    let (friend, friend_record) = recipient(&host, &owner).await;
    let session_id = net_support::an_open_session(&host).0;
    let (above, boss_connection) = owned_by(&host, session_id, &boss, &boss_record).await;

    let params = delegation(
        session_id,
        friend_record.device_id,
        Some(above.grant.grant_id),
        RoleSelection::plain(SessionRole::Viewer),
        600_000,
    );
    let created = create(&host, &boss_connection, &params)
        .await
        .expect("the device delegates from the grant it holds");
    let child = &created.grant;
    assert_eq!(child.issuer_device_id, boss_record.device_id);
    assert_eq!(child.recipient_device_id, friend_record.device_id);
    assert_eq!(child.parent_grant_id, Nullable::some(above.grant.grant_id));
    assert!(child.permits(ActionRight::SessionView));
    assert!(
        !child.permits(ActionRight::TerminalInput) && !child.permits(ActionRight::SessionShare),
        "a viewer's share is narrower than the owner's it comes from"
    );
    assert!(
        !holds(&host, child.grant_id),
        "a delegation authorises nothing until the device it names redeems it"
    );

    let connection = RawDevice::connect(&host, &friend, &friend_record).await;
    connection
        .mutate(
            Method::GrantRedeem,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host(&host),
            &GrantRedeemParams {
                invitation_id: created.preview.invitation_id,
            },
        )
        .await
        .expect("the friend redeems it");
    assert!(holds(&host, child.grant_id));
    // The friend's pairing grant reaches no session, so the delegation is the only thing that
    // admits it; there is no worker to answer, which is not a refusal of the grant.
    let read = connection
        .read(
            Method::SessionRead,
            &kr_protocol::session::SessionReadParams { session_id },
        )
        .await;
    assert_ne!(
        read.expect_err("there is no worker").code,
        ErrorCode::PermissionDenied,
        "the friend is admitted to the session by what it was given"
    );

    // The device lists what it issued, and nothing it was issued.
    let listed: GrantListResult = boss_connection
        .read(
            Method::GrantList,
            &GrantListParams {
                session_id: Nullable::some(session_id),
                include_resolved: false,
            },
        )
        .await
        .expect("the device lists what it issued")
        .to_typed()
        .expect("decodes");
    let listed: Vec<GrantId> = listed
        .grants
        .iter()
        .map(|summary| summary.grant.grant_id)
        .collect();
    assert_eq!(listed, vec![child.grant_id]);

    // And revokes it: the connection acting under it ends, the grant it came from stands, and a
    // repeat of the action is answered as it was.
    let action = ActionId::new(kr_ipc::new_uuid());
    let revoked = revoke(&host, &boss_connection, action, child.grant_id)
        .await
        .expect("the device revokes what it delegated");
    assert!(revoked.revoked_grants.contains(&child.grant_id));
    assert!(!holds(&host, child.grant_id));
    assert!(holds(&host, above.grant.grant_id));
    assert_eq!(
        connection
            .answered_before_closing(RequestId::new(u64::MAX), GRANT_WATCH / 3)
            .await,
        Some(false),
        "the friend's connection is ended with the grant it acted under"
    );
    let again = revoke(&host, &boss_connection, action, child.grant_id)
        .await
        .expect("a repeat of the action is answered");
    assert_eq!(again, revoked);
    host.stop().await;
}

/// What a selection held before it could carry an earlier-history span: the six members of the
/// release before, as a type that this build's encoder never touches.
#[derive(serde::Serialize)]
struct EarlierSelection {
    role: SessionRole,
    history_from_cursor_ms: Nullable<kr_protocol::scalars::TimestampMs>,
    include_live_screen: bool,
    include_question_respond: bool,
    named_questions: Vec<()>,
    named_approvals: Vec<()>,
}

/// What a delegation held before its selection could carry an earlier-history span.
#[derive(serde::Serialize)]
struct EarlierDelegation {
    session_id: SessionId,
    recipient_device_id: kr_protocol::ids::DeviceId,
    parent_grant_id: Nullable<GrantId>,
    selection: EarlierSelection,
    lifetime_ms: Nullable<DurationMs>,
    accepted_notices: Vec<()>,
    owner_confirmation: Nullable<GrantId>,
}

/// A device delegates a viewer's share in the shape of the release before, a selection of six
/// members, over its own connection, and the same bytes sent again under the same action are
/// answered from the answer the host kept: the same grant, and nothing is issued again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delegation_of_the_earlier_shape_is_issued_and_its_repeat_is_answered_from_the_kept_answer()
 {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (boss, boss_record) = recipient(&host, &owner).await;
    let (_friend, friend_record) = recipient(&host, &owner).await;
    let session_id = net_support::an_open_session(&host).0;
    let (above, boss_connection) = owned_by(&host, session_id, &boss, &boss_record).await;
    let earlier = EarlierDelegation {
        session_id,
        recipient_device_id: friend_record.device_id,
        parent_grant_id: Nullable::some(above.grant.grant_id),
        selection: EarlierSelection {
            role: SessionRole::Viewer,
            history_from_cursor_ms: Nullable::null(),
            include_live_screen: false,
            include_question_respond: false,
            named_questions: Vec::new(),
            named_approvals: Vec::new(),
        },
        lifetime_ms: Nullable::some(DurationMs::new(600_000)),
        accepted_notices: Vec::new(),
        owner_confirmation: Nullable::null(),
    };
    // What the device lists is what it issued, and nothing it was issued.
    let issued = || async {
        let listed: GrantListResult = boss_connection
            .read(
                Method::GrantList,
                &GrantListParams {
                    session_id: Nullable::some(session_id),
                    include_resolved: false,
                },
            )
            .await
            .expect("the device lists what it issued")
            .to_typed()
            .expect("decodes");
        listed.grants.len()
    };
    let action = ActionId::new(kr_ipc::new_uuid());

    // A share is issued only for a session whose worker the host holds, for the first call and the
    // repeat alike.
    let listed = net_support::reach_the_worker_of(&host, session_id).await;
    let first: GrantCreateResult = boss_connection
        .mutate(
            Method::GrantCreate,
            action,
            on_the_session(&host, session_id),
            &earlier,
        )
        .await
        .expect("the delegation of the earlier shape is issued")
        .to_typed()
        .expect("decodes");
    assert_eq!(first.grant.issuer_device_id, boss_record.device_id);
    assert_eq!(first.grant.recipient_device_id, friend_record.device_id);
    assert_eq!(
        first.grant.parent_grant_id,
        Nullable::some(above.grant.grant_id)
    );
    assert_eq!(issued().await, 1, "it issued one grant");

    let again: GrantCreateResult = boss_connection
        .mutate(
            Method::GrantCreate,
            action,
            on_the_session(&host, session_id),
            &earlier,
        )
        .await
        .expect("the same bytes again are answered, not refused")
        .to_typed()
        .expect("decodes");
    assert_eq!(again, first, "answered from the kept answer, as it was");
    assert_eq!(issued().await, 1, "nothing was issued again");
    net_support::let_the_worker_go(&host, session_id, listed).await;
    host.stop().await;
}

/// The host renews a connection's action window at half its validity, and a window it has issued
/// is retired once its validity is over, so a device that acts long after it connected is admitted
/// only under a window the host gave it lately. The host here gives windows of ten seconds, renewed
/// every five: by the third renewal the window the connection started with is past its validity,
/// and a delegation presented under it is refused, while the same delegation is admitted under the
/// window the connection holds now.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_acts_after_its_window_was_renewed_acts_under_the_window_it_holds_now() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_with_settings(
        &owner,
        NetworkSettings {
            endpoint: net_support::loopback(),
            action_window_validity: Some(Duration::from_secs(10)),
            ..NetworkSettings::default()
        },
    )
    .await;
    let (boss, boss_record) = recipient(&host, &owner).await;
    let (_friend, friend_record) = recipient(&host, &owner).await;
    let session_id = net_support::an_open_session(&host).0;
    let (above, boss_connection) = owned_by(&host, session_id, &boss, &boss_record).await;
    let started_with = boss_connection.first_action_window_id();
    let params = delegation(
        session_id,
        friend_record.device_id,
        Some(above.grant.grant_id),
        RoleSelection::plain(SessionRole::Viewer),
        600_000,
    );

    // Each renewal comes half a validity after the one before it, so the third comes at least a
    // validity and a half after the connection began: past the first window's validity with room to
    // spare, however long the connection took to make.
    boss_connection.until_renewed(3).await;
    let refused = boss_connection
        .mutate_in(
            started_with,
            Method::GrantCreate,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_session(&host, session_id),
            &params,
        )
        .await
        .expect_err("the window the connection started with is past its validity");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");

    let created = create(&host, &boss_connection, &params)
        .await
        .expect("the device delegates under the window the host renewed it to");
    assert_eq!(created.grant.issuer_device_id, boss_record.device_id);
    host.stop().await;
}

/// KR-REQ-10.45 and KR-REQ-23.49: a delegation tree holds at most as many grants as one revocation
/// can name to a worker in one notice. A device delegating from a share it holds is refused the
/// grant past the limit, with a quota error it can show and the limit in its words; and a grant it
/// withdraws gives its room back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_45_a_device_cannot_delegate_past_the_limit_of_a_tree() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (boss, boss_record) = recipient(&host, &owner).await;
    let (_friend, friend_record) = recipient(&host, &owner).await;
    let session_id = net_support::an_open_session(&host).0;
    let (above, boss_connection) = owned_by(&host, session_id, &boss, &boss_record).await;
    let delegate_to = |lifetime_ms: u64| {
        delegation(
            session_id,
            friend_record.device_id,
            Some(above.grant.grant_id),
            RoleSelection::plain(SessionRole::Viewer),
            lifetime_ms,
        )
    };

    // One real delegation, then copies of it written to the store until the tree is one short of
    // the limit: the share the device holds, the delegation and the copies.
    let first = create(&host, &boss_connection, &delegate_to(600_000))
        .await
        .expect("the device delegates from the grant it holds");
    let limit = kr_controller::grants::MAX_GRANTS_PER_TREE;
    for number in 0..(limit - 3) {
        let mut copy = first.grant.clone();
        let mut bytes = [0_u8; 16];
        bytes[..8].copy_from_slice(&u64::try_from(number).expect("fits").to_be_bytes());
        bytes[15] = 0x55;
        copy.grant_id = GrantId::new(Uuid::from_bytes(bytes));
        host.controller()
            .sharing()
            .grants()
            .issue(
                &kr_controller::grants::GrantRecord {
                    grant: copy,
                    session_id: Some(session_id),
                    issued_at_ms: kr_ipc::now_ms().get(),
                    activated_at_ms: None,
                    revoked_at_ms: None,
                    revoked_by_parent: None,
                },
                || Ok(()),
            )
            .expect("room in the tree");
    }

    // The grant that makes the tree hold the limit is delegated; the next is refused.
    let last = create(&host, &boss_connection, &delegate_to(600_000))
        .await
        .expect("the last grant the tree takes");
    let refused = create(&host, &boss_connection, &delegate_to(600_000))
        .await
        .expect_err("the tree is full");
    assert_eq!(refused.code, ErrorCode::QuotaExceeded, "{refused:?}");
    assert!(
        refused.message.contains(&limit.to_string()),
        "the refusal says what the limit is: {refused:?}"
    );

    // Withdrawing a grant gives its room back.
    revoke(
        &host,
        &boss_connection,
        ActionId::new(kr_ipc::new_uuid()),
        last.grant.grant_id,
    )
    .await
    .expect("the device withdraws what it delegated");
    create(&host, &boss_connection, &delegate_to(600_000))
        .await
        .expect("there is room again");
    host.stop().await;
}

/// KR-REQ-18.03 and KR-REQ-23.49: a device delegates nothing it does not hold and nothing wider
/// than what it holds, and revokes nothing that does not descend from a grant it holds. Each
/// refusal writes nothing, and the one that exceeds the parent is decided before the session is
/// asked for any text of it.
/// KR-REQ-10.40, the part about narrowing delegation: a delegation cannot outlive its parent or
/// name more of the session than its parent does.
/// KR-REQ-19.02: a device cannot delegate more than it holds: not from a grant it does not hold,
/// not from nothing, not from a pairing grant, and not longer or with more history or screen than
/// the grant it holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_03_a_device_delegates_nothing_wider_than_it_holds_and_revokes_only_its_own() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (boss, boss_record) = recipient(&host, &owner).await;
    let (friend, friend_record) = recipient(&host, &owner).await;
    let (stranger, stranger_record) = recipient(&host, &owner).await;
    let session_id = net_support::an_open_session(&host).0;
    let (above, boss_connection) = owned_by(&host, session_id, &boss, &boss_record).await;
    let (strangers, stranger_connection) =
        owned_by(&host, session_id, &stranger, &stranger_record).await;
    let viewer = RoleSelection::plain(SessionRole::Viewer);
    let nothing_written = |host: &Host| {
        assert!(
            host.controller()
                .sharing()
                .grants()
                .records_for_device(friend_record.device_id)
                .expect("readable")
                .is_empty(),
            "nothing was written for the friend"
        );
    };

    // Longer than the grant it is delegated from.
    let refused = create(
        &host,
        &boss_connection,
        &delegation(
            session_id,
            friend_record.device_id,
            Some(above.grant.grant_id),
            viewer.clone(),
            2 * 60 * 60 * 1000,
        ),
    )
    .await
    .expect_err("a delegation does not outlive its parent");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    nothing_written(&host);

    // Naming a question its parent does not name. The session has no worker here: a request that
    // reached the preview would be refused for that, so a refusal for the grant is one decided
    // before anything of the session was asked for.
    let refused = create(
        &host,
        &boss_connection,
        &delegation(
            session_id,
            friend_record.device_id,
            Some(above.grant.grant_id),
            RoleSelection {
                named_questions: [QuestionId::new(Uuid::from_bytes([5; 16]))]
                    .into_iter()
                    .collect(),
                ..viewer.clone()
            },
            600_000,
        ),
    )
    .await
    .expect_err("a delegation names nothing its parent does not");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("history"), "{refused:?}");
    nothing_written(&host);

    // Including the screen, which its parent does not include.
    let refused = create(
        &host,
        &boss_connection,
        &delegation(
            session_id,
            friend_record.device_id,
            Some(above.grant.grant_id),
            RoleSelection {
                include_live_screen: true,
                ..viewer.clone()
            },
            600_000,
        ),
    )
    .await
    .expect_err("a delegation shows nothing its parent does not");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    nothing_written(&host);

    // Delegating from nothing, from a grant that is another device's, and from a pairing grant.
    let from_nothing = delegation(
        session_id,
        friend_record.device_id,
        None,
        viewer.clone(),
        600_000,
    );
    let refused = create(&host, &boss_connection, &from_nothing)
        .await
        .expect_err("a device delegates from a grant it holds");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    let refused = create(
        &host,
        &boss_connection,
        &delegation(
            session_id,
            friend_record.device_id,
            Some(strangers.grant.grant_id),
            viewer.clone(),
            600_000,
        ),
    )
    .await
    .expect_err("a grant is not delegated from by a device that does not hold it");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    let owner_record = host.owner.clone().expect("the owner device's record");
    let owner_device = host.owner_device.as_ref().expect("the owner device");
    let owners = RawDevice::connect(&host, owner_device, &owner_record).await;
    let refused = create(
        &host,
        &owners,
        &delegation(
            session_id,
            friend_record.device_id,
            Some(owner_record.grant.grant_id),
            viewer.clone(),
            600_000,
        ),
    )
    .await
    .expect_err("a pairing grant is not one to delegate from");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        refused.message.contains("pairing grant"),
        "the refusal says why: {refused:?}"
    );
    nothing_written(&host);

    // Revoking: a device revokes what descends from a grant it holds, and nothing else.
    let (given, friend_connection) = delegated(
        &host,
        session_id,
        &above.grant,
        &boss_connection,
        &friend,
        &friend_record,
    )
    .await;
    let mut told = Vec::new();
    for (name, from, target) in [
        (
            "a grant the device itself holds",
            &boss_connection,
            above.grant.grant_id,
        ),
        (
            "a grant another device holds",
            &boss_connection,
            strangers.grant.grant_id,
        ),
        (
            "the grant its own was delegated from",
            &friend_connection,
            above.grant.grant_id,
        ),
        (
            "a grant delegated to another device's",
            &stranger_connection,
            given.grant_id,
        ),
        (
            "a grant that does not exist",
            &boss_connection,
            GrantId::new(Uuid::from_bytes([0x77; 16])),
        ),
    ] {
        let refused = revoke(&host, from, ActionId::new(kr_ipc::new_uuid()), target)
            .await
            .expect_err(name);
        assert_eq!(
            refused.code,
            ErrorCode::PermissionDenied,
            "{name}: {refused:?}"
        );
        told.push(refused.message);
    }
    assert!(
        told.windows(2).all(|pair| pair[0] == pair[1]),
        "every refusal says the same, so none tells which grants exist: {told:?}"
    );
    assert!(holds(&host, above.grant.grant_id));
    assert!(holds(&host, strangers.grant.grant_id));
    assert!(holds(&host, given.grant_id));

    // A revocation acts on a grant, which belongs to this host and not to a session, so a target
    // that names one is refused rather than answered for something the revocation never touched.
    let refused = boss_connection
        .mutate(
            Method::GrantRevoke,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_session(&host, session_id),
            &GrantRevokeParams {
                grant_id: given.grant_id,
            },
        )
        .await
        .expect_err("a revocation names no session");
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert!(holds(&host, given.grant_id));

    // And a device revokes what is delegated further down than the grant it delegated itself: the
    // friend passes its share on, and the boss, who holds the grant above, revokes it.
    let (third, third_record) = recipient(&host, &owner).await;
    let created = create(
        &host,
        &friend_connection,
        &delegation(
            session_id,
            third_record.device_id,
            Some(given.grant_id),
            viewer.clone(),
            300_000,
        ),
    )
    .await
    .expect("the friend passes a narrower share on");
    let grandchild = created.grant;
    let third_connection = RawDevice::connect(&host, &third, &third_record).await;
    third_connection
        .mutate(
            Method::GrantRedeem,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host(&host),
            &GrantRedeemParams {
                invitation_id: created.preview.invitation_id,
            },
        )
        .await
        .expect("the third device redeems it");
    let revoked = revoke(
        &host,
        &boss_connection,
        ActionId::new(kr_ipc::new_uuid()),
        grandchild.grant_id,
    )
    .await
    .expect("a device revokes what descends from a grant it holds, however far down");
    assert!(revoked.revoked_grants.contains(&grandchild.grant_id));
    assert!(!holds(&host, grandchild.grant_id));
    assert!(
        holds(&host, given.grant_id),
        "and only what is below it, not the grant between"
    );
    third_connection.close();
    friend_connection.close();
    owners.close();
    host.stop().await;
}

/// KR-REQ-23.49 and 26.15: a delegation hands on no right this host's configuration removes from
/// the grant it is made from. A delegation of viewing from a share whose viewing the configuration
/// removed is refused; the same delegation under a ceiling that keeps viewing is written.
/// KR-REQ-10.40 and KR-REQ-19.02, the part about the host's current policy: a delegation is
/// decided against the policy in force when it is asked for, so a right the delegating device no
/// longer holds under it is not handed on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_49_a_delegation_hands_on_no_right_the_configuration_removed() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let keeping = |rights: &[ActionRight]| {
        Change::GrantRights(Some(
            rights
                .iter()
                .map(|right| right.as_str().to_owned())
                .collect(),
        ))
    };
    host.controller()
        .apply_configuration(&keeping(&[
            ActionRight::SessionView,
            ActionRight::SessionShare,
        ]))
        .await
        .expect("a ceiling that keeps viewing and sharing");
    let (boss, boss_record) = recipient(&host, &owner).await;
    let (_friend, friend_record) = recipient(&host, &owner).await;
    let session_id = net_support::an_open_session(&host).0;
    let (above, boss_connection) = owned_by(&host, session_id, &boss, &boss_record).await;
    let viewer = delegation(
        session_id,
        friend_record.device_id,
        Some(above.grant.grant_id),
        RoleSelection::plain(SessionRole::Viewer),
        600_000,
    );
    create(&host, &boss_connection, &viewer)
        .await
        .expect("viewing is inside the ceiling, so it is delegated");
    boss_connection.close();

    host.controller()
        .apply_configuration(&keeping(&[ActionRight::SessionShare]))
        .await
        .expect("a ceiling that keeps sharing alone");
    let boss_connection = RawDevice::connect(&host, &boss, &boss_record).await;
    let refused = create(&host, &boss_connection, &viewer)
        .await
        .expect_err("viewing is outside the ceiling, so it is not delegated");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        refused.message.contains("policy removes"),
        "the refusal says this host's policy removed it: {refused:?}"
    );
    assert_eq!(
        host.controller()
            .sharing()
            .grants()
            .records_for_device(friend_record.device_id)
            .expect("readable")
            .len(),
        1,
        "and only the first delegation was written"
    );
    boss_connection.close();
    host.stop().await;
}
