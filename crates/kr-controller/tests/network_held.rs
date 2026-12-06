//! What a paired device is told about the sessions shared with it, over real paired connections.
//!
//! A recipient learns of an invitation by asking the host, and by nothing else: `grant.held` lists
//! what is offered to the device that asks and the shares it holds, and tells no device anything
//! about another's. What these demonstrate: invitations are single-use and expiring, so an
//! invitation that is redeemed, withdrawn or run out is no longer offered; a scoped invitation
//! is told to the device it names and to no other; and the owner is refused an invitation for
//! a session that is not open before it exists. Nothing here starts a
//! worker, so every answer is the daemon's own; a session is a reservation its registry holds as
//! open.

mod net_support;

use kr_controller::service::net::devices::DeviceRecord;
use kr_controller::sharing::ShareRequest;
use kr_crypto::keys::DeviceKeys;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{
    ActionId, DeviceId, GrantId, InvitationId, QuestionId, SessionEpoch, SessionId,
};
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;
use kr_protocol::session::{ClosureReason, ClosureRecord, Durability, OwnershipCoverage};
use kr_protocol::sharing::{
    AuthorityNotice, GrantCreateParams, GrantCreateResult, GrantHeldParams, GrantHeldResult,
    GrantListParams, GrantListResult, GrantRedeemParams, GrantRevokeParams, GrantState,
    GrantSummary, OfferKey, RevocationResult, RoleSelection, SessionRole, ShareKey,
};
use net_support::{
    Device, Host, MovedWall, RawDevice, an_open_session, end_session, fail_session, on_the_host,
    recipient, recipient_ending_in, share_with,
};
use std::time::Duration;

/// What `device` is told on its connection, from the keys given.
async fn held(
    connection: &RawDevice,
    offers_after: Option<OfferKey>,
    shares_after: Option<ShareKey>,
) -> GrantHeldResult {
    connection
        .read(
            Method::GrantHeld,
            &GrantHeldParams {
                offers_after: Nullable(offers_after),
                shares_after: Nullable(shares_after),
            },
        )
        .await
        .expect("the host tells the device what it holds")
        .to_typed()
        .expect("decodes")
}

/// Everything `connection` is told, from the first page.
async fn all_of_it(connection: &RawDevice) -> GrantHeldResult {
    held(connection, None, None).await
}

/// Redeems `invitation_id` on `connection`.
async fn redeem(host: &Host, connection: &RawDevice, invitation_id: InvitationId) {
    connection
        .mutate(
            Method::GrantRedeem,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host(host),
            &GrantRedeemParams { invitation_id },
        )
        .await
        .expect("the invitation is redeemed");
}

/// Shares `session_id` as a viewer, through the host's own checks.
async fn share(host: &Host, session_id: SessionId, to: DeviceId) -> GrantCreateResult {
    share_with(
        host,
        session_id,
        to,
        RoleSelection::plain(SessionRole::Viewer),
        None,
    )
    .await
    .expect("the share is written")
}

/// Writes a share to `to` below the host's own checks, at `now_ms`, for `lifetime_ms`.
fn written(
    host: &Host,
    session_id: SessionId,
    to: DeviceId,
    now_ms: u64,
    lifetime_ms: u64,
) -> GrantCreateResult {
    let selection = RoleSelection::plain(SessionRole::Viewer);
    host.controller()
        .sharing()
        .share(
            &ShareRequest {
                invitation_id: InvitationId::new(kr_ipc::new_uuid()),
                grant_id: GrantId::new(kr_ipc::new_uuid()),
                environment_id: host.environment_id,
                session_id,
                issuer_device_id: host.controller().sharing().host_device_id(),
                recipient_device_id: to,
                parent_grant_id: None,
                accepted_notices: AuthorityNotice::for_actions(&selection.actions()),
                selection,
                lifetime_ms: Some(lifetime_ms),
                live_screen: None,
                named_questions: Vec::new(),
                named_approvals: Vec::new(),
                authority_revision: host.controller().policy().authority_revision(),
                owner_confirmed: false,
                now_ms,
            },
            || Ok(()),
        )
        .expect("the share is written")
}

/// KR-REQ-18.03: the device an invitation names is told what it carries before it redeems, and
/// every other device is told nothing of it: a device asks for its own offers and for nobody
/// else's, since nothing in the request names a device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_03_an_offer_is_told_to_the_device_it_names_and_to_no_other() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (named, named_record) = recipient(&host, &owner).await;
    let (other, other_record) = recipient(&host, &owner).await;
    let (session_id, number) = an_open_session(&host);
    let issued = share(&host, session_id, named_record.device_id).await;

    let on_named = RawDevice::connect(&host, &named, &named_record).await;
    let told = all_of_it(&on_named).await;
    assert_eq!(told.offers.len(), 1, "the device is told of its invitation");
    let offer = &told.offers[0];
    assert_eq!(offer.invitation_id, issued.preview.invitation_id);
    assert_eq!(offer.grant_id, issued.grant.grant_id);
    assert_eq!(offer.session_id, session_id);
    assert_eq!(offer.display_number, number);
    assert_eq!(offer.role, Nullable::some(SessionRole::Viewer));
    assert_eq!(offer.actions, issued.preview.actions);
    assert_eq!(offer.notices, issued.preview.notices);
    assert!(!offer.includes_live_screen, "no screen was included");
    assert_eq!(
        Some(offer.history_from_ms),
        issued.grant.history.lower_bound_ms.0,
        "the offer says where its history begins"
    );
    assert_eq!(
        offer.ends_at_ms, issued.preview.expires_at_ms,
        "the invitation's end is the earlier one here"
    );
    assert!(!told.offers_more && told.shares.is_empty() && !told.shares_more);

    let on_other = RawDevice::connect(&host, &other, &other_record).await;
    let nothing = all_of_it(&on_other).await;
    assert!(
        nothing.offers.is_empty() && nothing.shares.is_empty(),
        "a device the invitation does not name is told nothing of it: {nothing:?}"
    );

    // The same holds for the share it becomes: the device that redeemed it holds it, and the one
    // the invitation never named is still told nothing.
    redeem(&host, &on_named, issued.preview.invitation_id).await;
    let holding = all_of_it(&on_named).await;
    assert_eq!(holding.shares.len(), 1, "the device that redeemed holds it");
    let nothing = all_of_it(&on_other).await;
    assert!(
        nothing.offers.is_empty() && nothing.shares.is_empty(),
        "a device the share is not the grant of is told nothing of it: {nothing:?}"
    );
    on_named.close();
    on_other.close();
    host.stop().await;
}

