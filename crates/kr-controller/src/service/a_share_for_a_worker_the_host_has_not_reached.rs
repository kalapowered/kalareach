//! A share of a session whose worker this daemon has not reached.
//!
//! A share is issued only for a session whose worker the daemon's directory holds: the worker has
//! proved itself live to this run, so every text the share can admit was stamped by a process of
//! this boot. A session that the registry holds open and the directory does not is refused as an
//! unknown session, whatever the share names, and nothing is written for it.

use kr_protocol::envelope::{ActionTarget, MutationRequest, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, ActionWindowId, ActorId, DeviceId, RequestId, SessionEpoch};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::scalars::{DurationMs, Nullable, Uuid};
use kr_protocol::sharing::{AuthorityNotice, GrantCreateParams, RoleSelection, SessionRole};

use super::a_close_a_worker_never_answers as fake;
use super::a_voice_grant_on_the_floor::paired;
use super::authority_changes::{AuthorityCaller, reservation_is_open};
use crate::error::ControllerError;
use crate::registry::LaunchPhase;

/// The local owner's `grant.create` of the world's session to `to`, a viewer's share naming
/// nothing, as action `action`.
fn viewer_share(world: &fake::Silent, to: DeviceId, action: u8) -> MutationRequest {
    let selection = RoleSelection::plain(SessionRole::Viewer);
    let params = GrantCreateParams {
        session_id: world.session_id,
        recipient_device_id: to,
        parent_grant_id: Nullable::null(),
        accepted_notices: AuthorityNotice::for_actions(&selection.actions()),
        selection,
        lifetime_ms: Nullable::null(),
        owner_confirmation: Nullable::null(),
    };
    MutationRequest {
        request_id: RequestId::new(1),
        method: Method::GrantCreate.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(Uuid::from_bytes([action; 16])),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id: world.environment_id,
            session_id: Nullable::some(world.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        },
        expected: ParamsValue::empty(),
        action_window_id: ActionWindowId::new("local:test").expect("a window"),
        requested_ttl_ms: DurationMs::new(30_000),
        params: ParamsValue::from_typed(&params).expect("encodes"),
    }
}

/// Performs a share as the local owner, and returns its answer.
async fn issued(
    world: &fake::Silent,
    mutation: &MutationRequest,
) -> Result<ParamsValue, ControllerError> {
    let carried = fake::admission(&world.controller, world.accepted).await;
    world
        .controller
        .authority_change(
            &ActorId::new("local:test").expect("a principal"),
            AuthorityCaller::Owner,
            mutation,
            Method::GrantCreate,
            carried,
        )
        .await
        .into_answer_for_test()
}

/// How many grants the daemon holds.
fn grants_written(world: &fake::Silent) -> usize {
    world
        .controller
        .sharing()
        .grants()
        .records()
        .expect("the grants read")
        .len()
}

/// A share is issued for a session whose worker the daemon holds, and refused as an unknown session
/// once the daemon does not hold it, while the registry still holds the session open: the refusal
/// is the directory's, not the registry's, and no grant is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_is_refused_for_a_session_whose_worker_the_daemon_has_not_reached() {
    let world = fake::fake_world_open(|listener, identity, endpoint_text| {
        fake::serve_fake_worker(
            listener,
            identity,
            endpoint_text,
            None,
            ErrorCode::ResourceUnavailable,
        )
    })
    .await;
    fake::acknowledged(&world.controller, world.session_id);
    let device = paired(&world.controller, 1, None).device_id;

    // The control: the worker is in the directory, and the share is issued.
    issued(&world, &viewer_share(&world, device, 0x81))
        .await
        .expect("a share of a session whose worker is in the directory is issued");
    assert_eq!(grants_written(&world), 1);

    // The daemon no longer holds the worker, and nothing else changes.
    world
        .controller
        .directory
        .lock()
        .await
        .remove(world.session_id);
    {
        let registry = world.controller.registry.lock().await;
        let reservation = registry
            .reservation_for_session(world.session_id)
            .expect("the registry reads")
            .expect("the session has a reservation");
        assert!(
            reservation_is_open(&reservation),
            "the registry still holds the session open"
        );
    }
    let refused = issued(&world, &viewer_share(&world, device, 0x82))
        .await
        .expect_err("a session whose worker is not in the directory is not shared");
    assert_eq!(refused.code(), ErrorCode::UnknownSession, "{refused}");
    assert_eq!(grants_written(&world), 1, "and no grant is written for it");
}

/// A session that has closed is refused as closed, whether the daemon holds its worker or not: the
/// registry's answer comes before the directory's. A closed session's worker leaves the directory
/// as its closure finishes, so a share can meet the closed session while its worker is still held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_of_a_closed_session_is_refused_as_closed_whether_or_not_its_worker_is_held() {
    for worker_is_held in [true, false] {
        let world = fake::fake_world_open(|listener, identity, endpoint_text| {
            fake::serve_fake_worker(
                listener,
                identity,
                endpoint_text,
                None,
                ErrorCode::ResourceUnavailable,
            )
        })
        .await;
        fake::acknowledged(&world.controller, world.session_id);
        let device = paired(&world.controller, 1, None).device_id;

        if !worker_is_held {
            world
                .controller
                .directory
                .lock()
                .await
                .remove(world.session_id);
        }
        {
            let mut registry = world.controller.registry.lock().await;
            let reservation = registry
                .reservation_for_session(world.session_id)
                .expect("the registry reads")
                .expect("the session has a reservation");
            registry
                .set_phase(reservation.reservation_id, LaunchPhase::Closed)
                .expect("the session is closed");
        }
        let refused = issued(&world, &viewer_share(&world, device, 0x83))
            .await
            .expect_err("a closed session is not shared");
        assert_eq!(
            refused.code(),
            ErrorCode::SessionClosed,
            "worker held: {worker_is_held}: {refused}"
        );
        assert_eq!(
            grants_written(&world),
            0,
            "and no grant is written for it, worker held: {worker_is_held}"
        );
    }
}