/// KR-REQ-25.10: redeeming moves an offer to the shares the device holds, with the grant it
/// activated, and the invitation is not offered again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_a_redeemed_offer_becomes_a_share_the_device_holds() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (device, record) = recipient(&host, &owner).await;
    let (session_id, number) = an_open_session(&host);
    let issued = share(&host, session_id, record.device_id).await;
    let connection = RawDevice::connect(&host, &device, &record).await;

    redeem(&host, &connection, issued.preview.invitation_id).await;
    let told = all_of_it(&connection).await;
    assert!(told.offers.is_empty(), "a used invitation is not offered");
    assert_eq!(told.shares.len(), 1);
    let share = &told.shares[0];
    assert_eq!(share.grant.grant_id, issued.grant.grant_id);
    assert_eq!(share.display_number, number);
    assert_eq!(share.grant.recipient_device_id, record.device_id);
    connection.close();
    host.stop().await;
}

/// KR-REQ-25.10: an invitation that was withdrawn, a share that was revoked and an invitation that
/// ran out are no longer told to the device. The run-out is decided on the host's clock, moved by
/// hand, and nothing here waits for time to pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_a_withdrawn_revoked_or_run_out_share_is_no_longer_told() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let wall = MovedWall::new();
    let host = Host::start_on_clocks(&owner, wall.clocks()).await;
    let (device, record) = recipient(&host, &owner).await;
    let connection = RawDevice::connect(&host, &device, &record).await;
    let revoke = |grant_id: GrantId| {
        let host = &host;
        async move {
            host.client()
                .await
                .mutate(
                    Method::GrantRevoke,
                    ActionId::new(kr_ipc::new_uuid()),
                    on_the_host(host),
                    &GrantRevokeParams { grant_id },
                )
                .await
                .expect("the call reaches the daemon")
                .expect("the grant is revoked");
        }
    };

    let (withdrawn_session, _) = an_open_session(&host);
    let withdrawn = share(&host, withdrawn_session, record.device_id).await;
    assert_eq!(all_of_it(&connection).await.offers.len(), 1);
    revoke(withdrawn.grant.grant_id).await;
    assert!(
        all_of_it(&connection).await.offers.is_empty(),
        "a withdrawn invitation is not offered"
    );

    let (revoked_session, _) = an_open_session(&host);
    let revoked = share(&host, revoked_session, record.device_id).await;
    redeem(&host, &connection, revoked.preview.invitation_id).await;
    assert_eq!(all_of_it(&connection).await.shares.len(), 1);
    revoke(revoked.grant.grant_id).await;
    assert!(
        all_of_it(&connection).await.shares.is_empty(),
        "a revoked share is not held"
    );

    let (short_session, _) = an_open_session(&host);
    let short = share_with(
        &host,
        short_session,
        record.device_id,
        RoleSelection::plain(SessionRole::Viewer),
        Some(60_000),
    )
    .await
    .expect("a short share is written");
    let (kept_session, _) = an_open_session(&host);
    let kept = share(&host, kept_session, record.device_id).await;
    let before = all_of_it(&connection).await;
    assert_eq!(before.offers.len(), 2);
    wall.advance(Duration::from_secs(5 * 60));
    let after = all_of_it(&connection).await;
    assert_eq!(
        after
            .offers
            .iter()
            .map(|offer| offer.invitation_id)
            .collect::<Vec<_>>(),
        vec![kept.preview.invitation_id],
        "the invitation that ran out is not offered and the other still is: {:?} {:?}",
        short.preview.invitation_id,
        after
    );
    connection.close();
    host.stop().await;
}

/// KR-REQ-25.10: what is shared about a session that has closed is not told: an offer for it and a
/// share of it are dropped, and the session's number goes with them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_a_closed_sessions_offers_and_shares_are_not_told() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (device, record) = recipient(&host, &owner).await;
    let connection = RawDevice::connect(&host, &device, &record).await;
    let (offered_session, _) = an_open_session(&host);
    let (held_session, _) = an_open_session(&host);
    share(&host, offered_session, record.device_id).await;
    let held_share = share(&host, held_session, record.device_id).await;
    redeem(&host, &connection, held_share.preview.invitation_id).await;
    let before = all_of_it(&connection).await;
    assert_eq!((before.offers.len(), before.shares.len()), (1, 1));

    end_session(&host, offered_session);
    end_session(&host, held_session);
    let after = all_of_it(&connection).await;
    assert!(
        after.offers.is_empty() && after.shares.is_empty(),
        "a closed session is not told of: {after:?}"
    );
    connection.close();
    host.stop().await;
}

/// KR-REQ-18.12: the owner is refused an invitation for a session that has closed, as closed, even
/// when it names a question only the session's worker could preview; and for one that never ran or
/// whose launch failed, as unknown, before the invitation exists: nothing is written for any of
/// them, and the same share of an open session is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_12_a_session_that_is_not_open_is_refused_before_an_invitation_exists() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (_device, record) = recipient(&host, &owner).await;
    let offers = || {
        host.controller()
            .sharing()
            .grants()
            .offers_after(record.device_id, None, 16)
            .expect("the offers are read")
            .len()
    };
    let (closed, _) = an_open_session(&host);
    end_session(&host, closed);
    let (failed, _) = an_open_session(&host);
    fail_session(&host, failed);
    let (open, _) = an_open_session(&host);
    let never_ran = SessionId::new(kr_ipc::new_uuid());
    let names_a_question = RoleSelection {
        named_questions: [QuestionId::new(kr_ipc::new_uuid())].into_iter().collect(),
        ..RoleSelection::plain(SessionRole::Viewer)
    };

    for (session_id, selection, refusal) in [
        (
            closed,
            RoleSelection::plain(SessionRole::Viewer),
            ErrorCode::SessionClosed,
        ),
        (closed, names_a_question, ErrorCode::SessionClosed),
        (
            failed,
            RoleSelection::plain(SessionRole::Viewer),
            ErrorCode::UnknownSession,
        ),
        (
            never_ran,
            RoleSelection::plain(SessionRole::Viewer),
            ErrorCode::UnknownSession,
        ),
    ] {
        let refused = share_with(&host, session_id, record.device_id, selection, None)
            .await
            .expect_err("a session that is not open is not shared");
        assert_eq!(refused.code, refusal, "{refused:?}");
    }
    assert_eq!(offers(), 0, "no invitation was written");

    share(&host, open, record.device_id).await;
    assert_eq!(offers(), 1, "an open session is shared");
    host.stop().await;
}

/// KR-REQ-18.12: the check where the share is written reads the session's reservation again. The
/// request found the session open, is held before its transaction, and the session is recorded as
/// closed while it is held: the write refuses it as closed and no invitation is written. The
/// control is the same request released with the session still open, which is written. (The
/// closure is recorded through a second handle of the registry, as `end_session` does; a daemon
/// records one under its registry's lock, which this request holds from its second look to the
/// write, so what the check covers is a closure recorded between the first look and the second.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_12_a_session_that_closes_while_the_share_waits_takes_no_invitation() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (_device, record) = recipient(&host, &owner).await;
    let offers = || {
        host.controller()
            .sharing()
            .grants()
            .offers_after(record.device_id, None, 16)
            .expect("the offers are read")
            .len()
    };
    let held_share = |session_id: SessionId, mut client: kr_ipc::client::LocalClient| {
        let target = net_support::on_the_session(&host, session_id);
        let selection = RoleSelection::plain(SessionRole::Viewer);
        let params = GrantCreateParams {
            session_id,
            recipient_device_id: record.device_id,
            parent_grant_id: Nullable::null(),
            accepted_notices: AuthorityNotice::for_actions(&selection.actions()),
            selection,
            lifetime_ms: Nullable::null(),
            owner_confirmation: Nullable::null(),
        };
        tokio::spawn(async move {
            client
                .mutate(
                    Method::GrantCreate,
                    ActionId::new(kr_ipc::new_uuid()),
                    target,
                    &params,
                )
                .await
                .expect("the call reaches the daemon")
        })
    };
    let at_the_store = || {
        let (arrived, go) = host.controller().sharing().grants().pause_before_effect();
        let arrived =
            tokio::task::spawn_blocking(move || arrived.recv_timeout(Duration::from_secs(60)));
        (arrived, go)
    };

    let (standing, _) = an_open_session(&host);
    net_support::reach_the_worker_of(&host, standing).await;
    let (arrived, go) = at_the_store();
    let request = held_share(standing, host.client().await);
    arrived
        .await
        .expect("the wait ran")
        .expect("the request is held at the store");
    go.send(()).expect("the request is let go");
    request
        .await
        .expect("the request ran")
        .expect("a session that is still open takes the share");
    assert_eq!(offers(), 1);

    let (ending, _) = an_open_session(&host);
    net_support::reach_the_worker_of(&host, ending).await;
    let (arrived, go) = at_the_store();
    let request = held_share(ending, host.client().await);
    arrived
        .await
        .expect("the wait ran")
        .expect("the request is held at the store");
    end_session(&host, ending);
    go.send(()).expect("the request is let go");
    let refused = request
        .await
        .expect("the request ran")
        .expect_err("a session that closed while the request waited takes no invitation");
    assert_eq!(refused.code, ErrorCode::SessionClosed, "{refused:?}");
    assert_eq!(
        offers(),
        1,
        "no invitation was written for the closed session"
    );
    host.stop().await;
}

/// KR-REQ-25.10: a list longer than a page is read in pages without losing or repeating an entry,
/// though every share was issued at one moment, and an offer that is redeemed between two pages is
/// neither listed twice nor allowed to hide another.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_a_long_list_is_paged_by_its_key_and_survives_a_redemption_between_pages() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (device, record) = recipient(&host, &owner).await;
    let connection = RawDevice::connect(&host, &device, &record).await;
    let (session_id, _) = an_open_session(&host);
    let now_ms = kr_ipc::now_ms().get();

    // Seventy offers, all issued at one moment, so that the order between them is the identifier's.
    let issued: Vec<GrantCreateResult> = (0..70)
        .map(|_| written(&host, session_id, record.device_id, now_ms, 3_600_000))
        .collect();
    let first = all_of_it(&connection).await;
    assert_eq!(first.offers.len(), 64, "a page is at most sixty-four");
    assert!(first.offers_more, "and says that more follow");
    let last = first.offers.last().expect("a last offer");
    let next_key = OfferKey {
        issued_at_ms: last.issued_at_ms,
        invitation_id: last.invitation_id,
    };

    // One offer of the second page is redeemed between the pages, and so is one the first page
    // listed: neither may come back, and no other may be lost.
    let second_page: Vec<InvitationId> = {
        let listed: Vec<InvitationId> = first.offers.iter().map(|o| o.invitation_id).collect();
        issued
            .iter()
            .map(|created| created.preview.invitation_id)
            .filter(|id| !listed.contains(id))
            .collect()
    };
    assert_eq!(second_page.len(), 6);
    redeem(&host, &connection, second_page[0]).await;
    redeem(&host, &connection, first.offers[0].invitation_id).await;
    let second = held(&connection, Some(next_key), None).await;
    let mut seen: Vec<InvitationId> = first.offers.iter().map(|o| o.invitation_id).collect();
    let on_second: Vec<InvitationId> = second.offers.iter().map(|o| o.invitation_id).collect();
    assert!(!second.offers_more, "the second page is the last");
    assert!(
        !on_second.contains(&second_page[0]),
        "an offer redeemed between pages is not listed"
    );
    assert_eq!(on_second.len(), 5, "and the other five of them are");
    seen.extend(on_second);
    for created in &issued {
        let id = created.preview.invitation_id;
        let redeemed = id == second_page[0] || id == first.offers[0].invitation_id;
        assert!(
            seen.contains(&id) || redeemed,
            "no offer is lost between pages"
        );
    }
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), seen.len(), "and none is listed twice");

    // Seventy shares held once the rest are redeemed too, again all issued at one moment.
    for created in &issued {
        if created.preview.invitation_id != second_page[0]
            && created.preview.invitation_id != first.offers[0].invitation_id
        {
            redeem(&host, &connection, created.preview.invitation_id).await;
        }
    }
    let page = held(&connection, None, None).await;
    assert_eq!(page.shares.len(), 64);
    assert!(page.shares_more);
    let last = page.shares.last().expect("a last share");
    let rest = held(
        &connection,
        None,
        Some(ShareKey {
            issued_at_ms: last.issued_at_ms,
            grant_id: last.grant.grant_id,
        }),
    )
    .await;
    assert_eq!(rest.shares.len(), 6, "the 70 shares held are 64 and 6");
    assert!(!rest.shares_more);
    let mut ids: Vec<GrantId> = page
        .shares
        .iter()
        .chain(rest.shares.iter())
        .map(|share| share.grant.grant_id)
        .collect();
    let listed = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), listed, "no share is listed twice");
    connection.close();
    host.stop().await;
}

/// KR-REQ-25.10: a voice grant a device holds is never listed, and the rows a page leaves out do
/// not make the page they were read in look like the last: every share after them is still told.
/// The store is read in chunks of 128 rows, and a chunk whose rows are all left out, a voice grant
/// and shares that have run out among them, must not end the list while rows follow it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_rows_left_out_of_the_first_chunk_do_not_hide_the_shares_after_it() {
    use kr_controller::grants::store::GrantRecord;
    use kr_protocol::grant::GrantExpiry;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::TimestampMs;

    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (device, record) = recipient(&host, &owner).await;
    let connection = RawDevice::connect(&host, &device, &record).await;
    let (session_id, _) = an_open_session(&host);
    let template = share(&host, session_id, record.device_id).await.grant;

    // A hundred and thirty-one rows the store holds as active shares of the session. The first is a
    // voice grant, the next hundred and twenty-seven have run out, and three are told: so the
    // first chunk of 128 rows has nothing to tell, and the three follow it.
    let base = kr_ipc::now_ms().get();
    let mut told = Vec::new();
    for index in 0..131_u64 {
        let mut grant = template.clone();
        grant.grant_id = GrantId::new(kr_ipc::new_uuid());
        if index == 0 {
            grant.actions.insert(ActionRight::VoiceUse);
        } else if index < 128 {
            grant.expiry = GrantExpiry::At {
                expires_at_ms: TimestampMs::new(base - 1),
            };
        } else {
            told.push(grant.grant_id);
        }
        host.controller()
            .sharing()
            .grants()
            .issue(
                &GrantRecord {
                    grant,
                    session_id: Some(session_id),
                    issued_at_ms: base + index,
                    activated_at_ms: Some(base + index),
                    revoked_at_ms: None,
                    revoked_by_parent: None,
                },
                || Ok(()),
            )
            .expect("the row is written");
    }

    let mut listed: Vec<GrantId> = Vec::new();
    let mut after = None;
    loop {
        let page = held(&connection, None, after.take()).await;
        listed.extend(page.shares.iter().map(|share| share.grant.grant_id));
        if !page.shares_more {
            break;
        }
        let last = page.shares.last().expect("a full page has a last share");
        after = Some(ShareKey {
            issued_at_ms: last.issued_at_ms,
            grant_id: last.grant.grant_id,
        });
    }
    listed.sort();
    told.sort();
    assert_eq!(
        listed, told,
        "the three shares after the first chunk are told, and nothing else is"
    );
    connection.close();
    host.stop().await;
}

/// KR-REQ-25.10: the end a device is told is the earlier of the share's and its own pairing's,
/// for an offer and for a share it holds, so a share written before the host refused one that
/// outlasts the pairing is told with the end it will have.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_10_the_end_told_is_the_earlier_of_the_share_and_the_pairing() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (device, record) = recipient_ending_in(&host, &owner, Duration::from_secs(30 * 60)).await;
    let pairing_ends = match record.grant.expiry {
        kr_protocol::grant::GrantExpiry::At { expires_at_ms } => expires_at_ms,
        kr_protocol::grant::GrantExpiry::Never => panic!("this pairing ends"),
    };
    let (offered_session, _) = an_open_session(&host);
    let (held_session, _) = an_open_session(&host);
    let now_ms = kr_ipc::now_ms().get();
    written(&host, offered_session, record.device_id, now_ms, 3_600_000);
    let held_share = written(&host, held_session, record.device_id, now_ms, 3_600_000);
    let connection = RawDevice::connect(&host, &device, &record).await;
    redeem(&host, &connection, held_share.preview.invitation_id).await;

    let told = all_of_it(&connection).await;
    assert_eq!(told.offers.len(), 1);
    assert_eq!(told.offers[0].ends_at_ms, pairing_ends);
    assert_eq!(told.shares.len(), 1);
    assert_eq!(told.shares[0].ends_at_ms, Nullable::some(pairing_ends));
    connection.close();
    host.stop().await;
}

/// How `session_id` closed, as the daemon records it.
fn closed(session_id: SessionId) -> ClosureRecord {
    ClosureRecord {
        session_id,
        session_epoch: SessionEpoch::V1,
        reason: ClosureReason::CloseRequested,
        root_exit_code: Nullable::null(),
        root_signal: Nullable::null(),
        terminated: Vec::new(),
        surviving: Vec::new(),
        ownership_coverage: OwnershipCoverage::Complete,
        durability: Durability::Durable,
        closed_at_ms: kr_ipc::now_ms(),
    }
}

/// What the person at this machine is told of the grants over `session_id`, the resolved ones
/// included.
async fn issued_over(host: &Host, session_id: SessionId) -> Vec<GrantSummary> {
    host.client()
        .await
        .request(
            Method::GrantList,
            &GrantListParams {
                session_id: Nullable::some(session_id),
                include_resolved: true,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the owner's listing is answered")
        .to_typed::<GrantListResult>()
        .expect("decodes")
        .grants
}

/// The person at this machine revokes `grant_id`, and is told the revision and the workers.
async fn revoke_as_issuer(host: &Host, grant_id: GrantId) -> RevocationResult {
    host.client()
        .await
        .mutate(
            Method::GrantRevoke,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host(host),
            &GrantRevokeParams { grant_id },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the revocation is answered")
        .to_typed()
        .expect("decodes")
}

/// KR-REQ-18.14: a session that closes withdraws the invitations still waiting over it, so the
/// issuer is told they are withdrawn and no device can redeem one. An invitation over a session
/// that is still open is left as it was. The issuer's own withdrawal of a waiting invitation, and
/// its repeat of a withdrawal the close made, are answered with the revision in force and the
/// workers' completion.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_14_a_session_that_closes_withdraws_the_invitations_waiting_over_it() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (device, record) = recipient(&host, &owner).await;
    let connection = RawDevice::connect(&host, &device, &record).await;
    let (closing, _) = an_open_session(&host);
    let (staying, _) = an_open_session(&host);
    let waiting = share(&host, closing, record.device_id).await;
    let kept = share(&host, staying, record.device_id).await;
    let states = |grants: &[GrantSummary]| {
        grants
            .iter()
            .map(|summary| summary.state)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        states(&issued_over(&host, closing).await),
        [GrantState::Pending]
    );

    let revision_before = host
        .controller()
        .authority_revision()
        .await
        .expect("a revision");

    host.controller()
        .retire(&closed(closing))
        .await
        .expect("the session closes");

    // The invitation was never in force, so withdrawing it takes nothing away from anybody: the
    // authority revision stays and no fence is owed.
    assert_eq!(
        host.controller()
            .authority_revision()
            .await
            .expect("a revision"),
        revision_before
    );
    assert!(
        host.controller()
            .sharing()
            .grants()
            .fence_owed()
            .expect("the debt is read")
            .is_empty()
    );

    let withdrawn = issued_over(&host, closing).await;
    assert_eq!(states(&withdrawn), [GrantState::Revoked], "{withdrawn:?}");
    assert!(withdrawn[0].revoked_at_ms.is_present());
    assert_eq!(
        states(&issued_over(&host, staying).await),
        [GrantState::Pending],
        "an invitation over a session that is open is left as it was"
    );
    let refused = connection
        .mutate(
            Method::GrantRedeem,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host(&host),
            &GrantRedeemParams {
                invitation_id: waiting.preview.invitation_id,
            },
        )
        .await
        .expect_err("an invitation over a closed session is not redeemed");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("withdrawn"), "{refused:?}");

    // The issuer who asks for a withdrawal the close already made finds the work done, and is told
    // the revision in force and where the workers stand.
    let revision = host
        .controller()
        .authority_revision()
        .await
        .expect("a revision");
    let repeated = revoke_as_issuer(&host, waiting.grant.grant_id).await;
    assert_eq!(repeated.revoked_grants_total.get(), 0);
    assert_eq!(repeated.authority_revision, revision);
    assert!(repeated.barrier.holds());

    // And withdrawing one that waits over an open session states the same.
    let own = revoke_as_issuer(&host, kept.grant.grant_id).await;
    assert_eq!(own.revoked_grants_total.get(), 1);
    assert!(
        own.revoked_grants
            .iter()
            .any(|id| *id == kept.grant.grant_id)
    );
    assert_eq!(
        own.authority_revision,
        host.controller()
            .authority_revision()
            .await
            .expect("a revision")
    );
    assert!(own.barrier.holds());
    connection.close();
    host.stop().await;
}

/// KR-REQ-18.13: an invitation that ran out before its session closed stays run out: the close
/// withdraws what was still waiting and leaves what had ended as it ended, so the issuer is told
/// `expired` and a device that redeems it is told so in the host's words.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_13_a_session_that_closes_leaves_an_invitation_that_ran_out_as_it_ended() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let wall = MovedWall::new();
    let host = Host::start_on_clocks(&owner, wall.clocks()).await;
    let (device, record) = recipient(&host, &owner).await;
    let connection = RawDevice::connect(&host, &device, &record).await;
    let (session, _) = an_open_session(&host);
    let short = share_with(
        &host,
        session,
        record.device_id,
        RoleSelection::plain(SessionRole::Viewer),
        Some(60_000),
    )
    .await
    .expect("a short share is written");
    wall.advance(Duration::from_secs(5 * 60));

    host.controller()
        .retire(&closed(session))
        .await
        .expect("the session closes");

    let ended = issued_over(&host, session).await;
    assert_eq!(
        ended
            .iter()
            .map(|summary| summary.state)
            .collect::<Vec<_>>(),
        [GrantState::Expired],
        "{ended:?}"
    );
    let refused = connection
        .mutate(
            Method::GrantRedeem,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host(&host),
            &GrantRedeemParams {
                invitation_id: short.preview.invitation_id,
            },
        )
        .await
        .expect_err("an invitation that ran out is not redeemed");
    assert!(refused.message.contains("expired"), "{refused:?}");
    connection.close();
    host.stop().await;
}

/// KR-REQ-18.13: an invitation that ran out on the host's continuous clock, while the wall clock
/// still reads it as running, has ended too, and a close leaves it as it ended: a device that
/// redeems it is told it ran out and not that it was withdrawn. The continuous clock is moved by
/// hand, past the invitation's end, and the wall clock is not moved, so the host distrusts its
/// clock and cannot show the invitation in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_13_a_session_that_closes_leaves_an_invitation_that_ran_out_on_the_continuous_clock()
 {
    let owner = DeviceKeys::generate().expect("owner keys");
    let continuous = kr_transport::clock::ManualClock::new();
    let mut clocks = MovedWall::new().clocks();
    clocks.continuous = std::sync::Arc::new(continuous.clone());
    let host = Host::start_on_clocks(&owner, clocks).await;
    let (device, record) = recipient(&host, &owner).await;
    let (session, _) = an_open_session(&host);
    let short = share_with(
        &host,
        session,
        record.device_id,
        RoleSelection::plain(SessionRole::Viewer),
        Some(60_000),
    )
    .await
    .expect("a short share is written");
    continuous.advance(Duration::from_secs(5 * 60));

    host.controller()
        .retire(&closed(session))
        .await
        .expect("the session closes");

    let connection = RawDevice::connect(&host, &device, &record).await;
    let refused = connection
        .mutate(
            Method::GrantRedeem,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host(&host),
            &GrantRedeemParams {
                invitation_id: short.preview.invitation_id,
            },
        )
        .await
        .expect_err("an invitation that ran out is not redeemed");
    assert!(refused.message.contains("expired"), "{refused:?}");
    assert!(!refused.message.contains("withdrawn"), "{refused:?}");
    connection.close();
    host.stop().await;
}

/// How long the share of [`AnchoredShare`] lasts: a week, so that the rate allowance (a reading
/// credits a minute less than the week that passes) leaves the wall clock room to lag by seconds.
const SHARE_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// A host whose two clocks only the suite moves, a device connected to it, and a share over an
/// open session that the device has been shown, so that the host has anchored the share's grant
/// on the continuous clock while that clock is trusted.
///
/// The wall clock is fixed: it reads what the suite last set and the time the machine runs on
/// adds nothing to it, so a case that moves the clocks decides every reading of them whatever
/// pause the machine takes between its steps.
struct AnchoredShare {
    host: Host,
    continuous: kr_transport::clock::ManualClock,
    wall: std::sync::Arc<std::sync::atomic::AtomicU64>,
    device: Device,
    record: DeviceRecord,
    connection: RawDevice,
    session: SessionId,
    share: GrantCreateResult,
}

impl AnchoredShare {
    async fn start() -> Self {
        let owner = DeviceKeys::generate().expect("owner keys");
        let continuous = kr_transport::clock::ManualClock::new();
        let wall = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(kr_ipc::now_ms().get()));
        let host = Host::start_on_clocks(
            &owner,
            kr_controller::service::Clocks {
                continuous: std::sync::Arc::new(continuous.clone()),
                wall: kr_controller::service::WallClock::from_fn({
                    let wall = std::sync::Arc::clone(&wall);
                    move || wall.load(std::sync::atomic::Ordering::SeqCst)
                }),
            },
        )
        .await;
        // The device's own pairing outlasts the move the cases make.
        let (device, record) =
            recipient_ending_in(&host, &owner, SHARE_LIFETIME + SHARE_LIFETIME).await;
        let connection = RawDevice::connect(&host, &device, &record).await;
        let (session, _) = an_open_session(&host);
        let share = share_with(
            &host,
            session,
            record.device_id,
            RoleSelection::plain(SessionRole::Viewer),
            Some(u64::try_from(SHARE_LIFETIME.as_millis()).expect("a lifetime in milliseconds")),
        )
        .await
        .expect("a long share is written");
        // The device asks what is offered to it, and the host anchors the offer's grant on the
        // continuous clock while that clock is trusted.
        assert_eq!(all_of_it(&connection).await.offers.len(), 1);
        Self {
            host,
            continuous,
            wall,
            device,
            record,
            connection,
            session,
            share,
        }
    }

    /// Where the host's wall clock stands now, in UTC milliseconds.
    fn utc_ms(&self) -> u64 {
        self.wall.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// When the share's invitation expires, in UTC milliseconds.
    fn expires_at_ms(&self) -> u64 {
        self.share.preview.expires_at_ms.get()
    }

    /// Moves both clocks where no reader of the daemon reads: one that read between the two steps
    /// would pair the continuous clock as it is with UTC as it was, and the host would keep that
    /// as a clock that went backwards. UTC lags the continuous clock by `lag`, which a wall clock
    /// may by up to the rate allowance and the tolerance.
    fn move_both(&self, by: Duration, lag: Duration) {
        kr_controller::testing::while_no_reader_of_the_clocks_reads(self.host.controller(), || {
            self.continuous.advance(by);
            self.wall.fetch_add(
                u64::try_from((by - lag).as_millis()).expect("a span in milliseconds"),
                std::sync::atomic::Ordering::SeqCst,
            );
        });
    }

    /// Redeems the share's invitation on a connection of its own, which the host refuses as run
    /// out and not as withdrawn. The connection the share was shown on is a window older than the
    /// moves.
    async fn redeem_is_refused_as_run_out(&self) {
        let connection = RawDevice::connect(&self.host, &self.device, &self.record).await;
        let refused = connection
            .mutate(
                Method::GrantRedeem,
                ActionId::new(kr_ipc::new_uuid()),
                on_the_host(&self.host),
                &GrantRedeemParams {
                    invitation_id: self.share.preview.invitation_id,
                },
            )
            .await
            .expect_err("an invitation that ran out is not redeemed");
        assert!(refused.message.contains("expired"), "{refused:?}");
        assert!(!refused.message.contains("withdrawn"), "{refused:?}");
        connection.close();
    }

    async fn end(self) {
        self.connection.close();
        self.host.stop().await;
    }
}

/// KR-REQ-18.13: the same for an invitation whose grant the host had anchored on the continuous
/// clock while the clock was trusted, which then ran out there while the floor stays before its
/// expiry: the close finds the end and writes it down, and leaves the invitation, so the device is
/// told it ran out. The continuous clock goes one millisecond past the anchor, the least that ends
/// it. Both clocks are fixed after the move, so every reading finds the figures below whatever
/// pause the machine takes: UTC lags the continuous clock by more than the rate allowance and
/// less than that and the tolerance, and the floor a reading projects from the last anchor falls
/// short of the time moved by the allowance, so both stay before the invitation's expiry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_13_a_close_writes_down_the_end_of_an_anchored_invitation_and_leaves_it() {
    const LAG: Duration = Duration::from_secs(40);
    let anchored = AnchoredShare::start().await;
    // The grant was anchored with the wall clock where it stands: its anchor lasts until the
    // invitation's expiry.
    let moved_ms = anchored.expires_at_ms() - anchored.utc_ms() + 1;
    let lag_ms = u64::try_from(LAG.as_millis()).expect("a lag in milliseconds");
    assert!(
        anchored.utc_ms() + moved_ms - lag_ms < anchored.expires_at_ms(),
        "UTC after the move stays before the invitation's expiry"
    );
    assert!(
        anchored.utc_ms() + kr_ipc::clock::credited(moved_ms) < anchored.expires_at_ms(),
        "the floor a reading projects stays before the invitation's expiry"
    );
    assert!(
        lag_ms < moved_ms - kr_ipc::clock::credited(moved_ms) + 5_000,
        "UTC lags by what a wall clock may"
    );
    anchored.move_both(Duration::from_millis(moved_ms), LAG);

    anchored
        .host
        .controller()
        .retire(&closed(anchored.session))
        .await
        .expect("the session closes");

    let grants = anchored.host.controller().sharing().grants();
    assert!(
        grants
            .grant_expired_at(anchored.share.grant.grant_id)
            .expect("the end is read")
            .is_some(),
        "the close found the invitation's end and wrote it down"
    );
    anchored.redeem_is_refused_as_run_out().await;
    anchored.end().await;
}

/// KR-REQ-18.13: an invitation whose expiry the host's floor has passed has ended by itself, and a
/// close leaves it as it ended and writes no end for its grant: the floor on record proves the
/// end, and a device that redeems the invitation is told it ran out and not that it was withdrawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_13_a_close_writes_no_end_for_an_invitation_the_floor_has_passed() {
    let anchored = AnchoredShare::start().await;
    // Both clocks go ten seconds past the invitation's expiry, UTC lagging by three: the wall
    // clock is fixed after the move, so the floor stays past the expiry however long the machine
    // pauses.
    let moved_ms = anchored.expires_at_ms() - anchored.utc_ms() + 10_000;
    anchored.move_both(Duration::from_millis(moved_ms), Duration::from_secs(3));
    assert!(
        anchored.utc_ms() >= anchored.expires_at_ms(),
        "UTC is past the invitation's expiry"
    );

    anchored
        .host
        .controller()
        .retire(&closed(anchored.session))
        .await
        .expect("the session closes");

    let ended = issued_over(&anchored.host, anchored.session).await;
    assert_eq!(
        ended
            .iter()
            .map(|summary| summary.state)
            .collect::<Vec<_>>(),
        [GrantState::Expired],
        "{ended:?}"
    );
    let grants = anchored.host.controller().sharing().grants();
    assert!(
        grants
            .grant_expired_at(anchored.share.grant.grant_id)
            .expect("the end is read")
            .is_none(),
        "the floor proves the invitation's end, so the close wrote none for its grant"
    );
    anchored.redeem_is_refused_as_run_out().await;
    anchored.end().await;
}

/// KR-REQ-18.13: a request that finds an invitation's end between the close's reading of it and
/// its withdrawal has answered that the invitation ran out, and the withdrawal then leaves it as
/// it ended. The request is stood in for by writing down the end, as a redeem does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_13_a_withdrawal_leaves_an_invitation_whose_end_was_found_since_it_was_read() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (_device, record) = recipient(&host, &owner).await;
    let (session, _) = an_open_session(&host);
    let waiting = share(&host, session, record.device_id).await;
    let (other, _) = an_open_session(&host);
    let untouched = share(&host, other, record.device_id).await;
    let grants = host.controller().sharing().grants();
    let now_ms = kr_ipc::now_ms().get();
    let sessions = std::collections::BTreeSet::from([session, other]);

    let read = grants
        .waiting_invitations(&sessions, now_ms)
        .expect("the waiting invitations are read");
    assert_eq!(read.len(), 2);
    // A redeem finds the end of the first between the reading and the withdrawal.
    grants
        .record_grant_expiry(waiting.grant.grant_id, now_ms)
        .expect("the end is written down");
    let ids: Vec<GrantId> = read.iter().map(|record| record.grant.grant_id).collect();

    let withdrawn = grants
        .withdraw_waiting_grants(&ids, now_ms)
        .expect("the withdrawal runs");

    assert_eq!(withdrawn, [untouched.grant.grant_id]);
    let states = |grants: &[GrantSummary]| grants.iter().map(|g| g.state).collect::<Vec<_>>();
    // Not withdrawn: the grant is not revoked and its invitation is not cancelled. The end the
    // redeem wrote down stands, so the issuer's list says it ended and not that it still waits.
    assert_eq!(
        states(&issued_over(&host, session).await),
        [GrantState::Expired]
    );
    let kept = grants
        .invitation(waiting.preview.invitation_id)
        .expect("the invitation is read")
        .expect("the invitation is held");
    assert_eq!(kept.state, kr_protocol::sharing::InvitationState::Open);
    assert_eq!(
        states(&issued_over(&host, other).await),
        [GrantState::Revoked]
    );
    host.stop().await;
}

/// KR-REQ-18.13: a redeem that finds an invitation's end on the wall clock between the close's
/// reading of the waiting invitations and its withdrawal has answered that it ran out, and the
/// withdrawal leaves it so: the issuer is told `expired` and not `revoked`. The wall clock is moved
/// by hand past the end after the reading, and the withdrawal is handed the time of the reading.
/// The withdrawal holds off for more than one reason here (the end the redeem wrote down, the
/// invitation it marked, the wall clock); the case before it isolates the wall clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_13_a_withdrawal_leaves_an_invitation_a_redeem_found_run_out_since_it_was_read() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let wall = MovedWall::new();
    let host = Host::start_on_clocks(&owner, wall.clocks()).await;
    let (device, record) = recipient(&host, &owner).await;
    let connection = RawDevice::connect(&host, &device, &record).await;
    let (session, _) = an_open_session(&host);
    let short = share_with(
        &host,
        session,
        record.device_id,
        RoleSelection::plain(SessionRole::Viewer),
        Some(60_000),
    )
    .await
    .expect("a short share is written");
    let grants = host.controller().sharing().grants();
    let read_at = wall.now_ms();
    let read = grants
        .waiting_invitations(&std::collections::BTreeSet::from([session]), read_at)
        .expect("the waiting invitations are read");
    assert_eq!(read.len(), 1);
    wall.advance(Duration::from_secs(5 * 60));
    connection
        .mutate(
            Method::GrantRedeem,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_host(&host),
            &GrantRedeemParams {
                invitation_id: short.preview.invitation_id,
            },
        )
        .await
        .expect_err("an invitation that ran out is not redeemed");

    let ids: Vec<GrantId> = read.iter().map(|record| record.grant.grant_id).collect();
    let withdrawn = grants
        .withdraw_waiting_grants(&ids, read_at)
        .expect("the withdrawal runs");

    assert!(withdrawn.is_empty(), "{withdrawn:?}");
    let ended = issued_over(&host, session).await;
    assert_eq!(
        ended
            .iter()
            .map(|summary| summary.state)
            .collect::<Vec<_>>(),
        [GrantState::Expired],
        "{ended:?}"
    );
    connection.close();
    host.stop().await;
}

/// KR-REQ-18.13: the withdrawal decides the wall clock at its own reading, under the host's floor,
/// and not at the close's earlier reading: an invitation whose end comes between the two has ended,
/// and the withdrawal leaves it so, whether or not any request has asked about it. The wall clock
/// is moved by hand past the end after the reading, and the withdrawal is handed the time of the
/// reading.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_13_a_withdrawal_decides_the_wall_clock_at_its_own_reading() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let wall = MovedWall::new();
    let host = Host::start_on_clocks(&owner, wall.clocks()).await;
    let (_device, record) = recipient(&host, &owner).await;
    let (session, _) = an_open_session(&host);
    share_with(
        &host,
        session,
        record.device_id,
        RoleSelection::plain(SessionRole::Viewer),
        Some(60_000),
    )
    .await
    .expect("a short share is written");
    let grants = host.controller().sharing().grants();
    let read_at = wall.now_ms();
    let read = grants
        .waiting_invitations(&std::collections::BTreeSet::from([session]), read_at)
        .expect("the waiting invitations are read");
    assert_eq!(read.len(), 1);
    wall.advance(Duration::from_secs(5 * 60));

    let ids: Vec<GrantId> = read.iter().map(|record| record.grant.grant_id).collect();
    let withdrawn = grants
        .withdraw_waiting_grants(&ids, read_at)
        .expect("the withdrawal runs");

    assert!(withdrawn.is_empty(), "{withdrawn:?}");
    let ended = issued_over(&host, session).await;
    assert_eq!(
        ended
            .iter()
            .map(|summary| summary.state)
            .collect::<Vec<_>>(),
        [GrantState::Expired],
        "{ended:?}"
    );
    host.stop().await;
}

/// KR-REQ-18.14: a daemon that starts and finds a session closed while it was down, or one whose
/// launch failed, with an invitation still waiting over it, withdraws the invitation before it
/// serves, and leaves the invitation over a session that is still open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_18_14_a_daemon_that_finds_a_session_closed_withdraws_the_invitations_over_it() {
    use kr_controller::registry::Registry;

    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let (_device, record) = recipient(&host, &owner).await;
    let (closing, _) = an_open_session(&host);
    let (failing, _) = an_open_session(&host);
    let (staying, _) = an_open_session(&host);
    share(&host, closing, record.device_id).await;
    share(&host, failing, record.device_id).await;
    share(&host, staying, record.device_id).await;
    // A launch that fails after the invitation was written is no closure, and its invitation is
    // as unusable as a closed session's.
    net_support::fail_session(&host, failing);

    let stopped = host.shut_down().await;
    let mut registry = Registry::open(
        stopped.tree().environment().registry_database(),
        stopped.tree().environment_id(),
    )
    .expect("the registry opens while the daemon is down");
    registry
        .record_closure(&closed(closing))
        .expect("the session closed while the daemon was down");
    drop(registry);
    let settings = stopped.settings().clone();
    let host = stopped.start(settings).await;

    let states = |grants: Vec<GrantSummary>| grants.iter().map(|g| g.state).collect::<Vec<_>>();
    assert_eq!(
        states(issued_over(&host, closing).await),
        [GrantState::Revoked]
    );
    assert_eq!(
        states(issued_over(&host, failing).await),
        [GrantState::Revoked]
    );
    assert_eq!(
        states(issued_over(&host, staying).await),
        [GrantState::Pending]
    );
    host.stop().await;
}
