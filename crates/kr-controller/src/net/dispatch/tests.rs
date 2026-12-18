use kr_protocol::attachment::{AttachMode, AttachmentCapability, SessionAttachParams};
use kr_protocol::envelope::{ActionTarget, MutationRequest, ParamsValue};
use kr_protocol::ids::{
    ActionId, ActionWindowId, EnvironmentId, RequestId, SessionEpoch, SessionId,
};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::scalars::{CanonicalSet, Nullable, Uuid};

fn attach(claim_geometry: bool, requested: &[AttachmentCapability]) -> MutationRequest {
    let session_id = SessionId::new(Uuid::from_bytes([3; 16]));
    MutationRequest {
        request_id: RequestId::new(1),
        method: Method::SessionAttach.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(Uuid::from_bytes([4; 16])),
        target: ActionTarget {
            environment_id: EnvironmentId::new(Uuid::from_bytes([5; 16])),
            session_id: Nullable::some(session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        },
        params: ParamsValue::from_typed(&SessionAttachParams {
            session_id,
            mode: AttachMode::Terminal,
            claim_geometry,
            dimensions: Nullable::null(),
            terminal_profile_id: Nullable::null(),
            requested: requested.iter().copied().collect(),
        })
        .expect("encodes"),
        grant_id: Nullable::null(),
        expected: ParamsValue::from_typed(&std::collections::BTreeMap::<String, u64>::new())
            .expect("encodes"),
        action_window_id: ActionWindowId::new("window").expect("a window identifier"),
        requested_ttl_ms: kr_protocol::limits::DEFAULT_MUTATION_TTL,
    }
}

/// KR-REQ-08.68: registering a claim is what needs the geometry right, and asking is not
/// registering.
#[test]
fn a_requested_capability_is_not_a_geometry_claim() {
    assert!(
        super::decision::claims_geometry(&attach(true, &[])),
        "the flag that registers a claim is a claim"
    );
    assert!(
        !super::decision::claims_geometry(&attach(false, &[AttachmentCapability::Geometry])),
        "asking for the capability is a request the host intersects, not a claim"
    );
    assert!(
        !super::decision::claims_geometry(&attach(
            false,
            &[
                AttachmentCapability::ObserveTerminal,
                AttachmentCapability::Input
            ]
        )),
        "and an ordinary observing attachment claims nothing"
    );
}

/// No frame a worker receives carries a voice right, whichever way work reaches it. A voice
/// grant's withdrawal owes a fence only while a close forwarded under it can still run, and
/// that close carries the right to close and no voice right. The device's pairing grant carries
/// every right, `voice.use` included, and it holds a live voice grant; its session's worker
/// records every frame it is sent and refuses each.
///
/// - Every method this door decides for it (`check_grant`, the decision a forwarded mutation's
///   rights are cut from) carries `voice.use` only when the method requires it, and each such
///   method is a voice method the daemon serves itself.
/// - Its forwarded mutation and its close, sent through the door's own `mutate`, reach the
///   worker carrying exactly the rights decided for them, and a local close carries none.
/// - Both builders of a forwarded mutation, the proxy link and the local client, refuse a set
///   that holds `voice.use` before anything is sent, and a frame built under another name and
///   written straight to a link is not encoded.
/// - Every voice effect is performed here or not at all: the one the daemon performs, a
///   session read, succeeds and reaches the worker as the daemon's own request, which carries
///   no rights. A close asked for by voice needs the connection the delegation arrived on, which
///   this admission has none of, and reaches no worker here; the frame it sends where it does is
///   the one `a_confirmed_close_closes_the_session_once` reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_frame_a_worker_receives_carries_a_voice_right() {
    use std::sync::Arc;

    use kr_protocol::actor::ActorIngress;
    use kr_protocol::authority::RequiredAuthority;
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::voice::VoiceAction;

    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = Arc::default();
    let world = fake::fake_worker(Some(Arc::clone(&recorded))).await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let revision = controller.policy().authority_revision();

    // A device paired under `actions`, holding a live voice grant of its own.
    let pair = |byte: u8, actions: kr_protocol::scalars::CanonicalSet<ActionRight>| {
        let (mut paired, _) =
            crate::service::net::tests::granted(kr_protocol::grant::GrantExpiry::Never, revision);
        paired.actions = actions;
        let device = crate::service::net::devices::DeviceRecord {
            device_id: paired.recipient_device_id,
            endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([byte; 32]),
            device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
            authorisation: kr_protocol::scalars::AuthorisationKey::from_bytes([byte; 32]),
            stored_envelope: None,
            notification_preview: None,
            device_name: kr_protocol::pairing::DeviceName::new("A phone").expect("a name"),
            platform: kr_protocol::pairing::DevicePlatform::Ios,
            grant: paired.clone(),
            paired_at_ms: kr_protocol::scalars::TimestampMs::new(1),
            revoked_at_ms: None,
            committed_invitation_id: None,
            expired_at_ms: None,
        };
        controller.devices().commit(&device).expect("paired");
        let voice_grant = kr_protocol::grant::Grant {
            grant_id: kr_protocol::ids::GrantId::new(kr_ipc::new_uuid()),
            issuer_device_id: controller.sharing().host_device_id(),
            actions: [ActionRight::VoiceUse, ActionRight::SessionView]
                .into_iter()
                .collect(),
            ..paired
        };
        controller
            .sharing()
            .grants()
            .issue(
                &crate::grants::GrantRecord {
                    grant: voice_grant.clone(),
                    session_id: None,
                    issued_at_ms: 1,
                    activated_at_ms: Some(1),
                    revoked_at_ms: None,
                    revoked_by_parent: None,
                },
                || Ok(()),
            )
            .expect("a live voice grant");
        (device, voice_grant)
    };
    // For the door, a pairing grant that carries every right, `voice.use` included.
    let (device, _) = pair(7, ActionRight::ALL.iter().copied().collect());
    // For the voice module, whose ordinary authority is a grant that carries no voice right.
    let (voice_device, voice_grant) = pair(
        8,
        ActionRight::ALL
            .iter()
            .copied()
            .filter(|right| *right != ActionRight::VoiceUse)
            .collect(),
    );
    let connection = super::RemoteConnection::for_test(controller, device.clone());

    // Every method, as this door decides it.
    let mut decided_with_voice = 0;
    for method in Method::ALL {
        let entry = method.entry();
        if !entry.ingress.contains(&ActorIngress::PairedDevice) {
            continue;
        }
        let Ok(decision) = connection
            .ask(Some(world.session_id), entry, false)
            .map(|asked| asked.decision)
        else {
            continue;
        };
        if decision
            .decided
            .permitted
            .rights
            .contains(&ActionRight::VoiceUse)
        {
            decided_with_voice += 1;
            assert!(
                entry.required_rights.iter().any(|required| matches!(
                    required.authority,
                    RequiredAuthority::Right {
                        right: ActionRight::VoiceUse
                    }
                )),
                "{method:?} is decided with voice.use although it does not require it"
            );
            assert!(
                crate::voice::VoiceModule::serves(*method),
                "{method:?} is decided with voice.use and is not served here"
            );
        }
    }
    assert!(
        decided_with_voice > 0,
        "the device holds voice.use for the methods that need it"
    );

    // A forwarded mutation and a device's close, as the device sends them, through this
    // door's own path from its window to the worker.
    let decided = |method: Method| {
        connection
            .ask(Some(world.session_id), method.entry(), false)
            .map(|asked| asked.decision)
            .expect("decided")
            .decided
            .permitted
            .rights
    };
    let submit_rights = decided(Method::AgentPromptSubmit);
    let close_rights = decided(Method::SessionClose);
    let window = connection
        .windows
        .issue(connection.connection_id, controller.boot_epoch)
        .expect("a window");
    let sent = |method: Method, request_id: u64, params: ParamsValue| MutationRequest {
        request_id: RequestId::new(request_id),
        method: method.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::some(device.grant.grant_id),
        target: ActionTarget {
            environment_id: world.environment_id,
            session_id: Nullable::some(world.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        },
        expected: ParamsValue::empty(),
        action_window_id: window.action_window_id.clone(),
        requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
        params,
    };
    let _ = connection
        .mutate(&sent(Method::AgentPromptSubmit, 11, ParamsValue::empty()))
        .await;
    let _ = connection
        .mutate(&sent(
            Method::SessionClose,
            12,
            ParamsValue::from_typed(&kr_protocol::session::SessionCloseParams {
                session_id: world.session_id,
            })
            .expect("encodes"),
        ))
        .await;

    // Rights that hold a voice right are refused by both builders of a forwarded mutation,
    // before anything is sent.
    let with_voice: kr_protocol::scalars::CanonicalSet<ActionRight> =
        [ActionRight::VoiceUse, ActionRight::SessionView]
            .into_iter()
            .collect();
    let sent_before = recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    let refused = connection
        .proxied_mutation(
            &sent(Method::AgentPromptSubmit, 13, ParamsValue::empty()),
            world.accepted,
            revision,
            with_voice.clone(),
            &connection
                .ask(
                    Some(world.session_id),
                    Method::AgentPromptSubmit.entry(),
                    false,
                )
                .expect("decided"),
            &mut None,
            &super::forwarding::OwnClaim::none(),
            None,
        )
        .await;
    assert!(
        matches!(&refused, Err(error) if error.message.contains("never travels to a worker")),
        "the proxy refuses a voice right: {refused:?}"
    );
    let mut held = controller
        .worker_client(&world.worker)
        .await
        .expect("the daemon's own link");
    let link = held.client();
    let local = link
        .forward(
            &fake::close_request(world.environment_id, world.session_id),
            &world.actor,
            &with_voice,
            kr_protocol::scalars::U64::new(u64::MAX),
            None,
        )
        .await;
    assert!(
        matches!(
            local,
            Err(kr_ipc::IpcError::RightNotForwarded(ActionRight::VoiceUse))
        ),
        "the local client refuses a voice right: {local:?}"
    );
    // And a frame built under another name and written straight to the link, past both
    // builders, is not encoded.
    {
        use kr_protocol::local::ForwardedMutation as Built;

        let written = link
            .send(&ControlFrame::Forwarded(Box::new(Built {
                mutation: fake::close_request(world.environment_id, world.session_id),
                actor: world.actor.clone(),
                grant_rights: with_voice.clone(),
                accepted_deadline_boot_ms: kr_protocol::scalars::U64::new(u64::MAX),
                history: None,
                screen_basis: None,
                workflow_run_id: None,
                lease: None,
                items_readable: false,
                file_items_readable: false,
            })))
            .await;
        assert!(
            written.is_err(),
            "a frame carrying voice.use is not encoded, however it is built and sent"
        );
    }
    held.give_back();
    drop(held);
    assert_eq!(
        recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len(),
        sent_before,
        "nothing reached the worker"
    );

    // A local close.
    let carried = fake::admission(controller, world.accepted).await;
    let _ = controller
        .session_close(
            &fake::close_request(world.environment_id, world.session_id),
            &world.actor,
            Some(world.accepted),
            carried,
        )
        .await
        .into_answer_for_test();

    // Every voice effect. What reaches the worker from here on is the voice module's.
    let before_voice = recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    let voice_session_id = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let delegation_id =
        kr_protocol::voice::VoiceDelegationId::new("a-delegation").expect("an identifier");
    for action in VoiceAction::ALL {
        let Some(method) = crate::voice::method_for(*action) else {
            continue;
        };
        let proposal = kr_voice::Proposal {
            voice_session_id,
            device_id: voice_device.device_id,
            voice_grant_id: voice_grant.grant_id,
            environment_id: world.environment_id,
            action: *action,
            action_id: kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            session_id: Some(world.session_id),
            delegation_id: delegation_id.clone(),
            plan: kr_protocol::voice::VoiceActionPlan {
                voice_session_id,
                action: *action,
                session_id: kr_protocol::scalars::Nullable::some(world.session_id),
                delegation_id: kr_protocol::scalars::Nullable::some(delegation_id.clone()),
                payload_digest: kr_protocol::scalars::Digest256::from_bytes([3; 32]),
            },
            approval: None,
            turn_id: None,
            prompt: None,
        };
        let performed = controller
            .voice_perform(method, &proposal, &unbounded())
            .await;
        if method == Method::SessionRead {
            assert!(
                performed.as_ref().is_ok_and(|receipt| receipt.performed),
                "the daemon performs the read: {performed:?}"
            );
        }
    }

    let frames = recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let forwarded: Vec<kr_protocol::local::ForwardedMutation> = frames
        .iter()
        .filter_map(|frame| match frame {
            ControlFrame::Forwarded(mutation) => Some(mutation.as_ref().clone()),
            _ => None,
        })
        .collect();
    for mutation in &forwarded {
        assert!(
            !mutation.grant_rights.contains(&ActionRight::VoiceUse),
            "{:?} reached the worker carrying voice.use",
            mutation.mutation.method
        );
    }
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame, ControlFrame::ForwardedRead(_))),
        "nothing here forwards a read"
    );

    // The door's paths: exactly the rights decided for each, and none for a local close.
    let rights_of = |method: Method| {
        forwarded
            .iter()
            .filter(|mutation| mutation.mutation.method == method.into())
            .map(|mutation| mutation.grant_rights.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rights_of(Method::AgentPromptSubmit),
        vec![submit_rights],
        "the forwarded mutation carries exactly the rights decided for it"
    );
    let closes = rights_of(Method::SessionClose);
    assert_eq!(
        closes.len(),
        2,
        "the device's close and the local one: {closes:?}"
    );
    assert!(
        closes.contains(&close_rights),
        "the device's close: {closes:?}"
    );
    assert!(
        closes
            .iter()
            .any(kr_protocol::scalars::CanonicalSet::is_empty),
        "the local close carries no rights: {closes:?}"
    );

    // The voice module's: no forwarded work at all, and its session read as the daemon's own
    // request.
    let mut session_reads = 0;
    for frame in &frames[before_voice..] {
        match frame {
            ControlFrame::Forwarded(_) | ControlFrame::ForwardedRead(_) => {
                panic!("a voice effect reached the worker as forwarded work: {frame:?}");
            }
            ControlFrame::Request(request) => {
                assert!(
                    request.method == Method::SessionRead.into()
                        || request.method == Method::AgentInstances.into()
                        || request.method == Method::AgentCapabilities.into(),
                    "the daemon's own requests are its session read and its reads of a session's \
                     agent: {:?}",
                    request.method
                );
                if request.method == Method::SessionRead.into() {
                    session_reads += 1;
                }
            }
            _ => {}
        }
    }
    assert!(
        session_reads >= 1,
        "the voice read reached the worker as the daemon's own request"
    );
    world.serving.abort();
}

/// A device committed to `controller`'s records, paired under the grant `shape` makes of one
/// that sees every session and nothing else: `session.view`, no retained history, no live
/// screen and no expiry.
fn paired(
    controller: &crate::service::Controller,
    byte: u8,
    shape: impl FnOnce(&mut kr_protocol::grant::Grant),
) -> crate::service::net::devices::DeviceRecord {
    let revision = controller.policy().authority_revision();
    let (mut paired, _) =
        crate::service::net::tests::granted(kr_protocol::grant::GrantExpiry::Never, revision);
    shape(&mut paired);
    let device = crate::service::net::devices::DeviceRecord {
        device_id: paired.recipient_device_id,
        endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([byte; 32]),
        device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
        authorisation: kr_protocol::scalars::AuthorisationKey::from_bytes([byte; 32]),
        stored_envelope: None,
        notification_preview: None,
        device_name: kr_protocol::pairing::DeviceName::new("A phone").expect("a name"),
        platform: kr_protocol::pairing::DevicePlatform::Ios,
        grant: paired,
        paired_at_ms: kr_protocol::scalars::TimestampMs::new(1),
        revoked_at_ms: None,
        committed_invitation_id: None,
        expired_at_ms: None,
    };
    controller.devices().commit(&device).expect("paired");
    device
}

/// A device whose grant admits every read the method table lets a paired device make: every
/// right, every environment and session, the whole retained history and the live screen, and a
/// live voice grant beside it. What such a device is answered is the routing's decision rather
/// than its grant's.
pub(super) fn paired_with_every_right(
    controller: &crate::service::Controller,
    byte: u8,
) -> crate::service::net::devices::DeviceRecord {
    use kr_protocol::rights::ActionRight;

    let device = paired(controller, byte, |grant| {
        grant.actions = ActionRight::ALL.iter().copied().collect();
        grant.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
        grant.history.include_live_screen = true;
    });
    let voice_grant = kr_protocol::grant::Grant {
        grant_id: kr_protocol::ids::GrantId::new(kr_ipc::new_uuid()),
        issuer_device_id: controller.sharing().host_device_id(),
        actions: [ActionRight::VoiceUse, ActionRight::SessionView]
            .into_iter()
            .collect(),
        ..device.grant.clone()
    };
    controller
        .sharing()
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: voice_grant,
                session_id: None,
                issued_at_ms: 1,
                activated_at_ms: Some(1),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("a live voice grant");
    device
}

/// The receipt a voice read of the session a fake worker serves is answered with, after `prepare`
/// has put into the daemon whatever the test says the description host holds of it.
///
/// The read is made as a device paired under every right but the voice right, and a voice grant of
/// its own: the ordinary grant a voice grant narrows.
async fn receipt_of_a_voice_read<Prepared: std::future::Future<Output = ()>>(
    prepare: impl FnOnce(
        std::sync::Arc<crate::service::Controller>,
        kr_protocol::ids::SessionId,
    ) -> Prepared,
) -> String {
    use std::sync::Arc;

    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = Arc::default();
    let world = fake::fake_worker(Some(recorded)).await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let device = paired(controller, 8, |grant| {
        grant.actions = kr_protocol::rights::ActionRight::ALL
            .iter()
            .copied()
            .filter(|right| *right != kr_protocol::rights::ActionRight::VoiceUse)
            .collect();
        grant.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    });
    let voice_grant = kr_protocol::grant::Grant {
        grant_id: kr_protocol::ids::GrantId::new(kr_ipc::new_uuid()),
        issuer_device_id: controller.sharing().host_device_id(),
        actions: [
            kr_protocol::rights::ActionRight::VoiceUse,
            kr_protocol::rights::ActionRight::SessionView,
        ]
        .into_iter()
        .collect(),
        ..device.grant.clone()
    };
    let voice_grant_id = voice_grant.grant_id;
    controller
        .sharing()
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: voice_grant,
                session_id: None,
                issued_at_ms: 1,
                activated_at_ms: Some(1),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("a live voice grant");
    prepare(Arc::clone(controller), world.session_id).await;
    let voice_session_id = kr_protocol::ids::VoiceSessionId::new(kr_ipc::new_uuid());
    let delegation_id =
        kr_protocol::voice::VoiceDelegationId::new("a-delegation").expect("an identifier");
    let action = kr_protocol::voice::VoiceAction::Status;
    let proposal = kr_voice::Proposal {
        voice_session_id,
        device_id: device.device_id,
        voice_grant_id,
        environment_id: world.environment_id,
        action,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        session_id: Some(world.session_id),
        delegation_id: delegation_id.clone(),
        plan: kr_protocol::voice::VoiceActionPlan {
            voice_session_id,
            action,
            session_id: Nullable::some(world.session_id),
            delegation_id: Nullable::some(delegation_id),
            payload_digest: kr_protocol::scalars::Digest256::from_bytes([3; 32]),
        },
        approval: None,
        turn_id: None,
        prompt: None,
    };
    let receipt = controller
        .voice_perform(Method::SessionRead, &proposal, &unbounded())
        .await
        .expect("the daemon performs the read");
    assert!(receipt.performed);
    world.serving.abort();
    receipt.summary
}

/// The admission of a proposal with no window of its own, which never runs out.
fn unbounded() -> std::sync::Arc<dyn kr_voice::Admission> {
    std::sync::Arc::new(kr_voice::Unbounded)
}

/// KR-REQ-15.20: the receipt of a voice read of a session names the session with the name a person
/// pinned, under the bound the voice grant's device has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_receipt_of_a_voice_read_names_the_pin_the_host_holds() {
    let summary = receipt_of_a_voice_read(|controller, session_id| async move {
        controller
            .descriptions()
            .rename(
                session_id,
                Some("Release prep"),
                "local:501",
                &kr_describe::metadata::SessionFacts::default(),
                kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get()),
                &|write| write(),
            )
            .expect("a name is pinned");
    })
    .await;
    assert!(summary.contains("named \"Release prep\""), "{summary}");
}

/// KR-REQ-15.20 and KR-REQ-24.11: a receipt says what was done and names the session by what a
/// person chose and what the daemon holds of it, and nothing a model wrote of it and nothing the
/// description host observed, so no read of it can carry either out after privacy mode removes
/// them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_receipt_of_a_voice_read_carries_nothing_a_model_wrote_or_the_host_observed() {
    use kr_protocol::describe::{DescriptionFacts, DescriptionFactsPage};
    use kr_protocol::scalars::U64;

    let summary = receipt_of_a_voice_read(|controller, session_id| async move {
        controller
            .descriptions()
            .store()
            .publish(
                &session_id,
                &crate::describe::tests::generated(
                    "Pairing check",
                    kr_worker::privacy::PrivacyGeneration::new(0),
                ),
                900,
            )
            .expect("a description");
        // The description host observes the session running in another directory than the one it
        // started in.
        let host = controller.descriptions().host().expect("a host").clone();
        host.session_opened(
            session_id,
            kr_protocol::ids::SessionEpoch::V1,
            kr_describe::context::ContextBinding::new("test"),
        );
        host.page(
            session_id,
            Box::new(DescriptionFactsPage {
                request_id: RequestId::new(1),
                session_id,
                privacy_generation: Nullable::some(U64::new(0)),
                private: false,
                facts: Nullable::some(DescriptionFacts {
                    revision: U64::new(1),
                    generation: U64::new(0),
                    directory: Nullable::some("observed-directory".to_owned()),
                    repository: Nullable::null(),
                    application: Nullable::some("cargo".to_owned()),
                    completion: Nullable::null(),
                    intent: Nullable::null(),
                    thread: Nullable::null(),
                    events: Vec::new(),
                }),
            }),
            false,
        );
        controller
            .descriptions()
            .until_host_has_taken_what_was_posted()
            .await;
        assert!(
            host.snapshot().seen.contains_key(&session_id),
            "the host observed the session"
        );
    })
    .await;
    assert_eq!(summary, "session 1 running /bin/zsh is live in /work");
}

/// Every read the method table admits for a paired device is served, or refused by name for a
/// reason the device can act on. None reaches the refusal the routing keeps for a method the
/// table does not admit for a device, which names no reason.
///
/// The routing's decision is walked over the whole table: every read a paired device may make
/// has one, raw input has one, and no other method does. Then each read is sent through a
/// paired device's own connection, naming the session this host's worker serves, by a device
/// whose grant admits every one of them, so what answers is the routing rather than the grant.
/// A read the routing forwards reaches the worker, which records it and refuses it; a read the
/// daemon answers itself is answered or refused by its own service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_read_the_method_table_admits_for_a_device_is_served_or_refused_by_name() {
    use std::sync::Arc;

    use kr_protocol::actor::ActorIngress;
    use kr_protocol::authority::EffectClass;
    use kr_protocol::envelope::{ControlFrame, Outcome, Request, Response};
    use kr_protocol::error::ErrorCode;

    use crate::service::a_close_a_worker_never_answers as fake;

    let mut undecided = Vec::new();
    for method in Method::ALL {
        let entry = method.entry();
        let request = entry.effect == EffectClass::Read || *method == Method::InputWrite;
        let admitted = request && entry.ingress.contains(&ActorIngress::PairedDevice);
        if super::routes::DeviceRead::of(*method).is_some() != admitted {
            undecided.push((entry.name, admitted));
        }
    }
    assert!(
        undecided.is_empty(),
        "methods whose routing decision does not match whether the method table admits them \
         as a paired device's request, with that admission: {undecided:?}"
    );
    // The conversation read takes the forward the agents' read takes, so it meets the same
    // deadline: the daemon's wait for a worker that never answers is one mechanism for every
    // forwarded read, and this read has none of its own.
    assert!(
        matches!(
            super::routes::DeviceRead::of(Method::AgentConversation),
            Some(super::routes::DeviceRead::Worker)
        ) && matches!(
            super::routes::DeviceRead::of(Method::AgentInstances),
            Some(super::routes::DeviceRead::Worker)
        ),
        "the conversation read and the agents' read are forwarded by the same route"
    );

    let recorded: fake::Recorded = Arc::default();
    let world = fake::fake_worker(Some(Arc::clone(&recorded))).await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let device = paired_with_every_right(controller, 9);
    let connection = super::RemoteConnection::for_test(controller, device);
    let params = ParamsValue::from_typed(&kr_protocol::session::SessionReadParams {
        session_id: world.session_id,
    })
    .expect("encodes");

    let mut reads = 0_u64;
    let mut unrouted = Vec::new();
    for method in Method::ALL {
        let entry = method.entry();
        if entry.effect != EffectClass::Read || !entry.ingress.contains(&ActorIngress::PairedDevice)
        {
            continue;
        }
        reads += 1;
        let answer = connection
            .read(&Request {
                request_id: RequestId::new(reads),
                method: (*method).into(),
                method_version: MethodVersion::V1,
                params: params.clone(),
            })
            .await;
        if let ControlFrame::Response(Response {
            outcome: Outcome::Error(error),
            ..
        }) = &answer
            && error.code == ErrorCode::InvalidArgument
            && error.message == format!("{} is not a read this host serves", entry.name)
        {
            unrouted.push(entry.name);
        }
    }
    assert!(
        reads > 0,
        "the method table admits reads for a paired device"
    );
    assert!(
        unrouted.is_empty(),
        "reads the method table admits for a paired device that reach the refusal kept for \
         methods it does not admit: {unrouted:?}"
    );
    world.serving.abort();
}

/// How a command of a session ended is read at the local socket of the session's own worker and
/// nowhere else. This host has no route for that read, for a read or for a write, and a paired
/// device whose grant holds every right is refused by the method table before any worker is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_cannot_read_how_a_command_ended_and_no_worker_is_asked() {
    use std::sync::Arc;

    use kr_protocol::envelope::{ControlFrame, Outcome, Request, Response};
    use kr_protocol::error::ErrorCode;
    use kr_protocol::session_command_result::SessionCommandResultParams;

    use crate::service::a_close_a_worker_never_answers as fake;

    let method = Method::SessionCommandResult;
    assert!(
        super::routes::DeviceRead::of(method).is_none(),
        "this host routes the read of how a command ended for a paired device"
    );
    assert!(
        super::writes::DeviceWrite::of(method).is_none(),
        "this host routes the read of how a command ended as a write"
    );

    let recorded: fake::Recorded = Arc::default();
    let world = fake::fake_worker(Some(Arc::clone(&recorded))).await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let device = paired_with_every_right(controller, 9);
    let connection = super::RemoteConnection::for_test(controller, device);
    let answer = connection
        .read(&Request {
            request_id: RequestId::new(1),
            method: method.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&SessionCommandResultParams {
                session_id: world.session_id,
                wait_id: kr_protocol::ids::CommandWaitId::new(Uuid::from_bytes([7; 16])),
                serial: Nullable::null(),
            })
            .expect("encodes"),
        })
        .await;
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(error),
        ..
    }) = &answer
    else {
        panic!("a refusal was expected: {answer:?}");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    let asked = recorded
        .lock()
        .expect("the worker's record")
        .iter()
        .any(|frame| {
            // The daemon forwards a device's calls as `Forwarded` and `ForwardedRead`.
            let named = match frame {
                ControlFrame::Forwarded(forwarded) => forwarded.mutation.method.method(),
                ControlFrame::ForwardedRead(forwarded) => forwarded.request.method.method(),
                ControlFrame::Mutation(mutation) => mutation.method.method(),
                ControlFrame::Request(request) => request.method.method(),
                _ => None,
            };
            named == Some(method)
        });
    assert!(!asked, "a worker was asked how a command ended");
    world.serving.abort();
}

/// KR-REQ-23.41: every write the method table admits for a paired device is served by the daemon,
/// forwarded to a worker that lists it, or refused by name with the reason. Each has a routing
/// decision, so none reaches the refusal the routing keeps for a method it does not know, and none
/// reaches a worker that does not list it.
///
/// The routing's decision is walked over the whole table: every write a paired device may make has
/// one, and no other method does; the worker is its decision only where the worker's own table
/// lists the method. Then each write is sent through a paired device's own connection, naming the
/// session this host's worker serves, by a device whose grant admits every one of them, so what
/// answers is the routing rather than the grant. The worker records every frame the daemon
/// forwards, and none names a method its table does not list; a write refused by name answers
/// with its reason, and its method is not among the recorded frames.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_write_the_method_table_admits_for_a_device_is_served_or_refused_by_name() {
    use std::sync::Arc;

    use kr_protocol::actor::ActorIngress;
    use kr_protocol::authority::EffectClass;
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;

    use super::writes::DeviceWrite;
    use crate::service::a_close_a_worker_never_answers as fake;

    let mut undecided = Vec::new();
    let mut unlisted = Vec::new();
    for method in Method::ALL {
        let entry = method.entry();
        let admitted = entry.effect == EffectClass::Write
            && entry.ingress.contains(&ActorIngress::PairedDevice);
        let route = DeviceWrite::of(*method);
        if route.is_some() != admitted {
            undecided.push((entry.name, admitted));
        }
        if route == Some(DeviceWrite::Worker) && !kr_protocol::worker_surface::serves(*method) {
            unlisted.push(entry.name);
        }
    }
    assert!(
        undecided.is_empty(),
        "methods whose routing decision does not match whether the method table admits them \
         as a paired device's mutation, with that admission: {undecided:?}"
    );
    assert!(
        unlisted.is_empty(),
        "methods routed to a worker whose table does not list them: {unlisted:?}"
    );
    // The worker's table lists raw input, as a request. Sent as a mutation it is this host's
    // refusal by name, which is the one decision that keeps it from a worker that would take it.
    assert!(
        matches!(
            DeviceWrite::of(Method::InputWrite),
            Some(DeviceWrite::Refused(super::routes::Unserved::RawInput))
        ),
        "raw input sent as a mutation is not refused by name"
    );

    let recorded: fake::Recorded = Arc::default();
    let world = fake::fake_worker(Some(Arc::clone(&recorded))).await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let device = paired_with_every_right(controller, 9);
    let connection = super::RemoteConnection::for_test(controller, device);

    let mut writes = 0_u64;
    let mut unnamed = Vec::new();
    let mut raw_input_refused = false;
    for method in Method::ALL {
        let entry = method.entry();
        let Some(route) = DeviceWrite::of(*method) else {
            continue;
        };
        writes += 1;
        let answer = connection
            .mutate(&device_mutation(
                &world,
                &connection,
                *method,
                writes,
                ParamsValue::empty(),
            ))
            .await;
        let ControlFrame::Response(kr_protocol::envelope::Response {
            outcome: kr_protocol::envelope::Outcome::Error(error),
            ..
        }) = &answer
        else {
            continue;
        };
        // Sent through the connection, raw input is answered with its name and the refusal's code.
        if *method == Method::InputWrite {
            raw_input_refused =
                error.code == ErrorCode::InvalidArgument && error.message.starts_with(entry.name);
        }
        if matches!(route, DeviceWrite::Refused(_))
            && !(error.message.starts_with(entry.name)
                && matches!(
                    error.code,
                    ErrorCode::UnsupportedCapability | ErrorCode::InvalidArgument
                ))
        {
            unnamed.push((entry.name, error.code));
        }
    }
    assert!(writes > 0, "the method table admits writes for a device");
    assert!(
        raw_input_refused,
        "raw input sent as a mutation is not refused with its name"
    );
    assert!(
        unnamed.is_empty(),
        "writes this host refuses by name that are not refused with their name: {unnamed:?}"
    );
    let reached: Vec<&'static str> = recorded
        .lock()
        .expect("the worker's record")
        .iter()
        .filter_map(|frame| match frame {
            ControlFrame::Mutation(mutation) => mutation.method.method(),
            _ => None,
        })
        .filter(|method| !kr_protocol::worker_surface::serves(*method))
        .map(|method| method.as_str())
        .collect();
    assert!(
        reached.is_empty(),
        "writes forwarded to a worker whose table does not list them: {reached:?}"
    );
    // The worker's table lists `input.write`, as a request. Sent as a mutation it is refused here,
    // and no worker is asked.
    let raw_input_forwarded = recorded
        .lock()
        .expect("the worker's record")
        .iter()
        .any(|frame| {
            matches!(
                frame,
                ControlFrame::Mutation(mutation)
                    if mutation.method.method() == Some(Method::InputWrite)
            )
        });
    assert!(
        !raw_input_forwarded,
        "raw input sent as a mutation reached a worker"
    );
    world.serving.abort();
}

/// Both device methods of a file offer are placed in the method table and refused by name at the
/// door: the routing decides each as a refusal for the offer, a device whose grant admits every
/// right is answered with the method's name and an unsupported-capability code, and no worker is
/// sent either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_offer_methods_are_refused_by_name_and_reach_no_worker() {
    use std::sync::Arc;

    use kr_protocol::error::ErrorCode;

    use super::routes::{DeviceRead, Unserved};
    use super::writes::DeviceWrite;
    use crate::service::a_close_a_worker_never_answers as fake;

    assert_eq!(
        DeviceRead::of(Method::OfferBegin),
        Some(DeviceRead::Refused(Unserved::Offer))
    );
    assert_eq!(
        DeviceWrite::of(Method::OfferAcknowledge),
        Some(DeviceWrite::Refused(Unserved::Offer))
    );
    assert!(DeviceWrite::of(Method::OfferBegin).is_none());
    assert!(DeviceRead::of(Method::OfferAcknowledge).is_none());

    let recorded: fake::Recorded = Arc::default();
    let world = fake::fake_worker(Some(Arc::clone(&recorded))).await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let device = paired_with_every_right(controller, 9);
    let connection = super::RemoteConnection::for_test(controller, device);

    for (answer, method) in offer_answers(&world, &connection).await {
        let error = error_of(&answer);
        assert_eq!(error.code, ErrorCode::UnsupportedCapability);
        assert!(error.message.starts_with(method.as_str()), "{error:?}");
    }
    assert_no_offer_forwarded(&recorded);
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guest_with_view_and_file_read_is_refused_both_offer_methods_for_missing_host_manage() {
    use std::sync::Arc;

    use kr_protocol::error::ErrorCode;
    use kr_protocol::grant::{Grant, SessionSelector};
    use kr_protocol::ids::GrantId;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = Arc::default();
    let world = fake::fake_worker(Some(Arc::clone(&recorded))).await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    // Only the share admits the worker's session.
    let device = paired(controller, 10, |grant| {
        grant.session_selector = SessionSelector::These {
            session_ids: [SessionId::new(kr_ipc::new_uuid())].into_iter().collect(),
        };
    });
    let grant_id = GrantId::new(kr_ipc::new_uuid());
    let share = Grant {
        grant_id,
        issuer_device_id: controller.sharing().host_device_id(),
        session_selector: SessionSelector::These {
            session_ids: [world.session_id].into_iter().collect(),
        },
        actions: [ActionRight::SessionView, ActionRight::FilesRead]
            .into_iter()
            .collect(),
        ..device.grant.clone()
    };
    controller
        .sharing()
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: share,
                session_id: Some(world.session_id),
                issued_at_ms: 1,
                activated_at_ms: Some(1),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the guest holds a share");
    let connection = super::RemoteConnection::for_test(controller, device);
    let acting = connection
        .acting_for(Some(world.session_id), None)
        .expect("the share admits this session");
    assert_eq!(acting.grant.grant_id, grant_id);
    let missing = crate::grants::Refusal::MissingRight {
        right: ActionRight::HostManage,
    };
    for (answer, method) in offer_answers(&world, &connection).await {
        let error = error_of(&answer);
        assert_eq!(
            error.code,
            ErrorCode::PermissionDenied,
            "{method}: {error:?}"
        );
        assert_eq!(error.message, missing.detail(), "{method}");
    }
    assert_no_offer_forwarded(&recorded);
    world.serving.abort();
}

async fn offer_answers(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    connection: &super::RemoteConnection,
) -> [(kr_protocol::envelope::ControlFrame, Method); 2] {
    use kr_protocol::envelope::Request;
    use kr_protocol::ids::{OfferId, TransferId};
    use kr_protocol::offer::{OfferAcknowledgeParams, OfferBeginParams};

    // Parameters that read as the method's own, so that only the refusal stops either call.
    let begin_params = OfferBeginParams {
        environment_id: world.environment_id,
        session_id: world.session_id,
        offer_id: OfferId::new(Uuid::from_bytes([3; 16])),
    };
    let acknowledge_params = OfferAcknowledgeParams {
        environment_id: world.environment_id,
        session_id: world.session_id,
        transfer_id: TransferId::new(Uuid::from_bytes([4; 16])),
    };
    let begun = connection
        .read(&Request {
            request_id: RequestId::new(1),
            method: Method::OfferBegin.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&begin_params).expect("encodes"),
        })
        .await;
    let acknowledged = connection
        .mutate(&device_mutation(
            world,
            connection,
            Method::OfferAcknowledge,
            2,
            ParamsValue::from_typed(&acknowledge_params).expect("encodes"),
        ))
        .await;
    [
        (begun, Method::OfferBegin),
        (acknowledged, Method::OfferAcknowledge),
    ]
}

fn assert_no_offer_forwarded(recorded: &crate::service::a_close_a_worker_never_answers::Recorded) {
    use kr_protocol::envelope::ControlFrame;

    let reached = recorded
        .lock()
        .expect("the worker's record")
        .iter()
        .any(|frame| {
            // The daemon forwards a device's calls as `Forwarded` and `ForwardedRead`.
            let method = match frame {
                ControlFrame::Forwarded(forwarded) => forwarded.mutation.method.method(),
                ControlFrame::ForwardedRead(forwarded) => forwarded.request.method.method(),
                ControlFrame::Mutation(mutation) => mutation.method.method(),
                ControlFrame::Request(request) => request.method.method(),
                _ => None,
            };
            matches!(method, Some(Method::OfferBegin | Method::OfferAcknowledge))
        });
    assert!(!reached, "an offer method reached a worker");
}

/// The daemon's three questions to a worker about an offered file are refused to a device by name,
/// each with its own request number, and the connection stays; a worker's three answers are no
/// request, and a device that sends one has its connection ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_frames_of_an_offer_are_refused_to_a_device_by_name() {
    use std::sync::Arc;

    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::{OfferId, QuestionId};
    use kr_protocol::offer::{
        OfferCloseAnswer, OfferCloseReason, OfferCloseRequest, OfferConfirmAnswer,
        OfferConfirmRequest, OfferSourceAnswer, OfferSourceRequest, OfferStanding,
    };
    use kr_protocol::scalars::U64;

    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = Arc::default();
    let world = fake::fake_worker(Some(Arc::clone(&recorded))).await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let device = paired_with_every_right(controller, 9);
    let connection = super::RemoteConnection::for_test(controller, device);
    let offer_id = OfferId::new(Uuid::from_bytes([3; 16]));
    let questions = [
        (
            ControlFrame::OfferSource(OfferSourceRequest {
                request_id: RequestId::new(41),
                offer_id,
                session_id: world.session_id,
            }),
            41,
            "offer_source",
        ),
        (
            ControlFrame::OfferConfirm(OfferConfirmRequest {
                request_id: RequestId::new(42),
                offer_id,
            }),
            42,
            "offer_confirm",
        ),
        (
            ControlFrame::OfferClose(OfferCloseRequest {
                request_id: RequestId::new(43),
                offer_id,
                reason: OfferCloseReason::Acknowledged,
            }),
            43,
            "offer_close",
        ),
    ];
    for (frame, number, name) in questions {
        let answered = connection
            .answer_now(frame)
            .await
            .unwrap_or_else(|| panic!("{name} is refused and the connection stays"));
        let ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Error(error),
            ..
        }) = answered.frame
        else {
            panic!("{name} is answered with a refusal");
        };
        assert_eq!(request_id, RequestId::new(number), "{name}");
        assert_eq!(error.code, ErrorCode::UnsupportedSchema, "{name}");
        assert!(error.message.starts_with(name), "{error:?}");
    }
    let answers = [
        ControlFrame::OfferSourceAnswer(Box::new(OfferSourceAnswer {
            request_id: RequestId::new(41),
            question_id: QuestionId::new(Uuid::from_bytes([4; 16])),
            parent_path: "/home/owner/work".to_owned(),
            name: "report.pdf".to_owned(),
            device: U64::new(7),
            file_id: U64::new(9),
            byte_len: U64::new(10),
            modified_ms: Nullable::null(),
        })),
        ControlFrame::OfferConfirmAnswer(OfferConfirmAnswer {
            request_id: RequestId::new(42),
            standing: OfferStanding::StillOpen,
        }),
        ControlFrame::OfferCloseAnswer(OfferCloseAnswer {
            request_id: RequestId::new(43),
        }),
    ];
    for frame in answers {
        assert!(
            connection.answer_now(frame).await.is_none(),
            "a worker's answer from a device ends the connection"
        );
    }
    world.serving.abort();
}

/// What a test's worker answers a forwarded read with, by the request; `None` refuses it.
type Answers =
    std::sync::Arc<dyn Fn(&kr_protocol::envelope::Request) -> Option<ParamsValue> + Send + Sync>;

/// A daemon whose one worker answers each read a device's connection forwards to it with what
/// `answers` makes of the request, and refuses one `answers` has nothing for. Like the recording
/// worker, it installs any authority revision it is told of, answers the daemon's own
/// `session.read` with a live session and refuses every other request and forwarded mutation;
/// every frame it is sent after its handshake is kept in `recorded`.
async fn answering_worker(
    answers: Answers,
    recorded: crate::service::a_close_a_worker_never_answers::Recorded,
    stated: CanonicalSet<kr_protocol::ids::CapabilityId>,
) -> crate::service::a_close_a_worker_never_answers::Silent {
    answering_worker_refusing(
        answers,
        recorded,
        stated,
        what_a_worker_refuses_with_when_its_test_gave_it_nothing(),
    )
    .await
}

/// What a worker refuses a request its test gave it no answer for.
fn what_a_worker_refuses_with_when_its_test_gave_it_nothing() -> kr_protocol::error::ProtocolError {
    kr_protocol::error::ProtocolError::new(
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "this worker answers only the reads its test gave it",
    )
}

/// As [`answering_worker`], and what it refuses a request with is `refusal`.
async fn answering_worker_refusing(
    answers: Answers,
    recorded: crate::service::a_close_a_worker_never_answers::Recorded,
    stated: CanonicalSet<kr_protocol::ids::CapabilityId>,
    refusal: kr_protocol::error::ProtocolError,
) -> crate::service::a_close_a_worker_never_answers::Silent {
    a_worker_answering(answers, recorded, stated, refusal, false).await
}

/// As [`answering_worker_refusing`], and when `acks_privacy` it answers the privacy notice the
/// daemon's tick sends at once, with its cleanup complete, as a worker that holds nothing does. A
/// world whose cases need the removal of a session to stand open until the case ends does not set
/// it.
async fn a_worker_answering(
    answers: Answers,
    recorded: crate::service::a_close_a_worker_never_answers::Recorded,
    stated: CanonicalSet<kr_protocol::ids::CapabilityId>,
    refusal: kr_protocol::error::ProtocolError,
    acks_privacy: bool,
) -> crate::service::a_close_a_worker_never_answers::Silent {
    use std::sync::Arc;

    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    use crate::service::a_close_a_worker_never_answers as fake;

    let refused = move |request_id: RequestId| {
        ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Error(refusal.clone()),
        })
    };
    fake::fake_world(move |listener, identity, endpoint_text| {
        tokio::spawn(async move {
            loop {
                let Ok((connection, peer)) = listener.accept().await else {
                    return;
                };
                let identity = Arc::clone(&identity);
                let endpoint_text = endpoint_text.clone();
                let answers = Arc::clone(&answers);
                let recorded = Arc::clone(&recorded);
                let stated = stated.clone();
                let refused = refused.clone();
                tokio::spawn(async move {
                    let (mut reader, mut writer) =
                        kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
                    let connection_id = kr_protocol::ids::ConnectionId::new(kr_ipc::new_uuid());
                    while let Ok(frame) = reader.read_message::<ControlFrame>().await {
                        let replies = match fake::handshake(
                            &frame,
                            &identity,
                            &endpoint_text,
                            connection_id,
                            &peer,
                            &stated,
                        ) {
                            Some(replies) => replies,
                            None => {
                                let reply = match &frame {
                                    ControlFrame::AuthorityRevision(notice) => {
                                        Some(ControlFrame::AuthorityRevisionAck(
                                            kr_protocol::worker::AuthorityRevisionAck {
                                                session_id: identity.session_id(),
                                                revision: notice.revision,
                                                fence: None,
                                            },
                                        ))
                                    }
                                    ControlFrame::Request(request)
                                        if request.method == Method::SessionRead.into() =>
                                    {
                                        Some(ControlFrame::Response(Response {
                                            request_id: request.request_id,
                                            outcome: Outcome::Ok(
                                                ParamsValue::from_typed(&fake::read_result(
                                                    identity.session_id(),
                                                ))
                                                .expect("encodes"),
                                            ),
                                        }))
                                    }
                                    ControlFrame::Request(request) => {
                                        Some(refused(request.request_id))
                                    }
                                    ControlFrame::Forwarded(forwarded) => {
                                        Some(refused(forwarded.mutation.request_id))
                                    }
                                    ControlFrame::PrivacyGeneration(notice) if acks_privacy => {
                                        Some(ControlFrame::PrivacyGenerationAck(Box::new(
                                            kr_protocol::privacy::PrivacyGenerationAck {
                                                session_id: identity.session_id(),
                                                generation: notice.generation,
                                                enabled: notice.enabled,
                                                completion:
                                                    kr_protocol::privacy::PrivacyCompletion::Complete,
                                            },
                                        )))
                                    }
                                    ControlFrame::ForwardedRead(forwarded) => {
                                        Some(match answers(&forwarded.request) {
                                            Some(value) => ControlFrame::Response(Response {
                                                request_id: forwarded.request.request_id,
                                                outcome: Outcome::Ok(value),
                                            }),
                                            None => refused(forwarded.request.request_id),
                                        })
                                    }
                                    _ => None,
                                };
                                recorded
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .push(frame);
                                reply.into_iter().collect()
                            }
                        };
                        for reply in replies {
                            if writer.write_message(&reply).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        })
    })
    .await
}

/// What a worker of this build states in its answer to a hello: that it reads the history scope
/// a forwarded read carries.
fn reads_scopes() -> CanonicalSet<kr_protocol::ids::CapabilityId> {
    [
        kr_protocol::ids::CapabilityId::new(kr_protocol::local::FORWARDED_HISTORY_SCOPE)
            .expect("a capability identifier"),
    ]
    .into_iter()
    .collect()
}

/// What a worker of this build states in its answer to a hello about a forwarded read's scope: it
/// reads one, and it holds a question read to it.
fn holds_question_reads() -> CanonicalSet<kr_protocol::ids::CapabilityId> {
    [
        kr_protocol::local::FORWARDED_HISTORY_SCOPE,
        kr_protocol::local::FORWARDED_QUESTION_SCOPE,
    ]
    .into_iter()
    .map(|capability| {
        kr_protocol::ids::CapabilityId::new(capability).expect("a capability identifier")
    })
    .collect()
}

/// The reads a worker was forwarded, in the order they arrived.
fn forwarded_reads(
    recorded: &crate::service::a_close_a_worker_never_answers::Recorded,
) -> Vec<kr_protocol::local::ForwardedRequest> {
    recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(|frame| match frame {
            kr_protocol::envelope::ControlFrame::ForwardedRead(forwarded) => {
                Some(forwarded.as_ref().clone())
            }
            _ => None,
        })
        .collect()
}

/// One request of `method` from a device, with `params`.
fn device_request<P: serde::Serialize>(
    request_id: u64,
    method: Method,
    params: &P,
) -> kr_protocol::envelope::Request {
    kr_protocol::envelope::Request {
        request_id: RequestId::new(request_id),
        method: method.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(params).expect("encodes"),
    }
}

/// The result an answer carries, or a panic naming the refusal it carries instead.
fn answered<T: kr_protocol::wire::WireMessage>(answer: kr_protocol::envelope::ControlFrame) -> T {
    match answer {
        kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
            outcome: kr_protocol::envelope::Outcome::Ok(value),
            ..
        }) => value.to_typed().expect("a result of the declared shape"),
        other => panic!("the read was not answered: {other:?}"),
    }
}

/// The refusal an answer carries, or a panic naming what it carries instead.
fn refusal(answer: kr_protocol::envelope::ControlFrame) -> kr_protocol::error::ProtocolError {
    match answer {
        kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
            outcome: kr_protocol::envelope::Outcome::Error(error),
            ..
        }) => error,
        other => panic!("the read was not refused: {other:?}"),
    }
}

/// One question the application inside `session_id` asked, as that session's worker holds it.
pub(super) fn asked(
    session_id: SessionId,
    byte: u8,
    created_at_ms: u64,
) -> kr_protocol::question::Question {
    use kr_protocol::question::{
        Question, QuestionChoice, QuestionKind, QuestionSource, QuestionState,
    };

    Question {
        question_id: kr_protocol::ids::QuestionId::new(Uuid::from_bytes([byte; 16])),
        revision: kr_protocol::ids::QuestionRevision::new(1),
        state: QuestionState::Pending,
        session_id,
        session_epoch: SessionEpoch::V1,
        kind: QuestionKind::Confirm,
        context: "two tests fail".to_owned(),
        question: "push anyway?".to_owned(),
        choices: vec![QuestionChoice::something_else()],
        source: QuestionSource {
            application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(
                Uuid::from_bytes([3; 16]),
            ),
            process: kr_protocol::identity::ProcessStartIdentity::new(
                42,
                kr_protocol::identity::ProcessStartSource::LinuxProcStat,
                7,
            ),
            executable: Nullable::some("/usr/bin/some-agent".to_owned()),
            agent_label: Nullable::null(),
            connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([4; 16])),
            launch_channel: false,
            session_member: true,
            ancestry: true,
            agent_binding_revision: Nullable::null(),
        },
        created_at_ms: kr_protocol::scalars::TimestampMs::new(created_at_ms),
        expires_at_ms: kr_protocol::scalars::TimestampMs::new(
            created_at_ms.saturating_add(86_400_000),
        ),
        answer: Nullable::null(),
        resolved_at_ms: Nullable::null(),
        item: Nullable::null(),
    }
}

/// `question.read` from a paired device is answered by the worker of the session it names, which
/// is asked under the device's own envelope and with its grant's history scope. The worker holds
/// its answer to that scope through section 10's shared filter, so what it answers is what the
/// device is told: this daemon keeps no filter of its own to disagree with it. A device whose grant
/// does not admit the session is refused before anything reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reads_the_questions_its_grant_reaches_from_the_sessions_worker() {
    use std::sync::Arc;

    use kr_protocol::actor::ActorIngress;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::QuestionId;
    use kr_protocol::question::{QuestionReadParams, QuestionReadResult};

    use crate::service::a_close_a_worker_never_answers as fake;

    // The questions the session's worker answers with, whatever the read's scope: the worker
    // decides what a scope admits, and this worker's answer stands for that decision.
    const EARLIER: u8 = 0x21;
    const NAMED: u8 = 0x22;
    const LATER: u8 = 0x23;
    let question = |byte: u8| QuestionId::new(Uuid::from_bytes([byte; 16]));
    let recorded: fake::Recorded = Arc::default();
    let world = answering_worker(
        Arc::new(|request: &kr_protocol::envelope::Request| {
            if request.method != Method::QuestionRead.into() {
                return None;
            }
            let params: QuestionReadParams = request.params.to_typed().ok()?;
            let questions = [
                asked(params.session_id, EARLIER, 1_000),
                asked(params.session_id, NAMED, 1_000),
                asked(params.session_id, LATER, 5_000),
            ]
            .into_iter()
            .filter(|asked| {
                params
                    .question_id
                    .as_ref()
                    .is_none_or(|wanted| asked.question_id == *wanted)
            })
            .collect();
            ParamsValue::from_typed(&QuestionReadResult { questions }).ok()
        }),
        Arc::clone(&recorded),
        holds_question_reads(),
    )
    .await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let read = |request_id: u64, question_id: Option<QuestionId>| {
        device_request(
            request_id,
            Method::QuestionRead,
            &QuestionReadParams {
                session_id: world.session_id,
                question_id: Nullable(question_id),
                include_resolved: true,
            },
        )
    };
    let shown = |answer| {
        answered::<QuestionReadResult>(answer)
            .questions
            .into_iter()
            .map(|asked| asked.question_id)
            .collect::<Vec<_>>()
    };

    // A device that sees this session, reaching back to 2 000 and naming one earlier question, is
    // told what the worker answered, all of it.
    let reaching = paired(controller, 10, |grant| {
        grant.history.lower_bound_ms =
            Nullable::some(kr_protocol::scalars::TimestampMs::new(2_000));
        grant.history.named_questions = [question(NAMED)].into_iter().collect();
    });
    let connection = super::RemoteConnection::for_test(controller, reaching.clone());
    assert_eq!(
        shown(connection.read(&read(1, None)).await),
        vec![question(EARLIER), question(NAMED), question(LATER)],
        "the worker's answer, as the worker gave it"
    );
    assert_eq!(
        shown(connection.read(&read(2, Some(question(EARLIER)))).await),
        vec![question(EARLIER)]
    );

    // Each read reached the worker under this device's own envelope, with its grant's history
    // scope for the worker to hold the answer to.
    let forwarded = forwarded_reads(&recorded);
    assert_eq!(forwarded.len(), 2, "{forwarded:?}");
    for read in &forwarded {
        assert_eq!(read.request.method, Method::QuestionRead.into());
        assert_eq!(read.actor.ingress, ActorIngress::PairedDevice);
        assert_eq!(read.actor.device_id, Nullable::some(reaching.device_id));
        assert_eq!(read.actor.grant_id, Nullable::some(reaching.grant.grant_id));
        assert_eq!(read.history.as_ref(), Some(&reaching.grant.history));
    }

    // A device whose grant sees another session is refused, and nothing reaches the worker.
    let elsewhere = paired(controller, 12, |grant| {
        grant.session_selector = kr_protocol::grant::SessionSelector::These {
            session_ids: [SessionId::new(kr_ipc::new_uuid())].into_iter().collect(),
        };
    });
    let connection = super::RemoteConnection::for_test(controller, elsewhere);
    let outside = refusal(connection.read(&read(3, None)).await);
    assert_eq!(outside.code, ErrorCode::PermissionDenied, "{outside:?}");
    assert_eq!(
        forwarded_reads(&recorded).len(),
        2,
        "a read the grant does not admit reaches no worker"
    );
    world.serving.abort();
}

/// `agent.capabilities` and `agent.commands` from a paired device are answered by the worker of
/// the session their subject names, which is asked under the device's own envelope, and they
/// come back as the worker answered them. The session a subject names is the one the grant is
/// checked against: a device whose grant does not admit it is refused before anything reaches
/// the worker, as it is for a read that names its session at the top of its parameters.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reads_an_agents_capabilities_and_commands_from_the_sessions_worker() {
    use std::sync::Arc;

    use kr_protocol::actor::ActorIngress;
    use kr_protocol::agent::{
        AgentBindingState, AgentCapabilitiesParams, AgentCapabilitiesResult, AgentCommand,
        AgentCommandsParams, AgentCommandsResult, AgentSubject,
    };
    use kr_protocol::error::ErrorCode;

    use crate::service::a_close_a_worker_never_answers as fake;

    let binding = AgentBindingState {
        binding_revision: kr_protocol::ids::AgentBindingRevision::new(3),
        thread_id: Nullable::null(),
        turn_id: Nullable::null(),
        profile_id: Nullable::null(),
        mode: kr_protocol::broker::IntegrationMode::Gateway,
        rich_mutations_suspended: false,
        suspension_reason: Nullable::null(),
    };
    let capabilities = AgentCapabilitiesResult {
        binding: binding.clone(),
        capabilities: kr_protocol::broker::CapabilityMap {
            records: Vec::new(),
        },
    };
    let commands = AgentCommandsResult {
        binding,
        commands: vec![AgentCommand {
            name: "new".to_owned(),
            summary: "start a new conversation".to_owned(),
            parameter_encoding: "none".to_owned(),
        }],
    };
    let recorded: fake::Recorded = Arc::default();
    let world = answering_worker(
        {
            let capabilities = capabilities.clone();
            let commands = commands.clone();
            Arc::new(move |request: &kr_protocol::envelope::Request| {
                match request.method.method()? {
                    Method::AgentCapabilities => ParamsValue::from_typed(&capabilities).ok(),
                    Method::AgentCommands => ParamsValue::from_typed(&commands).ok(),
                    _ => None,
                }
            })
        },
        Arc::clone(&recorded),
        reads_scopes(),
    )
    .await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let subject = AgentSubject {
        session_id: world.session_id,
        application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(Uuid::from_bytes(
            [5; 16],
        )),
    };

    // A device that sees every session.
    let viewer = paired(controller, 13, |_| {});
    let connection = super::RemoteConnection::for_test(controller, viewer.clone());
    let read = device_request(
        1,
        Method::AgentCapabilities,
        &AgentCapabilitiesParams { subject },
    );
    assert_eq!(
        answered::<AgentCapabilitiesResult>(connection.read(&read).await),
        capabilities
    );
    let read = device_request(2, Method::AgentCommands, &AgentCommandsParams { subject });
    assert_eq!(
        answered::<AgentCommandsResult>(connection.read(&read).await),
        commands
    );
    let forwarded = forwarded_reads(&recorded);
    assert_eq!(
        forwarded
            .iter()
            .map(|read| read.request.method.clone())
            .collect::<Vec<_>>(),
        vec![
            Method::AgentCapabilities.into(),
            Method::AgentCommands.into()
        ]
    );
    for read in &forwarded {
        assert_eq!(read.actor.ingress, ActorIngress::PairedDevice);
        assert_eq!(read.actor.device_id, Nullable::some(viewer.device_id));
        assert_eq!(read.actor.grant_id, Nullable::some(viewer.grant.grant_id));
    }

    // A device whose grant sees another session is refused the subject in this one, and
    // nothing reaches the worker.
    let elsewhere = paired(controller, 14, |grant| {
        grant.session_selector = kr_protocol::grant::SessionSelector::These {
            session_ids: [SessionId::new(kr_ipc::new_uuid())].into_iter().collect(),
        };
    });
    let connection = super::RemoteConnection::for_test(controller, elsewhere);
    for read in [
        device_request(
            4,
            Method::AgentCapabilities,
            &AgentCapabilitiesParams { subject },
        ),
        device_request(5, Method::AgentCommands, &AgentCommandsParams { subject }),
    ] {
        let outside = refusal(connection.read(&read).await);
        assert_eq!(
            outside.code,
            ErrorCode::PermissionDenied,
            "{}: {outside:?}",
            read.method.as_str()
        );
    }
    assert_eq!(
        forwarded_reads(&recorded).len(),
        2,
        "a read the grant does not admit reaches no worker"
    );
    world.serving.abort();
}

/// `agent.terminal_commands` from a paired device is decided as `agent.commands` is. A device
/// whose grant lacks `session.view`, and one whose grant does not admit the subject's session,
/// are refused it with the very refusal the standing read gives them, and nothing reaches the
/// worker. A device that holds the right is answered as the worker answered, under its own
/// envelope.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_without_the_right_is_refused_the_terminal_commands_as_the_standing_read_is() {
    use std::sync::Arc;

    use kr_protocol::actor::ActorIngress;
    use kr_protocol::agent::{
        AgentBindingState, AgentCommandsParams, AgentCommandsResult, AgentSubject,
        AgentTerminalCommand, AgentTerminalCommandsParams, AgentTerminalCommandsResult,
        AgentTerminalCommandsState,
    };
    use kr_protocol::error::ErrorCode;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_close_a_worker_never_answers as fake;

    let binding = AgentBindingState {
        binding_revision: kr_protocol::ids::AgentBindingRevision::new(3),
        thread_id: Nullable::null(),
        turn_id: Nullable::null(),
        profile_id: Nullable::null(),
        mode: kr_protocol::broker::IntegrationMode::Gateway,
        rich_mutations_suspended: false,
        suspension_reason: Nullable::null(),
    };
    let commands = AgentCommandsResult {
        binding: binding.clone(),
        commands: Vec::new(),
    };
    let terminal_commands = AgentTerminalCommandsResult {
        binding,
        state: AgentTerminalCommandsState::Listed,
        commands: vec![AgentTerminalCommand {
            name: "compact".to_owned(),
            summary: "summarise the conversation so far".to_owned(),
        }],
    };
    let recorded: fake::Recorded = Arc::default();
    let world = answering_worker(
        {
            let commands = commands.clone();
            let terminal_commands = terminal_commands.clone();
            Arc::new(move |request: &kr_protocol::envelope::Request| {
                match request.method.method()? {
                    Method::AgentCommands => ParamsValue::from_typed(&commands).ok(),
                    Method::AgentTerminalCommands => {
                        ParamsValue::from_typed(&terminal_commands).ok()
                    }
                    _ => None,
                }
            })
        },
        Arc::clone(&recorded),
        reads_scopes(),
    )
    .await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let subject = AgentSubject {
        session_id: world.session_id,
        application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(Uuid::from_bytes(
            [5; 16],
        )),
    };
    // The standing read and the new one, as one device asks them in turn.
    let reads = |first: u64| {
        [
            device_request(
                first,
                Method::AgentCommands,
                &AgentCommandsParams { subject },
            ),
            device_request(
                first + 1,
                Method::AgentTerminalCommands,
                &AgentTerminalCommandsParams { subject },
            ),
        ]
    };

    // A device that sees every session holds the right and is answered by the worker.
    let viewer = paired(controller, 18, |_| {});
    let connection = super::RemoteConnection::for_test(controller, viewer.clone());
    let [standing_read, terminal_read] = reads(1);
    assert_eq!(
        answered::<AgentCommandsResult>(connection.read(&standing_read).await),
        commands
    );
    assert_eq!(
        answered::<AgentTerminalCommandsResult>(connection.read(&terminal_read).await),
        terminal_commands
    );
    let forwarded = forwarded_reads(&recorded);
    assert_eq!(
        forwarded
            .iter()
            .map(|read| read.request.method.clone())
            .collect::<Vec<_>>(),
        vec![
            Method::AgentCommands.into(),
            Method::AgentTerminalCommands.into()
        ]
    );
    for read in &forwarded {
        assert_eq!(read.actor.ingress, ActorIngress::PairedDevice);
        assert_eq!(read.actor.device_id, Nullable::some(viewer.device_id));
        assert_eq!(read.actor.grant_id, Nullable::some(viewer.grant.grant_id));
    }

    // Without session.view, and for a session the grant does not admit, the new read is refused
    // with the standing read's refusal, word for word.
    let blind = paired(controller, 19, |grant| {
        grant.actions = grant
            .actions
            .iter()
            .copied()
            .filter(|right| *right != ActionRight::SessionView)
            .collect();
    });
    let elsewhere = paired(controller, 20, |grant| {
        grant.session_selector = kr_protocol::grant::SessionSelector::These {
            session_ids: [SessionId::new(kr_ipc::new_uuid())].into_iter().collect(),
        };
    });
    for (device, first) in [(blind, 3), (elsewhere, 5)] {
        let connection = super::RemoteConnection::for_test(controller, device);
        let [standing_read, terminal_read] = reads(first);
        let standing = refusal(connection.read(&standing_read).await);
        let refused = refusal(connection.read(&terminal_read).await);
        assert_eq!(
            standing.code,
            ErrorCode::PermissionDenied,
            "the standing read: {standing:?}"
        );
        assert_eq!(
            refused.code,
            ErrorCode::PermissionDenied,
            "agent.terminal_commands: {refused:?}"
        );
        assert_eq!(
            refused.message, standing.message,
            "the new read is refused in the standing read's words"
        );
    }
    assert_eq!(
        forwarded_reads(&recorded).len(),
        2,
        "a read the grant does not admit reaches no worker"
    );
    world.serving.abort();
}

/// KR-REQ-23.39 and KR-REQ-11.26 for the paired-device ingress: `agent.snapshot` and
/// `agent.approval.inspect` from a paired device go to the worker of the session their subject
/// names, under the device's own envelope and with the history scope of the grant the read was
/// decided under, and come back as the worker answered them: the worker is what narrows them.
/// A device whose grant lacks `session.view`, and one whose grant does not admit the subject's
/// session, are refused before anything reaches a worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_reads_an_agents_history_and_an_approval_record_under_its_grants_scope() {
    use std::sync::Arc;

    use kr_protocol::actor::ActorIngress;
    use kr_protocol::agent::{
        AgentApprovalInspectParams, AgentBindingState, AgentSnapshotEntry, AgentSnapshotParams,
        AgentSnapshotResult, AgentSubject,
    };
    use kr_protocol::error::ErrorCode;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{TimestampMs, U64};

    use crate::service::a_close_a_worker_never_answers as fake;

    let snapshot = AgentSnapshotResult {
        binding: AgentBindingState {
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(3),
            thread_id: Nullable::null(),
            turn_id: Nullable::null(),
            profile_id: Nullable::null(),
            mode: kr_protocol::broker::IntegrationMode::Gateway,
            rich_mutations_suspended: false,
            suspension_reason: Nullable::null(),
        },
        entries: vec![AgentSnapshotEntry {
            node: U64::new(2),
            kind: "message".to_owned(),
            text: "said under the grant".to_owned(),
            omitted_text_bytes: U64::ZERO,
            observed_at: TimestampMs::new(2_500),
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(3),
            turn_id: Nullable::null(),
        }],
        continuation: Nullable::null(),
        history_gap: false,
        withheld_entries: U64::new(1),
    };
    let recorded: fake::Recorded = Arc::default();
    let world = answering_worker(
        {
            let snapshot = snapshot.clone();
            Arc::new(move |request: &kr_protocol::envelope::Request| {
                match request.method.method()? {
                    Method::AgentSnapshot => ParamsValue::from_typed(&snapshot).ok(),
                    // The daemon passes a worker's answer on as it came, so any answer
                    // stands for the record here.
                    Method::AgentApprovalInspect => Some(ParamsValue::empty()),
                    _ => None,
                }
            })
        },
        Arc::clone(&recorded),
        reads_scopes(),
    )
    .await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let subject = AgentSubject {
        session_id: world.session_id,
        application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(Uuid::from_bytes(
            [5; 16],
        )),
    };
    let reads = |first: u64| {
        [
            device_request(
                first,
                Method::AgentSnapshot,
                &AgentSnapshotParams {
                    subject,
                    from_node: Nullable::null(),
                },
            ),
            device_request(
                first + 1,
                Method::AgentApprovalInspect,
                &AgentApprovalInspectParams {
                    subject,
                    resource_id: kr_protocol::ids::PendingResourceId::new(Uuid::from_bytes(
                        [6; 16],
                    )),
                },
            ),
        ]
    };

    // A device whose grant reaches back to one moment and names nothing.
    let viewer = paired(controller, 15, |grant| {
        grant.history.lower_bound_ms = Nullable::some(TimestampMs::new(2_000));
        grant.history.include_live_screen = false;
    });
    let connection = super::RemoteConnection::for_test(controller, viewer.clone());
    let [snapshot_read, record_read] = reads(1);
    assert_eq!(
        answered::<AgentSnapshotResult>(connection.read(&snapshot_read).await),
        snapshot
    );
    match connection.read(&record_read).await {
        kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
            outcome: kr_protocol::envelope::Outcome::Ok(value),
            ..
        }) => assert_eq!(value, ParamsValue::empty()),
        other => panic!("the record read was not answered: {other:?}"),
    }
    let forwarded = forwarded_reads(&recorded);
    assert_eq!(
        forwarded
            .iter()
            .map(|read| read.request.method.clone())
            .collect::<Vec<_>>(),
        vec![
            Method::AgentSnapshot.into(),
            Method::AgentApprovalInspect.into()
        ]
    );
    for read in &forwarded {
        assert_eq!(read.actor.ingress, ActorIngress::PairedDevice);
        assert_eq!(read.actor.device_id, Nullable::some(viewer.device_id));
        assert_eq!(read.actor.grant_id, Nullable::some(viewer.grant.grant_id));
        assert_eq!(
            read.history.as_ref(),
            Some(&viewer.grant.history),
            "the grant's scope travels with {}",
            read.request.method.as_str()
        );
    }

    // Without session.view, and for a session the grant does not admit, nothing reaches the
    // worker.
    let blind = paired(controller, 16, |grant| {
        grant.actions = grant
            .actions
            .iter()
            .copied()
            .filter(|right| *right != ActionRight::SessionView)
            .collect();
    });
    let elsewhere = paired(controller, 17, |grant| {
        grant.session_selector = kr_protocol::grant::SessionSelector::These {
            session_ids: [SessionId::new(kr_ipc::new_uuid())].into_iter().collect(),
        };
    });
    for (device, first) in [(blind, 3), (elsewhere, 5)] {
        let connection = super::RemoteConnection::for_test(controller, device);
        for read in reads(first) {
            let refused = refusal(connection.read(&read).await);
            assert_eq!(
                refused.code,
                ErrorCode::PermissionDenied,
                "{}: {refused:?}",
                read.method.as_str()
            );
        }
    }
    assert_eq!(
        forwarded_reads(&recorded).len(),
        2,
        "a read the grant does not admit reaches no worker"
    );
    world.serving.abort();
}

/// A control stream that keeps every frame it is handed, inside the admission that handed it over,
/// and says whether privacy mode could have been changed at that moment.
#[derive(Debug)]
struct Kept {
    frames: std::sync::Mutex<Vec<kr_protocol::envelope::ControlFrame>>,
    /// For each frame handed over, whether the privacy state `watching` could have been changed
    /// while the frame was being handed over.
    changeable: std::sync::Mutex<Vec<bool>>,
    watching: crate::privacy::PrivacyState,
}

impl Kept {
    fn watching(state: crate::privacy::PrivacyState) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            frames: std::sync::Mutex::default(),
            changeable: std::sync::Mutex::default(),
            watching: state,
        })
    }

    fn frames(&self) -> Vec<kr_protocol::envelope::ControlFrame> {
        self.frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn changeable_while_handed_over(&self) -> Vec<bool> {
        self.changeable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl super::output::FrameSink for std::sync::Arc<Kept> {
    fn send_while<'a>(
        &'a self,
        frame: &'a kr_protocol::envelope::ControlFrame,
        admits: kr_transport::codec::Admission<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>>
    {
        Box::pin(async move {
            Ok(admits(&mut || {
                self.changeable
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(self.watching.changeable_now());
                self.frames
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame.clone());
            }))
        })
    }

    fn close(&self) {}
}

/// A daemon whose one worker answers every `history.page` a device forwards with `page`, which it
/// does whatever the privacy mode of the daemon says: it is never told of a change of mode, as a
/// worker the daemon has not reached yet is not.
async fn worker_answering_pages_with(
    page: &kr_protocol::recovery::HistoryPageResult,
) -> crate::service::a_close_a_worker_never_answers::Silent {
    use std::sync::Arc;

    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = Arc::default();
    let world = answering_worker(
        {
            let page = page.clone();
            Arc::new(move |request: &kr_protocol::envelope::Request| {
                match request.method.method()? {
                    Method::HistoryPage => ParamsValue::from_typed(&page).ok(),
                    _ => None,
                }
            })
        },
        recorded,
        reads_scopes(),
    )
    .await;
    fake::acknowledged(&world.controller, world.session_id);
    world
}

/// Turns privacy mode on at the daemon as its record does, and returns once it is published.
pub(super) async fn privacy_mode_is_turned_on(controller: &crate::service::Controller) {
    let privacy = std::sync::Arc::clone(&controller.privacy);
    tokio::task::spawn_blocking(move || {
        let admitted = |write: &mut dyn FnMut() -> crate::error::Result<()>| write();
        privacy
            .enable(&[], kr_ipc::now_ms(), &admitted)
            .expect("privacy mode is turned on");
    })
    .await
    .expect("privacy mode's change ran");
}

/// A connection of a device paired to view sessions, whose history begins at `bound` and which has
/// the live screen: with a bound of zero the worker draws its attach the rows above the live screen.
fn a_viewing_pairing(
    controller: &std::sync::Arc<crate::service::Controller>,
    byte: u8,
    bound: u64,
) -> super::RemoteConnection {
    super::RemoteConnection::for_test(controller, a_viewing_device(controller, byte, bound))
}

/// As [`a_viewing_pairing`], for a connection that writes to `sink`.
fn a_viewing_pairing_writing_to(
    controller: &std::sync::Arc<crate::service::Controller>,
    byte: u8,
    bound: u64,
    sink: Box<dyn super::output::FrameSink>,
) -> super::RemoteConnection {
    super::RemoteConnection::for_test_writing_to(
        controller,
        a_viewing_device(controller, byte, bound),
        sink,
    )
}

/// A device paired to view sessions, whose history begins at `bound` and which has the live screen.
fn a_viewing_device(
    controller: &std::sync::Arc<crate::service::Controller>,
    byte: u8,
    bound: u64,
) -> crate::service::net::devices::DeviceRecord {
    paired(controller, byte, |grant| {
        grant.actions = [kr_protocol::rights::ActionRight::SessionView]
            .into_iter()
            .collect();
        grant.history.lower_bound_ms =
            Nullable::some(kr_protocol::scalars::TimestampMs::new(bound));
        grant.history.include_live_screen = true;
    })
}

/// A control stream that keeps every frame it is handed over, and whose first attempt after
/// [`Self::a_change_is_under_way_at_the_next_attempt`] finds a change of privacy mode under way that
/// is then given up: the attempt asks to be admitted while the change holds the state, so it is not
/// admitted, and the change ends with nothing published before the next attempt.
#[derive(Debug)]
struct MeetsAChangeGivenUp {
    state: crate::privacy::PrivacyState,
    under_way: std::sync::atomic::AtomicBool,
    refused_for_it: std::sync::atomic::AtomicUsize,
    frames: std::sync::Mutex<Vec<kr_protocol::envelope::ControlFrame>>,
}

impl MeetsAChangeGivenUp {
    fn new(state: crate::privacy::PrivacyState) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            state,
            under_way: std::sync::atomic::AtomicBool::new(false),
            refused_for_it: std::sync::atomic::AtomicUsize::new(0),
            frames: std::sync::Mutex::default(),
        })
    }

    fn a_change_is_under_way_at_the_next_attempt(&self) {
        self.under_way
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn refused_for_the_change(&self) -> usize {
        self.refused_for_it
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn frames(&self) -> Vec<kr_protocol::envelope::ControlFrame> {
        self.frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl super::output::FrameSink for std::sync::Arc<MeetsAChangeGivenUp> {
    fn send_while<'a>(
        &'a self,
        frame: &'a kr_protocol::envelope::ControlFrame,
        admits: kr_transport::codec::Admission<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>>
    {
        Box::pin(async move {
            // Nothing in this body waits, so the hold of the change is never kept across a wait.
            let change = self
                .under_way
                .swap(false, std::sync::atomic::Ordering::SeqCst)
                .then(|| self.state.change_to_give_up());
            let admitted = admits(&mut || {
                self.frames
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame.clone());
            });
            if change.is_some() && !admitted {
                self.refused_for_it
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(admitted)
        })
    }

    fn close(&self) {}
}

/// Runs `step` and fails the test when it has not ended within thirty seconds.
async fn within_the_bound<T>(step: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(30), step)
        .await
        .expect("the step ended within its bound")
}

/// A share of the fake worker's session that the device of `connection` has redeemed. A share never
/// gets the scope with the rows above the live screen: this one is a fixture whose history has a
/// bound of zero, as a pairing's has when it gets that scope, for the comparison with it.
fn a_viewing_share(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    connection: &super::RemoteConnection,
) -> kr_protocol::grant::Grant {
    let (mut grant, _) = crate::service::net::tests::granted(
        kr_protocol::grant::GrantExpiry::Never,
        world.controller.policy().authority_revision(),
    );
    grant.issuer_device_id = world.controller.sharing().host_device_id();
    grant.recipient_device_id = connection.device.device_id;
    grant.session_selector = kr_protocol::grant::SessionSelector::These {
        session_ids: [world.session_id].into_iter().collect(),
    };
    grant.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    grant.history.include_live_screen = true;
    world
        .controller
        .sharing()
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: grant.clone(),
                session_id: Some(world.session_id),
                issued_at_ms: 1,
                activated_at_ms: Some(2),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("the share is written");
    grant
}

/// The attach of the fake worker's session that `connection` sends, naming no grant.
fn an_attach(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    connection: &super::RemoteConnection,
    request_id: u64,
) -> MutationRequest {
    device_mutation(
        world,
        connection,
        Method::SessionAttach,
        request_id,
        ParamsValue::from_typed(&SessionAttachParams {
            session_id: world.session_id,
            mode: AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(kr_protocol::session::Dimensions::new(40, 12)),
            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
            requested: [AttachmentCapability::ObserveTerminal]
                .into_iter()
                .collect(),
        })
        .expect("encodes"),
    )
}

/// What `connection` is answered when it attaches to the fake worker's session under its pairing
/// grant.
async fn a_pairing_attaches(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    connection: &super::RemoteConnection,
    request_id: u64,
) -> kr_protocol::envelope::ControlFrame {
    connection
        .mutate(&an_attach(world, connection, request_id))
        .await
}

/// What `connection` is answered when it attaches to the fake worker's session under `share`.
async fn a_share_attaches(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    connection: &super::RemoteConnection,
    share: kr_protocol::ids::GrantId,
    request_id: u64,
) -> kr_protocol::envelope::ControlFrame {
    let mut attach = an_attach(world, connection, request_id);
    attach.grant_id = Nullable::some(share);
    connection.mutate(&attach).await
}

/// Whether `answer` is the refusal of an attach that waits for its worker to take privacy mode.
fn the_attach_waits_for_privacy_mode(answer: &kr_protocol::envelope::ControlFrame) -> bool {
    matches!(
        answer,
        kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
            outcome: kr_protocol::envelope::Outcome::Error(error),
            ..
        }) if error.code == kr_protocol::error::ErrorCode::ResourceUnavailable
            && error.message == "privacy mode has not finished turning on"
    )
}

/// Asserts that exactly one attach reached the stand-in worker, decided under `grant`: forwarded
/// under that grant's identifier, with its rights and its history scope, and under `basis`. A case
/// that only says an attach was not refused for one reason would pass whatever happened to the
/// attach.
fn one_attach_reached_the_worker(
    recorded: &crate::service::a_close_a_worker_never_answers::Recorded,
    grant: &kr_protocol::grant::Grant,
    basis: kr_protocol::local::ScreenBasis,
) {
    let frames = recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let attaches: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame {
            kr_protocol::envelope::ControlFrame::Forwarded(forwarded)
                if forwarded.mutation.method.method() == Some(Method::SessionAttach) =>
            {
                Some(forwarded)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        attaches.len(),
        1,
        "one attach reached the worker: {frames:?}"
    );
    assert_eq!(
        attaches[0].actor.grant_id,
        Nullable::some(grant.grant_id),
        "under the identifier of the grant it was decided under"
    );
    assert_eq!(
        attaches[0].grant_rights, grant.actions,
        "with the rights of the grant it was decided under"
    );
    assert_eq!(
        attaches[0].history.as_ref(),
        Some(&grant.history),
        "under the history scope of the grant it was decided under"
    );
    assert_eq!(
        attaches[0].screen_basis,
        Some(basis),
        "decided under the basis of its grant"
    );
}

/// While privacy mode is on and the session's worker has not taken it, the worker may still hold the
/// rows that the mode removes, so an attach that is drawn the rows above the live screen is refused
/// with a transient refusal that says privacy mode has not finished turning on. The daemon's record
/// has no answer from the worker, as the worker's answer is held back here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attach_with_rows_above_is_refused_while_its_worker_has_not_taken_privacy_mode() {
    use crate::service::a_close_a_worker_never_answers as fake;

    let world = fake::fake_worker(Some(std::sync::Arc::default())).await;
    let controller = &world.controller;
    let connection = a_viewing_pairing(controller, 31, 0);
    privacy_mode_is_turned_on(controller).await;
    let answer = a_pairing_attaches(&world, &connection, 1).await;
    assert!(
        the_attach_waits_for_privacy_mode(&answer),
        "an attach drawn the rows above waits for the worker: {answer:?}"
    );
    world.serving.abort();
}

/// Once the worker's answer is on record, the same attach is not refused for it: it is forwarded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attach_with_rows_above_is_not_refused_once_its_worker_has_taken_privacy_mode() {
    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = std::sync::Arc::default();
    let world = fake::fake_worker(Some(std::sync::Arc::clone(&recorded))).await;
    let controller = &world.controller;
    let connection = a_viewing_pairing(controller, 32, 0);
    privacy_mode_is_turned_on(controller).await;
    the_record_says_the_session_removed_what_privacy_mode_takes(controller, world.session_id);
    let answer = a_pairing_attaches(&world, &connection, 1).await;
    assert!(
        !the_attach_waits_for_privacy_mode(&answer),
        "an attach after the worker's answer is not held back: {answer:?}"
    );
    one_attach_reached_the_worker(
        &recorded,
        &connection.device.grant,
        kr_protocol::local::ScreenBasis::Pairing,
    );
    world.serving.abort();
}

/// Only an attach drawn the rows above waits: a pairing whose history begins later is drawn the live
/// screen alone and is not refused before the worker's answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attach_without_rows_above_is_not_refused_while_its_worker_has_not_taken_privacy_mode() {
    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = std::sync::Arc::default();
    let world = fake::fake_worker(Some(std::sync::Arc::clone(&recorded))).await;
    let controller = &world.controller;
    let connection = a_viewing_pairing(controller, 33, 1);
    privacy_mode_is_turned_on(controller).await;
    let answer = a_pairing_attaches(&world, &connection, 1).await;
    assert!(
        !the_attach_waits_for_privacy_mode(&answer),
        "an attach drawn the live screen alone does not wait: {answer:?}"
    );
    one_attach_reached_the_worker(
        &recorded,
        &connection.device.grant,
        kr_protocol::local::ScreenBasis::Pairing,
    );
    world.serving.abort();
}

/// A share is drawn the screen its issuer was shown and never the rows above the live screen, so
/// its attach is not refused before the worker's answer, though the share's own history reaches
/// every moment. The device's pairing grant gives no rows above here: the share is the grant that
/// would.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attach_under_a_share_is_not_refused_while_its_worker_has_not_taken_privacy_mode() {
    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = std::sync::Arc::default();
    let world = fake::fake_worker(Some(std::sync::Arc::clone(&recorded))).await;
    let controller = &world.controller;
    let connection = a_viewing_pairing(controller, 35, 1);
    let share = a_viewing_share(&world, &connection);
    privacy_mode_is_turned_on(controller).await;
    let answer = a_share_attaches(&world, &connection, share.grant_id, 1).await;
    assert!(
        !the_attach_waits_for_privacy_mode(&answer),
        "an attach under a share does not wait: {answer:?}"
    );
    one_attach_reached_the_worker(&recorded, &share, kr_protocol::local::ScreenBasis::Share);
    world.serving.abort();
}

/// With privacy mode off nothing waits for a worker's answer, whatever the attach is drawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attach_with_rows_above_is_not_refused_while_privacy_mode_is_off() {
    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = std::sync::Arc::default();
    let world = fake::fake_worker(Some(std::sync::Arc::clone(&recorded))).await;
    let controller = &world.controller;
    let connection = a_viewing_pairing(controller, 34, 0);
    let answer = a_pairing_attaches(&world, &connection, 1).await;
    assert!(
        !the_attach_waits_for_privacy_mode(&answer),
        "with privacy mode off an attach is not held back: {answer:?}"
    );
    one_attach_reached_the_worker(
        &recorded,
        &connection.device.grant,
        kr_protocol::local::ScreenBasis::Pairing,
    );
    world.serving.abort();
}

/// An attach drawn the rows above the live screen is stopped once its check has read the privacy
/// state, and privacy mode goes on there. The connection records the generation that the check
/// read, which is older than the one in force, so the link that relays the attach's frames finds a
/// changed generation at its first frame and ends. A record that read the generation again after
/// the stop would hold the new one, and the worker's rows would pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attach_with_rows_above_records_the_generation_its_check_read() {
    use crate::service::a_close_a_worker_never_answers as fake;

    let world = fake::fake_worker(Some(std::sync::Arc::default())).await;
    let controller = &world.controller;
    let sink = MeetsAChangeGivenUp::new(controller.privacy.state());
    let connection =
        a_viewing_pairing_writing_to(controller, 36, 0, Box::new(std::sync::Arc::clone(&sink)));
    let read_by_the_check = controller.privacy.generation_now();
    let (arrived, release) = controller.pause_after_the_privacy_check();
    let attaching = a_pairing_attaches(&world, &connection, 1);
    tokio::pin!(attaching);
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::select! {
            _ = &mut attaching => panic!("the attach was stopped once its check had read the state"),
            reached = arrived => reached.expect("the attach reaches the place it is stopped at"),
        }
    })
    .await
    .expect("the attach reaches the place it is stopped at within the bound");
    privacy_mode_is_turned_on(controller).await;
    let in_force = controller.privacy.generation_now();
    assert_ne!(
        in_force, read_by_the_check,
        "privacy mode went on while the attach was stopped"
    );
    release.send(()).expect("the attach goes on");
    let answer = within_the_bound(attaching).await;
    assert!(
        !the_attach_waits_for_privacy_mode(&answer),
        "the attach's check read the mode off, and it is forwarded: {answer:?}"
    );
    assert_eq!(
        connection.rows_above_under(),
        Some(read_by_the_check),
        "the connection holds the generation that the check read"
    );
    assert_ne!(
        connection.rows_above_under(),
        Some(controller.privacy.generation_now()),
        "so the relay finds the generation in force changed"
    );
    // The first frame the worker sends after the paused attach is refused: the relay decides it
    // again, finds the generation moved, and says the link ends, which the connection's handler
    // answers by withdrawing it. Nothing of it is delivered.
    let batch =
        kr_protocol::envelope::ControlFrame::Event(kr_protocol::envelope::ControlEvent::Keepalive);
    assert!(
        !within_the_bound(connection.relay(&batch)).await,
        "the first frame after the paused attach is refused and the link ends"
    );
    assert!(
        sink.frames().is_empty(),
        "no frame of the worker was delivered to the device"
    );
    world.serving.abort();
}

/// A change of privacy mode that is under way when a batch of rows above is handed over and is then
/// given up publishes nothing: the state is what it was, so the client may read as before, and the
/// batch goes. The first attempt finds the change holding the state and writes nothing; the relay
/// decides the batch again under the same recorded generation, and the second attempt writes it.
/// Before the change a batch goes as it does after, which shows the refusal below is the change's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_of_privacy_mode_given_up_while_a_batch_is_handed_over_lets_the_batch_go() {
    use crate::service::a_close_a_worker_never_answers as fake;

    let world = fake::fake_worker(Some(std::sync::Arc::default())).await;
    let controller = &world.controller;
    let sink = MeetsAChangeGivenUp::new(controller.privacy.state());
    let connection =
        a_viewing_pairing_writing_to(controller, 38, 0, Box::new(std::sync::Arc::clone(&sink)));
    let answer = within_the_bound(a_pairing_attaches(&world, &connection, 1)).await;
    assert!(
        !the_attach_waits_for_privacy_mode(&answer),
        "privacy mode is off, and the attach is forwarded: {answer:?}"
    );
    let in_force = controller.privacy.generation_now();
    assert_eq!(
        connection.rows_above_under(),
        Some(in_force),
        "the link is made under the generation in force"
    );
    let batch =
        kr_protocol::envelope::ControlFrame::Event(kr_protocol::envelope::ControlEvent::Keepalive);
    assert!(
        within_the_bound(connection.relay(&batch)).await,
        "a batch goes while nothing changes"
    );
    assert_eq!(sink.frames().len(), 1);
    sink.a_change_is_under_way_at_the_next_attempt();
    assert!(
        within_the_bound(connection.relay(&batch)).await,
        "a batch goes once the change that was under way is given up"
    );
    assert_eq!(
        sink.refused_for_the_change(),
        1,
        "the first attempt found the change under way and wrote nothing"
    );
    assert_eq!(sink.frames().len(), 2, "and the batch was written once");
    assert_eq!(
        controller.privacy.generation_now(),
        in_force,
        "the change that was given up published nothing"
    );
    world.serving.abort();
}

/// A worker's answer for an earlier generation of privacy mode is not an answer for the one in
/// force: the mode goes on and the worker answers, then the mode goes off and on again and the
/// worker has answered neither change, so an attach with rows above is still refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attach_with_rows_above_is_refused_while_the_answer_on_record_is_for_an_earlier_generation()
 {
    use crate::service::a_close_a_worker_never_answers as fake;

    let world = fake::fake_worker(Some(std::sync::Arc::default())).await;
    let controller = &world.controller;
    let connection = a_viewing_pairing(controller, 37, 0);
    privacy_mode_is_on_and_settled(controller, world.session_id).await;
    privacy_mode_is_turned_off(controller).await;
    privacy_mode_is_turned_on(controller).await;
    let answer = a_pairing_attaches(&world, &connection, 1).await;
    assert!(
        the_attach_waits_for_privacy_mode(&answer),
        "the answer on record is for an earlier generation, so the attach waits: {answer:?}"
    );
    world.serving.abort();
}

/// A worker's answer for the generation in force, with the other state, is not an answer for the
/// mode as it stands: privacy mode is on, and the answer on record says the worker holds the same
/// generation with the mode off, so an attach with rows above is still refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attach_with_rows_above_is_refused_while_the_answer_on_record_is_for_the_other_state() {
    use crate::service::a_close_a_worker_never_answers as fake;

    let world = fake::fake_worker(Some(std::sync::Arc::default())).await;
    let controller = &world.controller;
    let connection = a_viewing_pairing(controller, 39, 0);
    privacy_mode_is_turned_on(controller).await;
    controller
        .privacy
        .note_session_live(
            world.session_id,
            kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get()),
        )
        .expect("the session is live");
    controller
        .privacy
        .note_answer(&kr_protocol::privacy::PrivacyGenerationAck {
            session_id: world.session_id,
            generation: kr_protocol::scalars::U64::new(controller.privacy.generation_now()),
            enabled: false,
            completion: kr_protocol::privacy::PrivacyCompletion::Complete,
        })
        .expect("the worker's answer is noted");
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        a_pairing_attaches(&world, &connection, 1),
    )
    .await
    .expect("the attach is answered within the bound");
    assert!(
        the_attach_waits_for_privacy_mode(&answer),
        "the answer on record is for the other state, so the attach waits: {answer:?}"
    );
    world.serving.abort();
}

fn history_page_of(session_id: SessionId, request_id: u64) -> kr_protocol::envelope::Request {
    use kr_protocol::recovery::HistoryPageParams;
    use kr_protocol::scalars::U64;

    device_request(
        request_id,
        Method::HistoryPage,
        &HistoryPageParams {
            session_id,
            from_cursor: U64::ZERO,
            max_bytes: U64::new(4096),
        },
    )
}

fn a_page_of_retained_output() -> kr_protocol::recovery::HistoryPageResult {
    use kr_protocol::scalars::{Bytes, U64};

    kr_protocol::recovery::HistoryPageResult {
        from_cursor: U64::new(0),
        next_cursor: U64::new(16),
        bytes: Bytes::new(b"retained output!".to_vec()),
        oldest_retained_cursor: U64::new(0),
        gap: Nullable::null(),
    }
}

/// A device paired with a grant that reaches retained output from a moment, and a connection of
/// its own that keeps what it is written.
fn viewing_connection(
    controller: &std::sync::Arc<crate::service::Controller>,
    byte: u8,
) -> (super::RemoteConnection, std::sync::Arc<Kept>) {
    let viewer = paired(controller, byte, |grant| {
        grant.history.lower_bound_ms =
            Nullable::some(kr_protocol::scalars::TimestampMs::new(2_000));
        grant.history.include_live_screen = true;
    });
    let kept = Kept::watching(controller.privacy.state().clone());
    let connection = super::RemoteConnection::for_test_writing_to(
        controller,
        viewer,
        Box::new(std::sync::Arc::clone(&kept)),
    );
    (connection, kept)
}

/// A page of retained output goes to a device whole when no change of privacy mode falls between the
/// worker's answer and the write, and the write holds the privacy state while the bytes are handed
/// over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_is_written_whole_under_the_privacy_state_it_was_read_in_and_holds_it_while_it_goes()
{
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::recovery::HistoryPageResult;

    let page = a_page_of_retained_output();
    let world = worker_answering_pages_with(&page).await;
    let controller = &world.controller;
    let (connection, kept) = viewing_connection(controller, 61);

    let answer = connection
        .answer_now(ControlFrame::Request(history_page_of(world.session_id, 1)))
        .await
        .expect("an answer");
    assert!(
        connection.write_answer(connection.output(), answer).await,
        "the connection stands"
    );
    let written: HistoryPageResult = answered(kept.frames()[0].clone());
    assert_eq!(written, page);
    assert_eq!(
        kept.changeable_while_handed_over(),
        [false],
        "privacy mode could not be changed while the page was handed over"
    );
    assert!(
        kept.watching
            .changeable_within(std::time::Duration::from_secs(30)),
        "and can be once it has been, whatever else reads the state"
    );
    world.serving.abort();
}

/// A wait for the link's loss that is made after the link was released resolves at once. The
/// release's notification was given before the wait was made, so a wait that only listened for it
/// would never end, and the connection that waits would never end either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wait_for_the_links_loss_made_after_its_release_resolves() {
    use kr_protocol::envelope::ControlFrame;

    let page = a_page_of_retained_output();
    let world = worker_answering_pages_with(&page).await;
    let (connection, _kept) = viewing_connection(&world.controller, 62);
    connection
        .answer_now(ControlFrame::Request(history_page_of(world.session_id, 1)))
        .await
        .expect("an answer");
    connection.release().await;

    tokio::time::timeout(std::time::Duration::from_secs(10), connection.link_lost())
        .await
        .expect("a wait made after the release resolves");
    world.serving.abort();
}

/// A connection that has not opened a link has none to lose, and its wait goes on: it is the
/// connection that has not attached yet, and ending it would end every such connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_that_never_had_a_link_waits_for_its_first() {
    let page = a_page_of_retained_output();
    let world = worker_answering_pages_with(&page).await;
    let (connection, _kept) = viewing_connection(&world.controller, 63);

    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(300),
            connection.link_lost()
        )
        .await
        .is_err(),
        "a connection with no link yet does not end itself"
    );
    world.serving.abort();
}

/// A page the worker answered while privacy mode was off is withheld when privacy mode is turned on
/// before the page is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_a_worker_answered_is_withheld_when_privacy_mode_starts_before_it_is_sent() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::recovery::HistoryPageResult;

    let page = a_page_of_retained_output();
    let world = worker_answering_pages_with(&page).await;
    let controller = &world.controller;
    let (connection, kept) = viewing_connection(controller, 62);

    // Read under the state it will be written after, then held at the writer while the mode starts.
    let answer = connection
        .answer_now(ControlFrame::Request(history_page_of(world.session_id, 1)))
        .await
        .expect("an answer");
    let turn = connection.output.hold_the_turn().await;
    let (stands, ()) = tokio::join!(
        connection.write_answer(connection.output(), answer),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while connection.output.writes_queued() < 1 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the answer is waiting for the writer");
            privacy_mode_is_turned_on(controller).await;
            drop(turn);
        }
    );
    assert!(stands, "the connection stands");
    let withheld: HistoryPageResult = answered(kept.frames()[0].clone());
    assert!(
        withheld.bytes.as_slice().is_empty(),
        "none of the output goes once privacy mode has started: {withheld:?}"
    );
    let gap = withheld
        .gap
        .0
        .expect("the range the page covered is said to be gone");
    assert_eq!(
        (gap.from_cursor.get(), gap.to_cursor.get()),
        (0, 16),
        "{gap:?}"
    );
    world.serving.abort();
}

/// A daemon whose store holds a description a model wrote of the session its worker serves.
async fn world_holding_a_generated_description()
-> crate::service::a_close_a_worker_never_answers::Silent {
    let world = worker_answering_pages_with(&a_page_of_retained_output()).await;
    world
        .controller
        .descriptions()
        .store()
        .publish(
            &world.session_id,
            &crate::describe::tests::generated(
                "Pairing check",
                kr_worker::privacy::PrivacyGeneration::new(0),
            ),
            900,
        )
        .expect("a description");
    world
}

/// A device paired with a grant that reaches the whole of a session, and a connection of its own
/// that keeps what it is written.
fn describing_connection(
    controller: &std::sync::Arc<crate::service::Controller>,
    byte: u8,
) -> (super::RemoteConnection, std::sync::Arc<Kept>) {
    let viewer = paired(controller, byte, |_| {});
    let kept = Kept::watching(controller.privacy.state().clone());
    let connection = super::RemoteConnection::for_test_writing_to(
        controller,
        viewer,
        Box::new(std::sync::Arc::clone(&kept)),
    );
    (connection, kept)
}

fn describe_request_of(session_id: SessionId, request_id: u64) -> kr_protocol::envelope::Request {
    device_request(
        request_id,
        Method::SessionDescribe,
        &kr_protocol::describe::SessionDescribeParams { session_id },
    )
}

/// KR-REQ-24.28: a description a model wrote of a session goes to a device whole when no change of
/// privacy mode falls between the read and the write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_description_is_written_whole_under_the_privacy_state_it_was_read_in() {
    use kr_protocol::describe::{LabelSource, SessionDescribeResult};
    use kr_protocol::envelope::ControlFrame;

    let world = world_holding_a_generated_description().await;
    let controller = &world.controller;
    let (connection, kept) = describing_connection(controller, 63);

    let answer = connection
        .answer_now(ControlFrame::Request(describe_request_of(
            world.session_id,
            1,
        )))
        .await
        .expect("an answer");
    let stands = connection.write_answer(connection.output(), answer).await;
    assert!(stands, "the connection stands");
    let written: SessionDescribeResult = answered(kept.frames()[0].clone());
    assert_eq!(written.source, LabelSource::Generated, "{written:?}");
    assert_eq!(written.title, "Pairing check", "{written:?}");
    assert!(written.activity_text.0.is_some(), "{written:?}");
    world.serving.abort();
}

/// KR-REQ-24.28: a description a model wrote that was read while privacy mode was off is not
/// published after privacy mode has started, and the device is told the answer without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_description_is_withheld_when_privacy_mode_starts_before_it_is_sent() {
    use kr_protocol::describe::{LabelSource, SessionDescribeResult};
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let world = world_holding_a_generated_description().await;
    let controller = &world.controller;
    let (connection, kept) = describing_connection(controller, 64);

    // Read while privacy mode is off, then held at the writer while the mode starts.
    let answer = connection
        .answer_now(ControlFrame::Request(describe_request_of(
            world.session_id,
            1,
        )))
        .await
        .expect("an answer");
    let turn = connection.output.hold_the_turn().await;
    let (stands, ()) = tokio::join!(
        connection.write_answer(connection.output(), answer),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while connection.output.writes_queued() < 1 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the answer is waiting for the writer");
            privacy_mode_is_turned_on(controller).await;
            drop(turn);
        }
    );
    assert!(stands, "the connection stands");
    assert!(
        matches!(
            &kept.frames()[0],
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "the device is told the answer without what a model wrote: {:?}",
        kept.frames()[0]
    );
    let withheld: SessionDescribeResult = answered(kept.frames()[0].clone());
    assert_eq!(
        withheld.source,
        LabelSource::Metadata,
        "what a model wrote is not published once privacy mode has started: {withheld:?}"
    );
    assert_ne!(withheld.title, "Pairing check", "{withheld:?}");
    assert!(withheld.activity_text.0.is_none(), "{withheld:?}");
    assert!(withheld.provenance.0.is_none(), "{withheld:?}");
    world.serving.abort();
}

/// What a paired device is told of a session when nothing a model wrote may be shown: the title
/// the session's metadata gives, and none of a description's activity, provenance or freshness.
fn assert_metadata_only(told: &kr_protocol::describe::SessionDescribeResult) {
    use kr_protocol::describe::{DescriptionFreshness, LabelSource};

    assert_eq!(told.source, LabelSource::Metadata, "{told:?}");
    assert_ne!(told.title, "Pairing check", "{told:?}");
    assert!(told.activity_text.0.is_none(), "{told:?}");
    assert!(told.provenance.0.is_none(), "{told:?}");
    assert!(told.last_success_ms.0.is_none(), "{told:?}");
    assert_eq!(told.freshness, DescriptionFreshness::None, "{told:?}");
}

/// KR-REQ-24.27: a paired device that asks for a session's description while privacy mode is on
/// is told the metadata-only title and nothing a model wrote, though the store still holds a
/// description under the generation now in force, as one a model's write that was in flight when
/// privacy mode started would leave.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_is_told_a_metadata_only_title_while_privacy_mode_is_on() {
    use kr_protocol::describe::SessionDescribeResult;
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let world = world_holding_a_generated_description().await;
    let controller = &world.controller;
    privacy_mode_is_turned_on(controller).await;
    let in_force = controller.privacy.state().reading().published();
    assert!(in_force.private, "privacy mode is on: {in_force:?}");
    controller
        .descriptions()
        .store()
        .publish(
            &world.session_id,
            &crate::describe::tests::generated("Pairing check", in_force.generation),
            1_000,
        )
        .expect("a description a late write left");
    let left = controller
        .descriptions()
        .store()
        .generated(&world.session_id)
        .expect("the store is read");
    assert!(
        left.is_some_and(|record| record.generation == in_force.generation),
        "set-up: the store holds a description under the generation in force"
    );
    let (connection, kept) = describing_connection(controller, 65);

    let answer = connection
        .answer_now(ControlFrame::Request(describe_request_of(
            world.session_id,
            1,
        )))
        .await
        .expect("an answer");
    assert!(
        connection.write_answer(connection.output(), answer).await,
        "the connection stands"
    );
    assert!(
        matches!(
            &kept.frames()[0],
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "the device is told the answer: {:?}",
        kept.frames()[0]
    );
    let told: SessionDescribeResult = answered(kept.frames()[0].clone());
    assert_metadata_only(&told);
    world.serving.abort();
}

/// KR-REQ-24.27: a paired device that asks for a session's description is told the metadata-only
/// title and nothing a model wrote when privacy mode is turned on after the description was read
/// and before the answer is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_is_told_a_metadata_only_title_when_privacy_mode_starts_before_the_send() {
    use kr_protocol::describe::SessionDescribeResult;
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let world = world_holding_a_generated_description().await;
    let controller = &world.controller;
    let (connection, kept) = describing_connection(controller, 66);

    // Read while privacy mode is off, then held at the writer while the mode starts.
    let answer = connection
        .answer_now(ControlFrame::Request(describe_request_of(
            world.session_id,
            1,
        )))
        .await
        .expect("an answer");
    let turn = connection.output.hold_the_turn().await;
    let (stands, ()) = tokio::join!(
        connection.write_answer(connection.output(), answer),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while connection.output.writes_queued() < 1 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the answer is waiting for the writer");
            privacy_mode_is_turned_on(controller).await;
            drop(turn);
        }
    );
    assert!(stands, "the connection stands");
    assert!(
        controller.privacy.state().reading().published().private,
        "privacy mode is on once the answer is written"
    );
    assert!(
        matches!(
            &kept.frames()[0],
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "the device is told the answer: {:?}",
        kept.frames()[0]
    );
    let told: SessionDescribeResult = answered(kept.frames()[0].clone());
    assert_metadata_only(&told);
    world.serving.abort();
}

/// An agent's retained entries as a worker answers a read of them.
fn a_snapshot_of_retained_entries() -> kr_protocol::agent::AgentSnapshotResult {
    use kr_protocol::agent::{AgentBindingState, AgentSnapshotEntry, AgentSnapshotResult};
    use kr_protocol::scalars::{TimestampMs, U64};

    AgentSnapshotResult {
        binding: AgentBindingState {
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(3),
            thread_id: Nullable::null(),
            turn_id: Nullable::null(),
            profile_id: Nullable::null(),
            mode: kr_protocol::broker::IntegrationMode::Gateway,
            rich_mutations_suspended: false,
            suspension_reason: Nullable::null(),
        },
        entries: vec![AgentSnapshotEntry {
            node: U64::new(2),
            kind: "message".to_owned(),
            text: "retained entry".to_owned(),
            omitted_text_bytes: U64::ZERO,
            observed_at: TimestampMs::new(2_500),
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(3),
            turn_id: Nullable::null(),
        }],
        // Where a reader continues, so that the withheld answer is seen to take it away.
        continuation: Nullable::some(kr_protocol::semantic::SemanticContinuation {
            limit: kr_protocol::semantic::SemanticLimit::Nodes,
            limit_value: U64::new(1),
            from_node: U64::new(3),
            nodes: U64::new(1),
            bytes: U64::new(14),
        }),
        history_gap: false,
        withheld_entries: U64::new(1),
    }
}

/// A daemon whose session's worker answers a read of an agent's retained entries with `snapshot`.
async fn worker_answering_a_snapshot_with(
    snapshot: &kr_protocol::agent::AgentSnapshotResult,
) -> crate::service::a_close_a_worker_never_answers::Silent {
    use std::sync::Arc;

    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = Arc::default();
    let world = answering_worker(
        {
            let snapshot = snapshot.clone();
            Arc::new(move |request: &kr_protocol::envelope::Request| {
                match request.method.method()? {
                    Method::AgentSnapshot => ParamsValue::from_typed(&snapshot).ok(),
                    _ => None,
                }
            })
        },
        recorded,
        reads_scopes(),
    )
    .await;
    fake::acknowledged(&world.controller, world.session_id);
    world
}

fn snapshot_request_of(session_id: SessionId, request_id: u64) -> kr_protocol::envelope::Request {
    device_request(
        request_id,
        Method::AgentSnapshot,
        &kr_protocol::agent::AgentSnapshotParams {
            subject: kr_protocol::agent::AgentSubject {
                session_id,
                application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(
                    Uuid::from_bytes([5; 16]),
                ),
            },
            from_node: Nullable::null(),
        },
    )
}

/// KR-REQ-24.28: an agent's retained entries go to a device whole when no change of privacy mode
/// falls between the worker's answer and the write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_is_written_whole_under_the_privacy_state_it_was_read_in() {
    use kr_protocol::agent::AgentSnapshotResult;
    use kr_protocol::envelope::ControlFrame;

    let snapshot = a_snapshot_of_retained_entries();
    let world = worker_answering_a_snapshot_with(&snapshot).await;
    let controller = &world.controller;
    let (connection, kept) = viewing_connection(controller, 65);

    let answer = connection
        .answer_now(ControlFrame::Request(snapshot_request_of(
            world.session_id,
            1,
        )))
        .await
        .expect("an answer");
    let stands = connection.write_answer(connection.output(), answer).await;
    assert!(stands, "the connection stands");
    let written: AgentSnapshotResult = answered(kept.frames()[0].clone());
    assert_eq!(written, snapshot);
    world.serving.abort();
}

/// KR-REQ-24.28: an agent's retained entries that a worker answered while privacy mode was off are
/// not published after privacy mode has started, and the device is told the entries are gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_a_worker_answered_is_withheld_when_privacy_mode_starts_before_it_is_sent() {
    use kr_protocol::agent::AgentSnapshotResult;
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let snapshot = a_snapshot_of_retained_entries();
    let world = worker_answering_a_snapshot_with(&snapshot).await;
    let controller = &world.controller;
    let (connection, kept) = viewing_connection(controller, 66);

    // Read while privacy mode is off, then held at the writer while the mode starts.
    let answer = connection
        .answer_now(ControlFrame::Request(snapshot_request_of(
            world.session_id,
            1,
        )))
        .await
        .expect("an answer");
    let turn = connection.output.hold_the_turn().await;
    let (stands, ()) = tokio::join!(
        connection.write_answer(connection.output(), answer),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while connection.output.writes_queued() < 1 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the answer is waiting for the writer");
            privacy_mode_is_turned_on(controller).await;
            drop(turn);
        }
    );
    assert!(stands, "the connection stands");
    assert!(
        matches!(
            &kept.frames()[0],
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "the device is told the entries are gone: {:?}",
        kept.frames()[0]
    );
    let withheld: AgentSnapshotResult = answered(kept.frames()[0].clone());
    assert!(
        withheld.entries.is_empty(),
        "no entry goes once privacy mode has started: {withheld:?}"
    );
    assert!(withheld.history_gap, "the range is said to be gone");
    assert_eq!(
        withheld.continuation,
        Nullable::null(),
        "the cursor into the removed entries goes"
    );
    assert_eq!(withheld.binding, snapshot.binding);
    assert_eq!(
        withheld.withheld_entries,
        kr_protocol::scalars::U64::ZERO,
        "a count of the removed generation is no fact"
    );
    world.serving.abort();
}

/// KR-REQ-24.28: an agent's retained entries that a worker answered while privacy mode was already
/// on are not published, though the worker was never told of the mode: the device is told the
/// entries are gone, and nothing is waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_read_with_privacy_mode_already_on_is_withheld() {
    use kr_protocol::agent::AgentSnapshotResult;
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let snapshot = a_snapshot_of_retained_entries();
    let world = worker_answering_a_snapshot_with(&snapshot).await;
    let controller = &world.controller;
    let (connection, kept) = viewing_connection(controller, 79);

    privacy_mode_is_turned_on(controller).await;
    let answer = connection
        .answer_now(ControlFrame::Request(snapshot_request_of(
            world.session_id,
            1,
        )))
        .await
        .expect("an answer");
    let stands = connection.write_answer(connection.output(), answer).await;
    assert!(stands, "the connection stands");
    assert!(
        matches!(
            &kept.frames()[0],
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "the device is told the entries are gone: {:?}",
        kept.frames()[0]
    );
    let withheld: AgentSnapshotResult = answered(kept.frames()[0].clone());
    assert!(
        withheld.entries.is_empty(),
        "no entry goes while privacy mode is on: {withheld:?}"
    );
    assert!(withheld.history_gap, "the range is said to be gone");
    assert_eq!(
        withheld.continuation,
        Nullable::null(),
        "the cursor into the removed entries goes"
    );
    assert_eq!(withheld.binding, snapshot.binding);
    world.serving.abort();
}

/// A daemon whose session has two changes since a device's last visit, and a summary of them that
/// a model wrote.
async fn world_holding_a_summary_of_changes()
-> crate::service::a_close_a_worker_never_answers::Silent {
    use kr_attention::{EventCursor, EventKind, SourceEvent};
    use kr_protocol::attention::AttentionSource;
    use kr_protocol::scalars::TimestampMs;

    let world = worker_answering_pages_with(&a_page_of_retained_output()).await;
    let controller = &world.controller;
    let events: Vec<SourceEvent> = [1_000_u64, 1_010]
        .iter()
        .zip(1_u64..)
        .map(|(at_ms, sequence)| {
            SourceEvent::new(
                EventCursor::new(AttentionSource::Semantic, sequence),
                TimestampMs::new(*at_ms),
                EventKind::CommandCompleted {
                    session_id: world.session_id,
                    command: "cargo test".to_owned(),
                    exit_code: 0,
                },
            )
        })
        .collect();
    controller
        .attention()
        .observe(&events)
        .expect("the changes are recorded");
    let host = controller.descriptions().host().expect("a host").clone();
    let profile = host.profile().expect("the host selected a profile");
    controller
        .descriptions()
        .store()
        .publish_summary(&kr_describe::summary::SummaryRecord {
            session_id: world.session_id,
            cursor: kr_describe::context::CursorInterval::new(0, 2),
            from_ms: 1_000,
            to_ms: 1_010,
            text: kr_describe::metadata::SummaryText::new("Two commands ran").expect("a summary"),
            profile_id: profile.profile_id().to_owned(),
            profile_revision: profile.revision(),
            generation: controller.privacy.state().now().generation,
            produced_at_ms: 1,
        })
        .expect("the summary is kept");
    world
}

/// A device whose grant's history reaches back to the first moment, so that it is served what a
/// model wrote of the changes, and a connection of its own that keeps what it is written.
fn summarising_connection(
    controller: &std::sync::Arc<crate::service::Controller>,
    byte: u8,
) -> (super::RemoteConnection, std::sync::Arc<Kept>) {
    let viewer = paired(controller, byte, |grant| {
        grant.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    });
    let kept = Kept::watching(controller.privacy.state().clone());
    let connection = super::RemoteConnection::for_test_writing_to(
        controller,
        viewer,
        Box::new(std::sync::Arc::clone(&kept)),
    );
    (connection, kept)
}

fn changed_request_of(session_id: SessionId, request_id: u64) -> kr_protocol::envelope::Request {
    device_request(
        request_id,
        Method::VisitChanged,
        &kr_protocol::attention::VisitChangedParams {
            session_id,
            max_changes: kr_protocol::scalars::U64::new(50),
            summarise: true,
        },
    )
}

/// KR-REQ-24.28: the summary of what changed in a session, which a model wrote, goes to a device
/// whole when no change of privacy mode falls between the read and the write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_summary_of_changes_is_written_whole_under_the_privacy_state_it_was_read_in() {
    use kr_protocol::attention::VisitChangedResult;
    use kr_protocol::envelope::ControlFrame;

    let world = world_holding_a_summary_of_changes().await;
    let controller = &world.controller;
    let (connection, kept) = summarising_connection(controller, 67);

    let answer = connection
        .answer_now(ControlFrame::Request(changed_request_of(
            world.session_id,
            1,
        )))
        .await
        .expect("an answer");
    let stands = connection.write_answer(connection.output(), answer).await;
    assert!(stands, "the connection stands");
    let written: VisitChangedResult = answered(kept.frames()[0].clone());
    assert_eq!(
        written.summary.0.map(|summary| summary.text),
        Some("Two commands ran".to_owned()),
        "the answer carries the summary"
    );
    world.serving.abort();
}

/// KR-REQ-24.28: a summary of changes that was read while privacy mode was off is not published
/// after privacy mode has started, and the device is told the same answer without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_summary_of_changes_is_withheld_when_privacy_mode_starts_before_it_is_sent() {
    use kr_protocol::attention::VisitChangedResult;
    use kr_protocol::envelope::ControlFrame;

    let world = world_holding_a_summary_of_changes().await;
    let controller = &world.controller;
    let (connection, kept) = summarising_connection(controller, 68);

    // Read while privacy mode is off, then held at the writer while the mode starts.
    let answer = connection
        .answer_now(ControlFrame::Request(changed_request_of(
            world.session_id,
            1,
        )))
        .await
        .expect("an answer");
    let turn = connection.output.hold_the_turn().await;
    let (stands, ()) = tokio::join!(
        connection.write_answer(connection.output(), answer),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while connection.output.writes_queued() < 1 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the answer is waiting for the writer");
            privacy_mode_is_turned_on(controller).await;
            drop(turn);
        }
    );
    assert!(stands, "the connection stands");
    let withheld: VisitChangedResult = answered(kept.frames()[0].clone());
    assert!(
        withheld.summary.0.is_none(),
        "what a model wrote is not published once privacy mode has started: {withheld:?}"
    );
    assert_eq!(withheld.changes.len(), 2, "the changes themselves are told");
    world.serving.abort();
}

/// A device paired with every right but the voice right, a voice grant of its own, and a connection
/// of its own that keeps what it is written.
fn voicing_connection(
    controller: &std::sync::Arc<crate::service::Controller>,
    byte: u8,
) -> (super::RemoteConnection, std::sync::Arc<Kept>) {
    let viewer = paired(controller, byte, |grant| {
        grant.actions = kr_protocol::rights::ActionRight::ALL
            .iter()
            .copied()
            .filter(|right| *right != kr_protocol::rights::ActionRight::VoiceUse)
            .collect();
        grant.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    });
    // The voice grant of its own that the ordinary grant narrows.
    controller
        .sharing()
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: kr_protocol::grant::Grant {
                    grant_id: kr_protocol::ids::GrantId::new(kr_ipc::new_uuid()),
                    issuer_device_id: controller.sharing().host_device_id(),
                    actions: [
                        kr_protocol::rights::ActionRight::VoiceUse,
                        kr_protocol::rights::ActionRight::SessionView,
                    ]
                    .into_iter()
                    .collect(),
                    ..viewer.grant.clone()
                },
                session_id: None,
                issued_at_ms: 1,
                activated_at_ms: Some(1),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("a live voice grant");
    let kept = Kept::watching(controller.privacy.state().clone());
    let connection = super::RemoteConnection::for_test_writing_to(
        controller,
        viewer,
        Box::new(std::sync::Arc::clone(&kept)),
    );
    (connection, kept)
}

/// A daemon whose session's worker answers the privacy notice at once and the daemon's own
/// `session.read`, and refuses every forwarded read, which is the world of a voice call's context:
/// the context is read from the daemon's own stores and the worker's session read, and the tick's
/// notice does not hold the worker's one link while a read waits for it.
async fn worker_for_a_voice_call() -> crate::service::a_close_a_worker_never_answers::Silent {
    use crate::service::a_close_a_worker_never_answers as fake;

    let world = a_worker_answering(
        std::sync::Arc::new(|_| None),
        std::sync::Arc::default(),
        reads_scopes(),
        what_a_worker_refuses_with_when_its_test_gave_it_nothing(),
        true,
    )
    .await;
    fake::acknowledged(&world.controller, world.session_id);
    world
}

/// A managed voice service that answers without a network call, the one the daemon's voice suites
/// share.
#[path = "../../../tests/voice_provider/mod.rs"]
mod voice_provider;

mod draft_revision;

/// A call that the device of `connection` has started over `session_id`, which the daemon's voice
/// service answers a read of the session's context for.
async fn a_voice_call_over(
    controller: &std::sync::Arc<crate::service::Controller>,
    connection: &super::RemoteConnection,
    session_id: SessionId,
) -> kr_protocol::ids::VoiceSessionId {
    use kr_protocol::voice::{
        VoiceGrantParams, VoicePrepareParams, VoiceStartOutcome, VoiceStartParams,
    };

    controller.voice().attach_provider(Some(std::sync::Arc::new(
        voice_provider::OfflineProvider::default(),
    )));
    let device_id = connection.device.device_id;
    let coordinator = controller.voice().coordinator();
    let revision = controller.policy().authority_revision();
    coordinator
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
    let prepared = coordinator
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
    let started = coordinator
        .start(
            device_id,
            ActionId::new(Uuid::from_bytes([9; 16])),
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
    session.voice_session_id
}

/// The read a voice call makes of a session's context, answered by the daemon's voice service and
/// not yet written.
async fn a_voice_context_read_waiting_to_be_written(
    connection: &super::RemoteConnection,
    voice_session_id: kr_protocol::ids::VoiceSessionId,
    session_id: SessionId,
) -> super::Answered {
    use kr_protocol::envelope::ControlFrame;

    connection
        .answer_now(ControlFrame::Request(device_request(
            1,
            Method::VoiceContext,
            &kr_protocol::voice::VoiceContextParams {
                voice_session_id,
                session_id,
                selected: CanonicalSet::new(),
                delegation_id: Nullable::null(),
            },
        )))
        .await
        .expect("an answer")
}

/// What a context read waiting to be written is written as, with `between` done once the frame
/// waits for the writer.
async fn a_voice_context_written_after<Between: std::future::Future<Output = ()>>(
    connection: &super::RemoteConnection,
    kept: &Kept,
    answer: super::Answered,
    between: impl FnOnce() -> Between,
) -> kr_protocol::envelope::ControlFrame {
    let turn = connection.output.hold_the_turn().await;
    let (stands, ()) = tokio::join!(
        connection.write_answer(connection.output(), answer),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while connection.output.writes_queued() < 1 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the answer is waiting for the writer");
            between().await;
            drop(turn);
        }
    );
    assert!(stands, "the connection stands");
    kept.frames()[0].clone()
}

/// The words and code of the refusal a context that privacy mode moved under is given.
fn a_context_refused_as_moved(frame: &kr_protocol::envelope::ControlFrame) {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let ControlFrame::Response(Response {
        outcome: Outcome::Error(refusal),
        ..
    }) = frame
    else {
        panic!("no context goes once privacy mode has moved: {frame:?}");
    };
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::ResourceUnavailable
    );
    assert_eq!(refusal.message, crate::voice::CONTEXT_MOVED);
}

/// KR-REQ-24.28: a context for a voice call goes to a device as it was read when no change of
/// privacy mode falls between the read and the write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_context_is_written_whole_under_the_privacy_state_it_was_read_in() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let world = worker_for_a_voice_call().await;
    let (connection, kept) = voicing_connection(&world.controller, 69);
    let call = a_voice_call_over(&world.controller, &connection, world.session_id).await;
    let answer =
        a_voice_context_read_waiting_to_be_written(&connection, call, world.session_id).await;
    assert!(
        answer
            .asked
            .as_ref()
            .is_some_and(|asked| asked.read_under.is_some()),
        "the read is held to the privacy state it began under: {:?}",
        answer.frame
    );
    let frame = a_voice_context_written_after(&connection, &kept, answer, || async {}).await;
    let ControlFrame::Response(Response {
        outcome: Outcome::Ok(value),
        ..
    }) = frame
    else {
        panic!("the context is written: {frame:?}");
    };
    value
        .to_typed::<kr_protocol::voice::VoiceContextResult>()
        .expect("a context of the declared shape");
    world.serving.abort();
}

/// KR-REQ-24.28: a context for a voice call that was read while privacy mode was off is not sent
/// after privacy mode has started: the device is told that none was sent, in the words the read's
/// own refusal has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_context_is_refused_when_privacy_mode_starts_before_it_is_sent() {
    let world = worker_for_a_voice_call().await;
    let controller = &world.controller;
    let (connection, kept) = voicing_connection(controller, 70);
    let call = a_voice_call_over(controller, &connection, world.session_id).await;
    let answer =
        a_voice_context_read_waiting_to_be_written(&connection, call, world.session_id).await;
    let frame = a_voice_context_written_after(&connection, &kept, answer, || {
        privacy_mode_is_turned_on(controller)
    })
    .await;
    assert!(
        matches!(
            &frame,
            kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Error(_),
                ..
            })
        ),
        "no context goes once privacy mode has moved: {frame:?}"
    );
    a_context_refused_as_moved(&frame);
    world.serving.abort();
}

/// Privacy mode on at the daemon, and the daemon's record saying that the session's worker was told
/// the generation in force and said its cleanup is complete, so that privacy mode can be turned off
/// again.
async fn privacy_mode_is_on_and_settled(
    controller: &crate::service::Controller,
    session_id: SessionId,
) {
    privacy_mode_is_turned_on(controller).await;
    the_record_says_the_session_removed_what_privacy_mode_takes(controller, session_id);
}

/// The daemon's record says that the session's worker was told the generation in force and said its
/// cleanup is complete. The worker itself is told nothing here.
fn the_record_says_the_session_removed_what_privacy_mode_takes(
    controller: &crate::service::Controller,
    session_id: SessionId,
) {
    controller
        .privacy
        .note_session_live(
            session_id,
            kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get()),
        )
        .expect("the session is live");
    controller
        .privacy
        .note_answer(&kr_protocol::privacy::PrivacyGenerationAck {
            session_id,
            generation: kr_protocol::scalars::U64::new(
                controller.privacy.state().now().generation.get(),
            ),
            enabled: true,
            completion: kr_protocol::privacy::PrivacyCompletion::Complete,
        })
        .expect("the worker's answer is noted");
}

/// Turns privacy mode off at the daemon as its record does, and returns once it is published.
async fn privacy_mode_is_turned_off(controller: &crate::service::Controller) {
    let privacy = std::sync::Arc::clone(&controller.privacy);
    tokio::task::spawn_blocking(move || {
        let admitted = |write: &mut dyn FnMut() -> crate::error::Result<()>| write();
        privacy
            .disable(kr_ipc::now_ms(), &admitted)
            .expect("privacy mode is turned off");
    })
    .await
    .expect("privacy mode's change ran");
}

/// KR-REQ-24.28: a context read while privacy mode is on carries none of what privacy mode takes, so
/// it is written for as long as that same state stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_context_read_with_privacy_mode_on_is_written_while_the_mode_stands() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let world = worker_for_a_voice_call().await;
    let controller = &world.controller;
    privacy_mode_is_on_and_settled(controller, world.session_id).await;
    let (connection, kept) = voicing_connection(controller, 75);
    let call = a_voice_call_over(controller, &connection, world.session_id).await;
    let answer =
        a_voice_context_read_waiting_to_be_written(&connection, call, world.session_id).await;
    assert!(
        answer
            .asked
            .as_ref()
            .is_some_and(|asked| asked.read_under.is_some()),
        "a read begun with privacy mode on is held to that state too: {:?}",
        answer.frame
    );
    let frame = a_voice_context_written_after(&connection, &kept, answer, || async {}).await;
    let ControlFrame::Response(Response {
        outcome: Outcome::Ok(value),
        ..
    }) = frame
    else {
        panic!("the context is written while the mode stands: {frame:?}");
    };
    value
        .to_typed::<kr_protocol::voice::VoiceContextResult>()
        .expect("a context of the declared shape");
    world.serving.abort();
}

/// KR-REQ-24.28: a context read while privacy mode is on is not sent once privacy mode has gone
/// off: what the daemon reads after that is of a later state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_context_read_with_privacy_mode_on_is_refused_when_the_mode_goes_off_before_it_is_sent()
 {
    let world = worker_for_a_voice_call().await;
    let controller = &world.controller;
    privacy_mode_is_on_and_settled(controller, world.session_id).await;
    let (connection, kept) = voicing_connection(controller, 76);
    let call = a_voice_call_over(controller, &connection, world.session_id).await;
    let answer =
        a_voice_context_read_waiting_to_be_written(&connection, call, world.session_id).await;
    let frame = a_voice_context_written_after(&connection, &kept, answer, || {
        privacy_mode_is_turned_off(controller)
    })
    .await;
    assert!(
        matches!(
            &frame,
            kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Error(_),
                ..
            })
        ),
        "no context goes once privacy mode has moved: {frame:?}"
    );
    a_context_refused_as_moved(&frame);
    world.serving.abort();
}

/// KR-REQ-24.28: a context read while privacy mode is on is not sent when privacy mode has gone off
/// and on again before the write: the state at the write is not the state the read began under, and
/// the case reads nothing between the two changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_context_read_with_privacy_mode_on_is_refused_when_the_mode_goes_off_and_on_again_before_it_is_sent()
 {
    let world = worker_for_a_voice_call().await;
    let controller = &world.controller;
    privacy_mode_is_on_and_settled(controller, world.session_id).await;
    let (connection, kept) = voicing_connection(controller, 77);
    let call = a_voice_call_over(controller, &connection, world.session_id).await;
    let answer =
        a_voice_context_read_waiting_to_be_written(&connection, call, world.session_id).await;
    let frame = a_voice_context_written_after(&connection, &kept, answer, || async {
        privacy_mode_is_turned_off(controller).await;
        privacy_mode_is_turned_on(controller).await;
    })
    .await;
    assert!(
        matches!(
            &frame,
            kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Error(_),
                ..
            })
        ),
        "no context goes once privacy mode has moved: {frame:?}"
    );
    a_context_refused_as_moved(&frame);
    world.serving.abort();
}

/// KR-REQ-24.28: a context read while privacy mode is on that is stopped once its state was taken
/// is not sent when privacy mode goes off, the context is read in that state, and privacy mode goes
/// on again before the answer is written: the successful context comes from the intervening state,
/// and the writer refuses it because the state it was held to no longer stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_context_read_in_the_state_between_two_changes_is_refused_when_the_mode_is_on_again_before_it_is_sent()
 {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let world = worker_for_a_voice_call().await;
    let controller = &world.controller;
    privacy_mode_is_on_and_settled(controller, world.session_id).await;
    let (connection, kept) = voicing_connection(controller, 80);
    let call = a_voice_call_over(controller, &connection, world.session_id).await;
    let (arrived, go) = controller.after_the_voice_state_was_taken.arm();
    let (answer, ()) = tokio::join!(
        a_voice_context_read_waiting_to_be_written(&connection, call, world.session_id),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(30), arrived)
                .await
                .expect("the read reaches the place it is stopped at")
                .expect("the pause is armed");
            privacy_mode_is_turned_off(controller).await;
            go.send(()).expect("the read goes on");
        }
    );
    assert!(
        answer
            .asked
            .as_ref()
            .is_some_and(|asked| asked.read_under.is_some()),
        "the read is held to the state it began under: {:?}",
        answer.frame
    );
    assert!(
        matches!(
            &answer.frame,
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "the context is read in the state between the two changes: {:?}",
        answer.frame
    );
    // The mode goes on again before the writer first decides, so that the state it compares with
    // the one the read began under has the same mode and a later generation.
    privacy_mode_is_turned_on(controller).await;
    let frame = a_voice_context_written_after(&connection, &kept, answer, || async {}).await;
    assert!(
        matches!(
            &frame,
            ControlFrame::Response(Response {
                outcome: Outcome::Error(_),
                ..
            })
        ),
        "no context goes once privacy mode has moved: {frame:?}"
    );
    a_context_refused_as_moved(&frame);
    world.serving.abort();
}

/// A daemon whose session's worker answers a read of an action's receipt with a result.
async fn worker_answering_a_receipt() -> crate::service::a_close_a_worker_never_answers::Silent {
    use std::sync::Arc;

    use crate::service::a_close_a_worker_never_answers as fake;

    let recorded: fake::Recorded = Arc::default();
    let world = answering_worker(
        Arc::new(move |request: &kr_protocol::envelope::Request| {
            match request.method.method()? {
                // The case answers with an empty value. The daemon's narrowing in `answer_shown`
                // reads only a `receipt` member, so it does not change this answer. Privacy mode's
                // removal changes the worker's journal, not answers.
                Method::ActionRead => Some(ParamsValue::empty()),
                _ => None,
            }
        }),
        recorded,
        reads_scopes(),
    )
    .await;
    fake::acknowledged(&world.controller, world.session_id);
    world
}

fn receipt_request_of(session_id: SessionId, request_id: u64) -> kr_protocol::envelope::Request {
    device_request(
        request_id,
        Method::ActionRead,
        &kr_protocol::receipt::ActionReadParams {
            action_id: ActionId::new(kr_ipc::new_uuid()),
            session_id: Some(session_id),
        },
    )
}

/// What a device that reads a receipt is written, with `between` done after the read is made and
/// before the frame is written.
async fn a_receipt_read_then<Between: std::future::Future<Output = ()>>(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    connection: &super::RemoteConnection,
    kept: &Kept,
    between: impl FnOnce() -> Between,
) -> kr_protocol::envelope::ControlFrame {
    use kr_protocol::envelope::ControlFrame;

    let answer = connection
        .answer_now(ControlFrame::Request(receipt_request_of(
            world.session_id,
            1,
        )))
        .await
        .expect("an answer");
    let turn = connection.output.hold_the_turn().await;
    let (stands, ()) = tokio::join!(
        connection.write_answer(connection.output(), answer),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while connection.output.writes_queued() < 1 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the answer is waiting for the writer");
            between().await;
            drop(turn);
        }
    );
    assert!(stands, "the connection stands");
    kept.frames()[0].clone()
}

fn the_refusal_of(
    frame: &kr_protocol::envelope::ControlFrame,
) -> &kr_protocol::error::ProtocolError {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let ControlFrame::Response(Response {
        outcome: Outcome::Error(refusal),
        ..
    }) = frame
    else {
        panic!("the answer was not refused: {frame:?}");
    };
    refusal
}

fn privacy_mode_has_reported_complete(controller: &crate::service::Controller) -> bool {
    controller
        .privacy
        .report_now(kr_protocol::scalars::TimestampMs::new(
            kr_ipc::now_ms().get(),
        ))
        .completion
        .is_complete()
}

/// KR-REQ-24.28: a receipt's result goes to a device whole when no change of privacy mode falls
/// between the worker's answer and the write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_is_written_whole_under_the_privacy_state_it_was_read_in() {
    use kr_protocol::envelope::{ControlFrame, Outcome};

    let world = worker_answering_a_receipt().await;
    let (connection, kept) = describing_connection(&world.controller, 71);
    let frame = a_receipt_read_then(&world, &connection, &kept, || async {}).await;
    assert!(
        matches!(
            frame,
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "{frame:?}"
    );
    world.serving.abort();
}

/// A receipt read answered `frame` as a refusal, or a panic naming what it was answered instead.
fn a_receipt_refused_as_not_shown(frame: &kr_protocol::envelope::ControlFrame) {
    let refusal = the_refusal_of(frame);
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::ResourceUnavailable
    );
    assert_eq!(refusal.message, "this retained output cannot be shown");
}

/// KR-REQ-24.28: a receipt's result that a worker answered while privacy mode was off is not
/// published after privacy mode has started: the device is told it cannot be shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_is_refused_when_privacy_mode_starts_before_it_is_sent() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let world = worker_answering_a_receipt().await;
    let controller = &world.controller;
    let (connection, kept) = describing_connection(controller, 72);
    let frame = a_receipt_read_then(&world, &connection, &kept, || {
        privacy_mode_is_turned_on(controller)
    })
    .await;
    assert!(
        matches!(
            &frame,
            ControlFrame::Response(Response {
                outcome: Outcome::Error(_),
                ..
            })
        ),
        "the answer was not refused: {frame:?}"
    );
    a_receipt_refused_as_not_shown(&frame);
    world.serving.abort();
}

/// KR-REQ-24.28: a receipt read while privacy mode is on is written when its own session owed no
/// removal when the read began.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_read_after_the_record_says_its_session_removed_what_privacy_mode_takes_is_written()
 {
    use kr_protocol::envelope::{ControlFrame, Outcome};

    let world = worker_answering_a_receipt().await;
    let controller = &world.controller;
    privacy_mode_is_on_and_settled(controller, world.session_id).await;
    assert!(
        !controller.privacy.owes_cleanup(world.session_id),
        "the session owes no removal before the read"
    );
    let (connection, kept) = describing_connection(controller, 73);
    let frame = a_receipt_read_then(&world, &connection, &kept, || async {}).await;
    assert!(
        matches!(
            frame,
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "{frame:?}"
    );
    world.serving.abort();
}

/// KR-REQ-24.28: a receipt read while privacy mode is on is written when its own session owed no
/// removal, though another session still owes its own: the receipt of one session is not refused
/// for a debt of another.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_read_while_another_session_owes_its_removal_is_written() {
    use kr_protocol::envelope::{ControlFrame, Outcome};

    let world = worker_answering_a_receipt().await;
    let controller = &world.controller;
    privacy_mode_is_on_and_settled(controller, world.session_id).await;
    // Another session's worker is running and has not said that its cleanup is complete.
    let another = SessionId::new(kr_ipc::new_uuid());
    controller
        .privacy
        .note_session_live(
            another,
            kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get()),
        )
        .expect("the other session owes its removal");
    assert!(
        controller.privacy.owes_cleanup(another)
            && !controller.privacy.owes_cleanup(world.session_id),
        "only the other session owes its removal"
    );
    assert!(
        !privacy_mode_has_reported_complete(controller),
        "the environment as a whole has not reported complete"
    );
    let (connection, kept) = describing_connection(controller, 78);
    let frame = a_receipt_read_then(&world, &connection, &kept, || async {}).await;
    assert!(
        matches!(
            frame,
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "{frame:?}"
    );
    world.serving.abort();
}

/// KR-REQ-24.28: a receipt read while privacy mode is on and its own session still owed its removal
/// when the read began is refused, though the removal finishes while the answer waits: a worker's
/// answer made before it was told may still hold what the removal takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_read_before_the_record_says_its_session_removed_what_privacy_mode_takes_is_refused()
 {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    let world = worker_answering_a_receipt().await;
    let controller = &world.controller;
    privacy_mode_is_turned_on(controller).await;
    controller
        .privacy
        .note_session_live(
            world.session_id,
            kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get()),
        )
        .expect("the session owes its removal");
    assert!(
        controller.privacy.owes_cleanup(world.session_id),
        "the session owes its removal before the read"
    );
    let (connection, kept) = describing_connection(controller, 74);
    let frame = a_receipt_read_then(&world, &connection, &kept, || async {
        the_record_says_the_session_removed_what_privacy_mode_takes(controller, world.session_id);
        assert!(
            privacy_mode_has_reported_complete(controller),
            "the removal has reported complete once the read is made"
        );
    })
    .await;
    assert!(
        matches!(
            &frame,
            ControlFrame::Response(Response {
                outcome: Outcome::Error(_),
                ..
            })
        ),
        "the answer was not refused: {frame:?}"
    );
    a_receipt_refused_as_not_shown(&frame);
    world.serving.abort();
}

/// A page a worker answers after the daemon published privacy mode and before the worker was told,
/// which still holds the output that privacy mode removes, is withheld.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_read_before_the_worker_is_told_of_privacy_mode_is_withheld() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::recovery::HistoryPageResult;

    let page = a_page_of_retained_output();
    let world = worker_answering_pages_with(&page).await;
    let controller = &world.controller;
    let (connection, kept) = viewing_connection(controller, 63);

    privacy_mode_is_turned_on(controller).await;
    let answer = connection
        .answer_now(ControlFrame::Request(history_page_of(world.session_id, 1)))
        .await
        .expect("an answer");
    assert!(
        connection.write_answer(connection.output(), answer).await,
        "the connection stands"
    );
    let written: HistoryPageResult = answered(kept.frames()[0].clone());
    assert!(
        written.bytes.as_slice().is_empty(),
        "the worker's output goes to nobody while privacy mode is on: {written:?}"
    );
    assert!(written.gap.0.is_some(), "and the range is said to be gone");
    world.serving.abort();
}

/// A device whose grant lets it close and read every session.
fn closing_and_viewing(
    controller: &crate::service::Controller,
    byte: u8,
) -> crate::service::net::devices::DeviceRecord {
    use kr_protocol::rights::ActionRight;

    paired(controller, byte, |grant| {
        grant.actions = [ActionRight::SessionView, ActionRight::SessionClose]
            .into_iter()
            .collect();
    })
}

/// Closes a session through the daemon for a device, as its connection's close does, and returns
/// what the close settled as.
async fn close_for_a_device(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    connection: &super::RemoteConnection,
    close: &MutationRequest,
    rights: &[kr_protocol::rights::ActionRight],
) -> crate::service::net::ClosedRemotely {
    close_for_a_device_of(&world.controller, world.accepted, connection, close, rights).await
}

/// The same for a daemon and the deadline its close was accepted under.
async fn close_for_a_device_of(
    controller: &std::sync::Arc<crate::service::Controller>,
    accepted: kr_transport::window::AcceptedDeadline,
    connection: &super::RemoteConnection,
    close: &MutationRequest,
    rights: &[kr_protocol::rights::ActionRight],
) -> crate::service::net::ClosedRemotely {
    try_close_for_a_device_of(controller, accepted, connection, close, rights)
        .await
        .expect("the worker answers the close")
}

/// As [`close_for_a_device_of`], and the refusal the close settled as when it was refused.
async fn try_close_for_a_device_of(
    controller: &std::sync::Arc<crate::service::Controller>,
    accepted: kr_transport::window::AcceptedDeadline,
    connection: &super::RemoteConnection,
    close: &MutationRequest,
    rights: &[kr_protocol::rights::ActionRight],
) -> std::result::Result<crate::service::net::ClosedRemotely, crate::service::net::RefusedRemotely>
{
    let rights: CanonicalSet<_> = rights.iter().copied().collect();
    let envelope = connection.envelope(
        connection.pairing_acting().grant.grant_id,
        controller.policy().authority_revision(),
    );
    let (answer, answered) = tokio::sync::oneshot::channel();
    // Nothing holds the link for a delivery: the acceptance is taken as delivered at once.
    let (_, delivered) = tokio::sync::oneshot::channel();
    let standing = connection.feed_standing(&connection.pairing_acting().grant);
    controller
        .close_remote_session(
            close,
            crate::service::net::proxy::Vouched {
                actor: &envelope,
                grant_rights: &rights,
                history: Some(&connection.device.grant.history),
                screen_basis: None,
                lease: None,
                items: kr_protocol::question::ItemReach::NONE,
            },
            &standing,
            accepted,
            Some(&connection.expiry_observer()),
            answer,
            delivered,
            connection.output().receive(),
        )
        .await;
    answered.await.expect("the close settles")
}

/// KR-REQ-09.12: a device's close that a closure overtakes between the daemon's reading of the
/// session's worker and its opening of the link the close goes over is answered from the closure
/// record, which the device is told is a record and not the worker's own answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_devices_close_that_a_closure_overtakes_is_answered_from_the_closure() {
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::{SessionCloseResult, SessionState};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_link_that_is_not_given_back::Served;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::closure_of;

    let world = Served::start().await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 23));
    let close = fake::close_request(controller.paths().environment_id(), world.session_id);
    let accepted = kr_transport::window::AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(std::time::Duration::from_secs(300))
            .expect("a deadline five minutes out"),
        bound: kr_transport::window::DeadlineBound::RequestedTtl,
    };
    let (arrived, go) = controller.before_a_proxy_is_opened.arm();

    let (closed, ()) = tokio::join!(
        close_for_a_device_of(
            controller,
            accepted,
            &connection,
            &close,
            &[ActionRight::SessionView, ActionRight::SessionClose],
        ),
        async {
            arrived.await.expect("the close reaches the worker's door");
            controller
                .retire(&closure_of(world.session_id))
                .await
                .expect("the closure is recorded");
            go.send(()).expect("the close is waiting");
        }
    );
    assert_eq!(closed.retained, crate::service::net::Retained::Record);
    let answered: SessionCloseResult = closed.value.to_typed().expect("a close result");
    assert_eq!(answered.state, SessionState::Closed);
    assert_eq!(
        answered.closure.as_ref().map(|record| record.session_id),
        Some(world.session_id)
    );
}

/// KR-REQ-24.15: a device's close that had been admitted, and waits for the link to the session's
/// worker, is refused when the link opens if the authority feed has raised a refusal on remote
/// grants meanwhile, and nothing is asked of the worker. The control: with no refusal raised, the
/// close goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_devices_close_waiting_for_the_workers_link_is_refused_once_a_feed_refusal_rises() {
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::{SessionCloseResult, SessionState};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_link_that_is_not_given_back::Served;

    for refused in [false, true] {
        let world = Served::start().await;
        let controller = &world.controller;
        let connection =
            super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 24));
        let close = fake::close_request(controller.paths().environment_id(), world.session_id);
        let accepted = kr_transport::window::AcceptedDeadline {
            deadline: controller
                .clock
                .now()
                .checked_add(std::time::Duration::from_secs(300))
                .expect("a deadline five minutes out"),
            bound: kr_transport::window::DeadlineBound::RequestedTtl,
        };
        let (arrived, go) = controller.before_a_proxy_is_opened.arm();

        let (closed, ()) = tokio::join!(
            try_close_for_a_device_of(
                controller,
                accepted,
                &connection,
                &close,
                &[ActionRight::SessionView, ActionRight::SessionClose],
            ),
            async {
                arrived.await.expect("the close reaches the worker's door");
                if refused {
                    controller.raise_the_unverified_withdrawal_refusal().await;
                }
                go.send(()).expect("the close is waiting");
            }
        );
        if refused {
            let error = closed.expect_err("the close is refused").error;
            assert!(
                matches!(
                    error,
                    crate::error::ControllerError::PermissionDenied { .. }
                ),
                "{error:?}"
            );
            // Nothing reached the worker: with the refusal gone, the same close is performed now,
            // and not answered from an action the worker had already performed.
            controller
                .settle_unverified_withdrawals(None)
                .await
                .expect("the refusal is lifted");
            let closed = try_close_for_a_device_of(
                controller,
                accepted,
                &connection,
                &close,
                &[ActionRight::SessionView, ActionRight::SessionClose],
            )
            .await
            .expect("the close goes through once the refusal is gone");
            assert_eq!(closed.retained, crate::service::net::Retained::Not);
            let answered: SessionCloseResult = closed.value.to_typed().expect("a close result");
            assert_eq!(answered.state, SessionState::Closing);
        } else {
            let closed = closed.expect("the close goes through");
            let answered: SessionCloseResult = closed.value.to_typed().expect("a close result");
            assert_eq!(
                answered.state,
                SessionState::Closing,
                "the worker took the close"
            );
        }
    }
}

/// KR-REQ-24.15: a device's close that had been admitted, and waits for the link to the session's
/// worker, is refused when the link opens if the authority feed has raised a refusal on remote
/// grants meanwhile, also when the device's connection has ended in between: the close runs on a
/// task of its own and takes the standing it was admitted under with it, so the end of the
/// connection does not lift the refusal, and nothing is asked of the worker. The control: the same
/// wait with the connection ended and no refusal raised reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_devices_close_whose_connection_ends_while_it_waits_for_the_workers_link_is_refused_once_a_feed_refusal_rises()
 {
    use std::sync::Arc;

    use kr_protocol::error::ErrorCode;
    use kr_protocol::session::SessionCloseParams;

    use crate::service::a_close_a_worker_never_answers as fake;

    for refused in [false, true] {
        let recorded: fake::Recorded = Arc::default();
        let world = answering_worker(
            Arc::new(|_: &kr_protocol::envelope::Request| None),
            Arc::clone(&recorded),
            reads_scopes(),
        )
        .await;
        let controller = &world.controller;
        let connection =
            super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 29));
        let close = device_mutation(
            &world,
            &connection,
            Method::SessionClose,
            1,
            ParamsValue::from_typed(&SessionCloseParams {
                session_id: world.session_id,
            })
            .expect("encodes"),
        );
        let (arrived, go) = controller.before_a_proxy_is_opened.arm();

        let (answer, ()) = tokio::join!(connection.mutate(&close), async {
            arrived.await.expect("the close reaches the worker's door");
            // As the transport's loss of the control stream does: the registration goes.
            controller.deregister(connection.connection_id);
            if refused {
                controller.raise_the_unverified_withdrawal_refusal().await;
            }
            go.send(()).expect("the close is waiting");
        });
        if refused {
            let error = refusal(answer);
            assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
            assert_eq!(
                forwarded_mutations(&recorded),
                0,
                "a close refused at the link reaches no worker"
            );
        } else {
            assert_eq!(
                forwarded_mutations(&recorded),
                1,
                "the control: the close reaches the worker"
            );
        }
        world.serving.abort();
    }
}

/// KR-REQ-24.15: the lookup of a receipt that a retried close may have kept, which waits for the
/// link to the session's worker, is refused when the link opens if the authority feed has raised a
/// refusal on remote grants meanwhile, also when the device's connection has ended in between, and
/// no worker is asked for the receipt. The close's route is on record, so the lookup is what waits
/// at the link. The control: with no refusal raised, the lookup reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_lookup_waiting_for_the_workers_link_is_refused_once_a_feed_refusal_rises() {
    use std::sync::Arc;

    use kr_protocol::envelope::ControlFrame;

    use crate::service::a_close_a_worker_never_answers as fake;

    for (refused, ended) in [(false, false), (true, false), (true, true)] {
        let recorded: fake::Recorded = Arc::default();
        let world = answering_worker(
            Arc::new(|_: &kr_protocol::envelope::Request| None),
            Arc::clone(&recorded),
            reads_scopes(),
        )
        .await;
        let controller = &world.controller;
        let connection =
            super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 31));
        let close = fake::close_request(world.environment_id, world.session_id);
        assert!(
            connection
                .claim_route(
                    &close,
                    Some(world.session_id),
                    connection
                        .admitted_at()
                        .await
                        .expect("the registration stands"),
                    &super::forwarding::OwnClaim::none()
                )
                .is_ok(),
            "the route of the close is on record"
        );
        let (arrived, go) = controller.before_a_proxy_is_opened.arm();

        let (_answered, ()) = tokio::join!(
            connection.answer_now(ControlFrame::Mutation(Box::new(close))),
            async {
                arrived.await.expect("the lookup reaches the worker's door");
                if ended {
                    // As a revocation does: the registration goes before the connection is fenced.
                    controller.deregister(connection.connection_id);
                }
                if refused {
                    controller.raise_the_unverified_withdrawal_refusal().await;
                }
                go.send(()).expect("the lookup is waiting");
            }
        );
        if refused {
            assert!(
                forwarded_reads(&recorded).is_empty(),
                "a lookup refused at the link reaches no worker"
            );
        } else {
            assert_eq!(
                forwarded_reads(&recorded).len(),
                1,
                "the control: the lookup reaches the worker"
            );
        }
        world.serving.abort();
    }
}

/// KR-REQ-24.15: a device's read, and with it raw input, that had been admitted and waits for the
/// link to the session's worker is refused when the link opens if the authority feed has raised a
/// refusal on remote grants meanwhile, also when the device's connection has ended in between, as
/// a revocation ends it: it takes the standing it was admitted under with it, and no worker is
/// asked. The control: with no refusal raised, the read reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_devices_read_waiting_for_the_workers_link_is_refused_once_a_feed_refusal_rises() {
    use std::sync::Arc;

    use kr_protocol::agent::{AgentApprovalInspectParams, AgentSubject};
    use kr_protocol::error::ErrorCode;

    use crate::service::a_close_a_worker_never_answers as fake;

    for (refused, ended) in [(false, false), (true, false), (true, true)] {
        let recorded: fake::Recorded = Arc::default();
        let world = answering_worker(
            Arc::new(move |request: &kr_protocol::envelope::Request| {
                (request.method.method()? == Method::AgentApprovalInspect).then(ParamsValue::empty)
            }),
            Arc::clone(&recorded),
            reads_scopes(),
        )
        .await;
        let controller = &world.controller;
        fake::acknowledged(controller, world.session_id);
        let device = paired_with_every_right(controller, 25);
        let connection = super::RemoteConnection::for_test(controller, device);
        let read = device_request(
            1,
            Method::AgentApprovalInspect,
            &AgentApprovalInspectParams {
                subject: AgentSubject {
                    session_id: world.session_id,
                    application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(
                        Uuid::from_bytes([5; 16]),
                    ),
                },
                resource_id: kr_protocol::ids::PendingResourceId::new(Uuid::from_bytes([6; 16])),
            },
        );
        let (arrived, go) = controller.before_a_proxy_is_opened.arm();

        let (answer, ()) = tokio::join!(connection.read(&read), async {
            arrived.await.expect("the read reaches the worker's door");
            if ended {
                // As a revocation does: the registration goes before the connection is fenced.
                controller.deregister(connection.connection_id);
            }
            if refused {
                controller.raise_the_unverified_withdrawal_refusal().await;
            }
            go.send(()).expect("the read is waiting");
        });
        if refused {
            let error = refusal(answer);
            assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
            assert!(
                forwarded_reads(&recorded).is_empty(),
                "a read refused at the link reaches no worker"
            );
        } else {
            match answer {
                kr_protocol::envelope::ControlFrame::Response(
                    kr_protocol::envelope::Response {
                        outcome: kr_protocol::envelope::Outcome::Ok(value),
                        ..
                    },
                ) => assert_eq!(value, ParamsValue::empty()),
                other => panic!("the read was not answered: {other:?}"),
            }
            assert_eq!(forwarded_reads(&recorded).len(), 1);
        }
        world.serving.abort();
    }
}

/// KR-REQ-24.15: a device's raw input that waits for the write half of its link to the session's
/// worker, behind a frame the worker is slow to take, is refused once it has the half if the
/// authority feed has raised a refusal on remote grants meanwhile, and nothing is sent. The
/// control: the same wait with no refusal raised ends with the input at the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_devices_input_waiting_for_the_workers_writer_is_refused_once_a_feed_refusal_rises() {
    use std::sync::Arc;

    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::{AttachmentId, InputLeaseEpoch, InputSequence};
    use kr_protocol::scalars::Bytes;

    use crate::service::a_close_a_worker_never_answers as fake;

    for refused in [false, true] {
        let recorded: fake::Recorded = Arc::default();
        let world = answering_worker(
            Arc::new(move |request: &kr_protocol::envelope::Request| {
                (request.method.method()? == Method::InputWrite).then(ParamsValue::empty)
            }),
            Arc::clone(&recorded),
            reads_scopes(),
        )
        .await;
        let controller = &world.controller;
        fake::acknowledged(controller, world.session_id);
        let device = paired_with_every_right(controller, 26);
        let connection = super::RemoteConnection::for_test(controller, device);
        let input = |id: u64| {
            device_request(
                id,
                Method::InputWrite,
                &kr_protocol::input::InputWriteParams {
                    session_id: world.session_id,
                    attachment_id: AttachmentId::new(Uuid::from_bytes([9; 16])),
                    epoch: InputLeaseEpoch::new(1),
                    sequence: InputSequence::new(id),
                    input: kr_protocol::input::InputContent::Bytes {
                        bytes: Bytes::new(b"x".to_vec()),
                    },
                },
            )
        };
        // The first input opens the link, and is the call the second one waits behind.
        let first = connection.read(&input(1)).await;
        assert!(
            matches!(
                first,
                kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
                    outcome: kr_protocol::envelope::Outcome::Ok(_),
                    ..
                })
            ),
            "{first:?}"
        );
        let proxy = connection
            .proxy
            .lock()
            .await
            .clone()
            .expect("the first input opened the link");
        let held = proxy.hold_the_writer().await;
        let waiting = proxy.calls_at_the_writer() + 1;

        let second = input(2);
        let (answer, ()) = tokio::join!(connection.read(&second), async {
            tokio::time::timeout(std::time::Duration::from_secs(60), async {
                while proxy.calls_at_the_writer() < waiting {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the input waits for the writer");
            if refused {
                controller.raise_the_unverified_withdrawal_refusal().await;
            }
            drop(held);
        });
        if refused {
            let error = refusal(answer);
            assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
            assert_eq!(
                forwarded_reads(&recorded).len(),
                1,
                "input refused at the writer reaches no worker"
            );
        } else {
            assert!(
                matches!(
                    answer,
                    kr_protocol::envelope::ControlFrame::Response(
                        kr_protocol::envelope::Response {
                            outcome: kr_protocol::envelope::Outcome::Ok(_),
                            ..
                        }
                    )
                ),
                "{answer:?}"
            );
            assert_eq!(forwarded_reads(&recorded).len(), 2);
        }
        world.serving.abort();
    }
}

/// The mutations a worker was forwarded, in the order they arrived.
fn forwarded_mutations(
    recorded: &crate::service::a_close_a_worker_never_answers::Recorded,
) -> usize {
    recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|frame| matches!(frame, kr_protocol::envelope::ControlFrame::Forwarded(_)))
        .count()
}

/// KR-REQ-24.15: a device's mutation that waits for the write half of its link to the session's
/// worker, behind a frame the worker is slow to take, is refused once it has the half if the
/// authority feed has raised a refusal on remote grants meanwhile, and nothing is sent. The
/// mutation runs on a task of its own and takes the standing it was admitted under with it, so the
/// end of the device's connection while it waits does not lift the refusal. The control: the same
/// wait with no refusal raised ends with the mutation at the worker, whether the connection ended
/// or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_devices_mutation_waiting_for_the_workers_writer_is_refused_once_a_feed_refusal_rises() {
    use std::sync::Arc;

    use kr_protocol::error::ErrorCode;

    use crate::service::a_close_a_worker_never_answers as fake;

    for (refused, ended) in [(false, false), (true, false), (false, true), (true, true)] {
        let recorded: fake::Recorded = Arc::default();
        let world = answering_worker(
            Arc::new(|_: &kr_protocol::envelope::Request| None),
            Arc::clone(&recorded),
            reads_scopes(),
        )
        .await;
        let controller = &world.controller;
        fake::acknowledged(controller, world.session_id);
        let device = paired_with_every_right(controller, 27);
        let connection = super::RemoteConnection::for_test(controller, device);
        let prompt = |id: u64| {
            device_mutation(
                &world,
                &connection,
                Method::AgentPromptSubmit,
                id,
                ParamsValue::empty(),
            )
        };
        // The first mutation opens the link, and is the call the second one waits behind.
        connection.mutate(&prompt(1)).await;
        assert_eq!(
            forwarded_mutations(&recorded),
            1,
            "the first reached the worker"
        );
        let proxy = connection
            .proxy
            .lock()
            .await
            .clone()
            .expect("the first mutation opened the link");
        let held = proxy.hold_the_writer().await;
        let waiting = proxy.calls_at_the_writer() + 1;

        let second = prompt(2);
        let (answer, ()) = tokio::join!(connection.mutate(&second), async {
            tokio::time::timeout(std::time::Duration::from_secs(60), async {
                while proxy.calls_at_the_writer() < waiting {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the mutation waits for the writer");
            if ended {
                // As the transport's loss of the control stream does: the registration goes.
                controller.deregister(connection.connection_id);
            }
            if refused {
                controller.raise_the_unverified_withdrawal_refusal().await;
            }
            drop(held);
        });
        if refused {
            let error = refusal(answer);
            assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
            assert_eq!(
                forwarded_mutations(&recorded),
                1,
                "a mutation refused at the writer reaches no worker"
            );
        } else {
            assert_eq!(
                forwarded_mutations(&recorded),
                2,
                "the control: the mutation reaches the worker"
            );
        }
        world.serving.abort();
    }
}

/// KR-REQ-24.15: a frame the worker has part of when the check a call is admitted under refuses,
/// which is the refusal the authority feed raises on remote grants, is not finished. The rest of it
/// is not written, the link ends, and the call is refused: the worker reads a frame that stops
/// short and acts on nothing of it. The control: when the check allows it, the same frame goes
/// whole and is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_frame_the_worker_has_part_of_when_a_feed_refusal_rises_is_cut_and_the_call_refused() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use kr_protocol::ids::{AttachmentId, InputLeaseEpoch, InputSequence};
    use kr_protocol::scalars::Bytes;

    use crate::service::a_close_a_worker_never_answers as fake;

    for refused in [false, true] {
        let recorded: fake::Recorded = Arc::default();
        let world = answering_worker(
            Arc::new(move |request: &kr_protocol::envelope::Request| {
                (request.method.method()? == Method::InputWrite).then(ParamsValue::empty)
            }),
            Arc::clone(&recorded),
            reads_scopes(),
        )
        .await;
        let controller = &world.controller;
        fake::acknowledged(controller, world.session_id);
        let device = paired_with_every_right(controller, 27);
        let connection = super::RemoteConnection::for_test(controller, device);
        let input = |id: u64, size: usize| {
            device_request(
                id,
                Method::InputWrite,
                &kr_protocol::input::InputWriteParams {
                    session_id: world.session_id,
                    attachment_id: AttachmentId::new(Uuid::from_bytes([9; 16])),
                    epoch: InputLeaseEpoch::new(1),
                    sequence: InputSequence::new(id),
                    input: kr_protocol::input::InputContent::Bytes {
                        bytes: Bytes::new(vec![b'x'; size]),
                    },
                },
            )
        };
        // The first input opens the link and shows the actor the host vouches for.
        let first = connection.read(&input(1, 1)).await;
        assert!(
            matches!(
                first,
                kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
                    outcome: kr_protocol::envelope::Outcome::Ok(_),
                    ..
                })
            ),
            "{first:?}"
        );
        let proxy = connection
            .proxy
            .lock()
            .await
            .clone()
            .expect("the first input opened the link");
        let actor = forwarded_reads(&recorded)[0].actor.clone();

        // A frame of nine hundred kilobytes goes in pieces. The check refuses from the second piece
        // on, as the refusal the feed raises does once it has risen: the first piece has gone by
        // then, so the worker has part of the frame, whatever the socket takes at once.
        let asked = AtomicU32::new(0);
        let check = || {
            if refused && asked.fetch_add(1, Ordering::SeqCst) >= 1 {
                return Err(crate::error::ControllerError::PermissionDenied {
                    detail: "the authority feed refuses remote grants".to_owned(),
                });
            }
            Ok(())
        };
        let big = input(2, 900 * 1024);
        let answer = proxy
            .forward_read(
                &big,
                &actor,
                kr_protocol::scalars::Nullable::null(),
                None,
                kr_protocol::question::ItemReach::NONE,
                &check,
            )
            .await;
        if refused {
            let error = answer.expect_err("the call is refused");
            assert!(
                matches!(
                    error,
                    crate::error::ControllerError::PermissionDenied { .. }
                ),
                "{error:?}"
            );
            assert!(
                !proxy.is_open(),
                "the link ends, as it does for a frame cut short"
            );
            assert_eq!(
                forwarded_reads(&recorded).len(),
                1,
                "the frame that stopped short reached the worker as nothing"
            );
        } else {
            let response = answer.expect("the frame goes whole");
            assert!(
                matches!(response.outcome, kr_protocol::envelope::Outcome::Ok(_)),
                "{response:?}"
            );
            assert!(proxy.is_open());
            assert_eq!(forwarded_reads(&recorded).len(), 2);
        }
        world.serving.abort();
    }
}

/// KR-REQ-09.12: a paired device that reads a session that has closed is told that it closed,
/// whether its read names the session or only an action it performed there, and not that the
/// session is unknown: the closure is on record. A session this host never held is unknown, which
/// is the control.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_reads_a_closed_session_is_told_it_closed_and_not_that_it_is_unknown() {
    use kr_protocol::error::ErrorCode;
    use kr_protocol::question::QuestionReadParams;
    use kr_protocol::receipt::ActionReadParams;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_link_that_is_not_given_back::Served;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::closure_of;

    let world = Served::start().await;
    let controller = &world.controller;
    let device = paired_with_every_right(controller, 71);
    // The route of an action the device performed in the session, which a read of that action
    // follows to the session.
    let close = fake::close_request(controller.paths().environment_id(), world.session_id);
    let claiming = super::RemoteConnection::for_test(controller, device.clone());
    assert!(
        claiming
            .claim_route(
                &close,
                Some(world.session_id),
                claiming
                    .admitted_at()
                    .await
                    .expect("the registration stands"),
                &super::forwarding::OwnClaim::none()
            )
            .is_ok(),
        "the route of the close is on record"
    );
    controller
        .retire(&closure_of(world.session_id))
        .await
        .expect("the closure is recorded");

    let question_read = |session_id: SessionId| {
        device_request(
            1,
            Method::QuestionRead,
            &QuestionReadParams {
                session_id,
                question_id: Nullable::null(),
                include_resolved: true,
            },
        )
    };
    let action_read = device_request(
        2,
        Method::ActionRead,
        &ActionReadParams {
            action_id: close.action_id,
            session_id: None,
        },
    );
    // Each on a connection of its own, as a device that connects after the closure asks.
    for request in [question_read(world.session_id), action_read] {
        let connection = super::RemoteConnection::for_test(controller, device.clone());
        let refused = refusal(connection.read(&request).await);
        assert_eq!(refused.code, ErrorCode::SessionClosed, "{refused:?}");
    }
    let connection = super::RemoteConnection::for_test(controller, device);
    let unknown = refusal(
        connection
            .read(&question_read(SessionId::new(kr_ipc::new_uuid())))
            .await,
    );
    assert_eq!(unknown.code, ErrorCode::UnknownSession, "{unknown:?}");
}

/// KR-REQ-23.34: a daemon that replaced the one a device's close went through, and admitted the
/// session's worker without a description, answers the device's exact retry of that close from
/// the receipt the worker kept, and settles that answer as it settles one given now. Once the
/// worker stops answering, a read is answered closing from the description the kept acceptance
/// carried, and a list includes the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replacement_daemon_settles_a_devices_retried_close_from_the_workers_receipt() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::session::{SessionCloseResult, SessionState};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    script.refuse_reads(true);
    let world = scripted::restarted(world).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 21));
    // The close went through the daemon this one replaced: its route is on record, and the
    // worker kept the acceptance it gave.
    let close = fake::close_request(world.environment_id, world.session_id);
    assert!(
        connection
            .claim_route(
                &close,
                Some(world.session_id),
                connection
                    .admitted_at()
                    .await
                    .expect("the registration stands"),
                &super::forwarding::OwnClaim::none()
            )
            .is_ok(),
        "the route of the close is on record"
    );
    let accepted = script.acceptance(world.session_id);
    script.kept(
        close.action_id,
        ParamsValue::from_typed(&accepted).expect("encodes"),
    );

    let answered = connection
        .answer_now(ControlFrame::Mutation(Box::new(close)))
        .await
        .expect("the retry is answered");
    let ControlFrame::Response(Response {
        outcome: Outcome::Ok(value),
        ..
    }) = answered.frame()
    else {
        panic!(
            "the retry is answered with the kept acceptance: {:?}",
            answered.frame()
        );
    };
    assert_eq!(
        value
            .to_typed::<SessionCloseResult>()
            .expect("a close answer"),
        accepted
    );

    let (_arrived, go) = script.end_at_next_read();
    drop(go);
    let answer = scripted::read(&world)
        .await
        .expect("a closing session is answered from the acceptance the worker kept");
    assert_eq!(Some(answer.session), accepted.session);
    assert_eq!(
        scripted::list(&world, false).await,
        vec![(world.session_id, SessionState::Closing)]
    );
    assert!(!scripted::recorded(&world).await);
    world.serving.abort();
}

/// KR-REQ-23.34: the same for a device's close dispatched again, which the worker answers from
/// what it kept: the daemon passes the kept answer on as it came and settles it on the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replacement_daemon_settles_a_close_the_worker_answers_again_from_what_it_kept() {
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::{SessionCloseResult, SessionState};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    script.refuse_reads(true);
    let world = scripted::restarted(world).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 22));
    let close = fake::close_request(world.environment_id, world.session_id);
    let accepted = script.acceptance(world.session_id);
    script.kept(
        close.action_id,
        ParamsValue::from_typed(&accepted).expect("encodes"),
    );

    let closed = close_for_a_device(
        &world,
        &connection,
        &close,
        &[ActionRight::SessionView, ActionRight::SessionClose],
    )
    .await;
    assert!(
        matches!(closed.retained, crate::service::net::Retained::Worker),
        "the worker answered from what it kept"
    );
    assert_eq!(
        closed
            .value
            .to_typed::<SessionCloseResult>()
            .expect("a close answer"),
        accepted,
        "and the kept answer is passed on as it came"
    );

    let (_arrived, go) = script.end_at_next_read();
    drop(go);
    let answer = scripted::read(&world)
        .await
        .expect("a closing session is answered from the acceptance the worker kept");
    assert_eq!(Some(answer.session), accepted.session);
    assert_eq!(
        scripted::list(&world, false).await,
        vec![(world.session_id, SessionState::Closing)]
    );
    world.serving.abort();
}

/// KR-REQ-23.34: the daemon keeps the description a worker's acceptance of a device's close
/// carries whatever the device may read. What the device is shown of it is decided where its
/// answer is written; what the daemon keeps is what it answers a read with once the worker has
/// stopped answering.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_devices_close_is_kept_by_the_daemon_whatever_the_device_may_read() {
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::{SessionCloseResult, SessionState};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    script.refuse_reads(true);
    let world = scripted::restarted(world).await;
    let controller = &world.controller;
    let closer = paired(controller, 23, |grant| {
        grant.actions = [ActionRight::SessionClose].into_iter().collect();
    });
    let connection = super::RemoteConnection::for_test(controller, closer);

    let closed = close_for_a_device(
        &world,
        &connection,
        &fake::close_request(world.environment_id, world.session_id),
        &[ActionRight::SessionClose],
    )
    .await;
    assert_eq!(closed.retained, crate::service::net::Retained::Not);
    let accepted: SessionCloseResult = closed.value.to_typed().expect("a close answer");
    assert_eq!(accepted.state, SessionState::Closing);
    assert!(
        accepted.session.is_some(),
        "the worker's acceptance reaches the daemon with its description"
    );

    let (_arrived, go) = script.end_at_next_read();
    drop(go);
    let answer = scripted::read(&world)
        .await
        .expect("a closing session is answered from the acceptance");
    assert_eq!(Some(answer.session), accepted.session);
    world.serving.abort();
}

/// A device's mutation of `method` to the scripted session, with params `params`.
pub(super) fn device_mutation(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    connection: &super::RemoteConnection,
    method: Method,
    request_id: u64,
    params: ParamsValue,
) -> MutationRequest {
    let window = connection
        .windows
        .issue(connection.connection_id, world.controller.boot_epoch)
        .expect("a window");
    MutationRequest {
        request_id: RequestId::new(request_id),
        method: method.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id: world.environment_id,
            session_id: Nullable::some(world.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        },
        expected: ParamsValue::empty(),
        action_window_id: window.action_window_id,
        requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
        params,
    }
}

/// The error an answer carries, when it is one.
pub(super) fn error_of(
    answer: &kr_protocol::envelope::ControlFrame,
) -> &kr_protocol::error::ProtocolError {
    let kr_protocol::envelope::ControlFrame::Response(kr_protocol::envelope::Response {
        outcome: kr_protocol::envelope::Outcome::Error(error),
        ..
    }) = answer
    else {
        panic!("an error was expected: {answer:?}");
    };
    error
}

/// KR-REQ-10.49: a mutation carries the history scope of the grant a device acts under to the
/// worker, on the wire as well as in the frame the worker reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_mutation_carries_the_devices_scope_to_the_worker() {
    use kr_protocol::rights::ActionRight;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 31));
    let closed = close_for_a_device(
        &world,
        &connection,
        &fake::close_request(world.environment_id, world.session_id),
        &[ActionRight::SessionView, ActionRight::SessionClose],
    )
    .await;
    assert_eq!(closed.retained, crate::service::net::Retained::Not);
    let forwarded = script.forwarded();
    assert_eq!(forwarded.len(), 1);
    assert_eq!(
        forwarded[0].history,
        Some(connection.device.grant.history.clone()),
        "the worker is sent the scope of the grant the device acts under"
    );
    assert_eq!(
        script.forwarded_with_history(),
        vec![true],
        "and the bytes the proxy wrote carry it"
    );
    world.serving.abort();
}

/// KR-REQ-09.10, KR-REQ-09.11: a mutation a device sends is forwarded with the lease the daemon
/// took for it, naming the generation it holds and the revision the worker acknowledged, with an
/// end within five seconds; a close, which stops owned execution and does not depend on the lease,
/// is forwarded with none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mutation_a_device_sends_is_forwarded_with_the_lease_the_daemon_took_and_a_close_with_none()
 {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection = super::RemoteConnection::for_test(
        controller,
        paired(controller, 51, |grant| {
            grant.actions = [
                ActionRight::SessionView,
                ActionRight::AgentPrompt,
                ActionRight::SessionClose,
            ]
            .into_iter()
            .collect();
        }),
    );
    let actor = connection.device.principal();
    let draft =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "lease.bin");
    let boot_before = kr_ipc::clock::boot_elapsed_ms();
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(a_prompt_naming(
            &world,
            &connection,
            Method::AgentPromptSubmit,
            1,
            draft,
        ))))
        .await
        .expect("the prompt is answered");
    assert!(
        matches!(
            answer.frame(),
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Ok(_),
                ..
            })
        ),
        "{:?}",
        answer.frame()
    );
    let forwarded = prompts_the_worker_was_asked_to_take(&script);
    assert_eq!(forwarded.len(), 1);
    let lease = forwarded[0]
        .lease
        .expect("the daemon sends the worker the lease it took for this dispatch");
    assert_eq!(lease.controller_generation, controller.generation);
    assert_eq!(
        Some(lease.authority_revision),
        script.installed_revision(),
        "the lease names the revision the worker acknowledged"
    );
    let boot_after = kr_ipc::clock::boot_elapsed_ms();
    assert!(
        lease.deadline_boot_ms.get() > boot_before
            && lease.deadline_boot_ms.get()
                <= boot_after + kr_transport::lease::MAX_LEASE.as_millis() as u64,
        "the lease ends within five seconds of its being taken"
    );
    assert!(
        forwarded[0].accepted_deadline_boot_ms.get() <= lease.deadline_boot_ms.get(),
        "the deadline the worker is given is bounded by the lease"
    );

    let closed = close_for_a_device(
        &world,
        &connection,
        &fake::close_request(world.environment_id, world.session_id),
        &[ActionRight::SessionView, ActionRight::SessionClose],
    )
    .await;
    assert_eq!(closed.retained, crate::service::net::Retained::Not);
    let all = script.forwarded();
    let close = all.last().expect("the close was forwarded");
    assert_eq!(close.mutation.method, Method::SessionClose.into());
    assert_eq!(close.lease, None, "a close does not depend on the lease");
    world.serving.abort();
}

/// KR-REQ-09.16: a mutation's requested lifetime is measured from when its frame was read from the
/// stream, and not from when its connection's turn reached it. A close that waited behind an
/// earlier turn for longer than it asked to live is refused and reaches no worker; the same close
/// read just now is dispatched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mutation_that_waited_behind_an_earlier_turn_is_given_what_its_receipt_left_it() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_transport::listener::ReceivedFrame;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let (continuous, _wall, clocks) = crate::service::net::tests::manual_clocks();
    let script = Scripted::new();
    let world = scripted::scripted_on(&script, Some(clocks)).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 61));
    let close = || {
        let window = connection
            .windows
            .issue(connection.connection_id, controller.boot_epoch)
            .expect("a window");
        MutationRequest {
            action_window_id: window.action_window_id,
            action_id: ActionId::new(kr_ipc::new_uuid()),
            requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
            ..fake::close_request(world.environment_id, world.session_id)
        }
    };

    // Read at this reading of the clock, and answered thirty-one seconds later, for a lifetime of
    // thirty.
    let read = controller.clock.now();
    let waiting = close();
    continuous.advance(std::time::Duration::from_secs(31));
    let late = connection
        .answer(ReceivedFrame::at(
            ControlFrame::Mutation(Box::new(waiting)),
            read,
        ))
        .await
        .expect("the close is answered");
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(error),
        ..
    }) = late.frame()
    else {
        panic!(
            "a close that outlived its lifetime waiting is refused: {:?}",
            late.frame()
        );
    };
    assert_eq!(error.code, kr_protocol::error::ErrorCode::PermissionDenied);
    assert!(
        script.forwarded().is_empty(),
        "and it reached no worker: {:?}",
        script.forwarded()
    );

    // The same lifetime, from a frame read now, is a close the worker takes.
    let prompt = connection
        .answer_now(ControlFrame::Mutation(Box::new(close())))
        .await
        .expect("the close is answered");
    assert!(
        matches!(
            prompt.frame(),
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "{:?}",
        prompt.frame()
    );
    assert_eq!(script.forwarded().len(), 1);
    world.serving.abort();
}

/// Publishes one small attachment for `actor`.
fn a_published_attachment(
    controller: &crate::service::Controller,
    environment_id: kr_protocol::ids::EnvironmentId,
    actor: &kr_protocol::ids::ActorId,
    name: &str,
) -> kr_protocol::transfer::AttachmentHandle {
    a_published_attachment_for(controller, environment_id, actor, name, None)
}

/// Publishes one small attachment for `actor`, begun for `session_id` where there is one.
pub(super) fn a_published_attachment_for(
    controller: &crate::service::Controller,
    environment_id: kr_protocol::ids::EnvironmentId,
    actor: &kr_protocol::ids::ActorId,
    name: &str,
    session_id: Option<kr_protocol::ids::SessionId>,
) -> kr_protocol::transfer::AttachmentHandle {
    use kr_protocol::scalars::{Bytes, Digest256, U64};
    use kr_protocol::transfer::{
        ChunkDescriptor, UploadBeginParams, UploadChunkParams, UploadFinishParams,
    };

    let service = controller.transfer().service();
    let bytes = name.as_bytes().to_vec();
    let digest = Digest256::from_bytes(kr_cbor::sha256(&bytes));
    let begun = service
        .upload_begin(
            actor,
            &UploadBeginParams {
                environment_id,
                session_id: Nullable(session_id),
                device_id: Nullable::null(),
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest,
                declared_media_type: "application/octet-stream".to_owned(),
                original_file_name: name.to_owned(),
            },
            None,
            None,
        )
        .expect("reserves the upload");
    service
        .upload_chunk(
            actor,
            &UploadChunkParams {
                transfer_id: begun.transfer_id,
                chunk: ChunkDescriptor {
                    index: U64::new(0),
                    byte_len: U64::new(bytes.len() as u64),
                    digest,
                },
                bytes: Bytes::new(bytes.clone()),
            },
            None,
        )
        .expect("takes the chunk");
    service
        .upload_finish(
            actor,
            &UploadFinishParams {
                transfer_id: begun.transfer_id,
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest,
            },
            None,
        )
        .expect("publishes the attachment")
        .handle
}

/// Binds a published attachment to a draft, and returns the draft as it stands then.
///
/// The binding is a typed submission, which the daemon makes only for a path an integration
/// declared, so it is made through the transfer service here, as that integration's binding.
fn bound_to_a_draft(
    controller: &crate::service::Controller,
    actor: &kr_protocol::ids::ActorId,
    draft: &kr_protocol::transfer::DraftRecord,
    handle: &kr_protocol::transfer::AttachmentHandle,
) -> kr_protocol::transfer::DraftRecord {
    use kr_protocol::scalars::U64;
    use kr_protocol::transfer::{
        AgentDraftAddAttachmentParams, AttachmentContribution, InsertionMethod,
    };

    controller
        .transfer()
        .service()
        .draft_add_attachment(
            actor,
            &AgentDraftAddAttachmentParams {
                draft_id: draft.draft_id,
                expected_revision: draft.revision,
                transfer_id: handle.transfer_id,
                contribution: AttachmentContribution {
                    operation_id: "attach".to_owned(),
                    accepted_media_types: vec![handle.declared_media_type.clone()],
                    max_byte_len: U64::new(1024),
                    max_count: U64::new(4),
                    insertion_method: InsertionMethod::TypedSubmission,
                    external_destination: Nullable::null(),
                    model_media_capability: false,
                },
            },
            None,
            None,
        )
        .expect("binds the attachment");
    controller
        .transfer()
        .service()
        .draft(actor, draft.draft_id)
        .expect("reads the draft")
}

/// A new draft that names no session and holds nothing.
pub(super) fn an_empty_draft(
    controller: &crate::service::Controller,
    environment_id: kr_protocol::ids::EnvironmentId,
    actor: &kr_protocol::ids::ActorId,
) -> kr_protocol::transfer::DraftRecord {
    controller
        .transfer()
        .service()
        .draft_create(
            actor,
            &kr_protocol::transfer::DraftCreateParams {
                environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::null(),
                application_instance_id: Nullable::null(),
                text: "look at this".to_owned(),
            },
            None,
            None,
            None,
        )
        .expect("creates the draft")
        .draft
}

/// A new draft that names no session and holds one published attachment.
pub(super) fn a_draft_holding_an_attachment(
    controller: &crate::service::Controller,
    environment_id: kr_protocol::ids::EnvironmentId,
    actor: &kr_protocol::ids::ActorId,
    name: &str,
) -> kr_protocol::ids::DraftId {
    let handle = a_published_attachment(controller, environment_id, actor, name);
    let draft = an_empty_draft(controller, environment_id, actor);
    bound_to_a_draft(controller, actor, &draft, &handle).draft_id
}

/// A new draft written for `application_instance_id` that holds one published attachment.
fn a_draft_written_for(
    controller: &crate::service::Controller,
    environment_id: kr_protocol::ids::EnvironmentId,
    actor: &kr_protocol::ids::ActorId,
    application_instance_id: kr_protocol::ids::ApplicationInstanceId,
    name: &str,
) -> kr_protocol::ids::DraftId {
    let handle = a_published_attachment(controller, environment_id, actor, name);
    let draft = controller
        .transfer()
        .service()
        .draft_create(
            actor,
            &kr_protocol::transfer::DraftCreateParams {
                environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::null(),
                application_instance_id: Nullable::some(application_instance_id),
                text: "look at this".to_owned(),
            },
            Some(kr_protocol::ids::AgentBindingRevision::new(1)),
            None,
            None,
        )
        .expect("creates the draft")
        .draft;
    bound_to_a_draft(controller, actor, &draft, &handle).draft_id
}

/// `prompt`, made for `application_instance_id` instead of the application it was built for.
fn made_for_application(
    mut prompt: MutationRequest,
    application_instance_id: kr_protocol::ids::ApplicationInstanceId,
) -> MutationRequest {
    let mut params: kr_protocol::agent::AgentPromptParams =
        prompt.params.to_typed().expect("a prompt's parameters");
    params.target.subject.application_instance_id = application_instance_id;
    prompt.params = ParamsValue::from_typed(&params).expect("encodes");
    if prompt.target.application_instance_id.is_present() {
        prompt.target.application_instance_id = Nullable::some(application_instance_id);
    }
    prompt
}

/// `prompt`, made under `revision` of its application's binding instead of the revision it was
/// built for.
fn made_at_binding(
    mut prompt: MutationRequest,
    revision: kr_protocol::ids::AgentBindingRevision,
) -> MutationRequest {
    let mut params: kr_protocol::agent::AgentPromptParams =
        prompt.params.to_typed().expect("a prompt's parameters");
    params.target.binding_revision = revision;
    prompt.params = ParamsValue::from_typed(&params).expect("encodes");
    if prompt.target.agent_binding_revision.is_present() {
        prompt.target.agent_binding_revision = Nullable::some(revision);
    }
    prompt
}

/// `request`, rebuilt as the `draft.create` that writes a draft for `application` in `session_id`
/// under `revision` of its binding, with the target and the parameters that name them.
fn a_create_naming(
    mut request: MutationRequest,
    environment_id: kr_protocol::ids::EnvironmentId,
    session_id: SessionId,
    application: kr_protocol::ids::ApplicationInstanceId,
    revision: kr_protocol::ids::AgentBindingRevision,
) -> MutationRequest {
    request.method = Method::DraftCreate.into();
    request.params = ParamsValue::from_typed(&kr_protocol::transfer::DraftCreateParams {
        environment_id,
        device_id: Nullable::null(),
        session_id: Nullable::some(session_id),
        application_instance_id: Nullable::some(application),
        text: "look at this".to_owned(),
    })
    .expect("encodes");
    request.target.application_instance_id = Nullable::some(application);
    request.target.agent_binding_revision = Nullable::some(revision);
    request
}

fn confirmed_draft(
    controller: &crate::service::Controller,
    actor: &kr_protocol::ids::ActorId,
    draft_id: kr_protocol::ids::DraftId,
) -> ParamsValue {
    let revision = controller
        .transfer()
        .service()
        .draft(actor, draft_id)
        .expect("reads the draft")
        .revision;
    ParamsValue::from_typed(&std::collections::BTreeMap::from([(
        kr_protocol::action::DRAFT_REVISION_KEY,
        revision,
    )]))
    .expect("encodes the confirmed revision")
}

/// A prompt a device makes to the scripted session, naming `draft_id`.
pub(super) fn a_prompt_naming(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    connection: &super::RemoteConnection,
    method: Method,
    request_id: u64,
    draft_id: kr_protocol::ids::DraftId,
) -> MutationRequest {
    let params = kr_protocol::agent::AgentPromptParams {
        target: kr_protocol::agent::AgentMutationTarget {
            subject: kr_protocol::agent::AgentSubject {
                session_id: world.session_id,
                application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(
                    kr_ipc::new_uuid(),
                ),
            },
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
        },
        draft_id: Nullable::some(draft_id),
        text: Nullable::null(),
    };
    let mut request = device_mutation(
        world,
        connection,
        method,
        request_id,
        ParamsValue::from_typed(&params).expect("encodes"),
    );
    request.expected = confirmed_draft(&world.controller, &connection.device.principal(), draft_id);
    request
}

/// A device that may view a session and prompt its agent, paired with `controller`.
pub(super) fn prompting_and_viewing(
    controller: &crate::service::Controller,
    byte: u8,
) -> crate::service::net::devices::DeviceRecord {
    use kr_protocol::rights::ActionRight;

    paired(controller, byte, |grant| {
        grant.actions = [ActionRight::SessionView, ActionRight::AgentPrompt]
            .into_iter()
            .collect();
    })
}

/// The attachments of a draft, as the transfer service holds them.
fn the_attachments_of(
    controller: &crate::service::Controller,
    actor: &kr_protocol::ids::ActorId,
    draft_id: kr_protocol::ids::DraftId,
) -> Vec<kr_protocol::transfer::AttachmentHandle> {
    controller
        .transfer()
        .service()
        .draft(actor, draft_id)
        .expect("reads the draft")
        .attachments
        .into_iter()
        .map(|attachment| attachment.handle)
        .collect()
}

/// Whether the attachment of a draft that holds one has been submitted.
fn is_submitted(
    controller: &crate::service::Controller,
    actor: &kr_protocol::ids::ActorId,
    draft_id: kr_protocol::ids::DraftId,
) -> bool {
    the_attachments_of(controller, actor, draft_id)[0].submitted
}

/// KR-REQ-14.11: a prompt a device sends or queues with a draft puts the draft's attachments under
/// the session's retention from the moment it is forwarded, whatever the worker then does.
///
/// The draft names no session, so the session the prompt goes to is what holds the attachment. The
/// record is made before the worker is asked, so a worker that is still deciding, one that refuses
/// and a connection that has ended all leave it in place: a file this host was asked to hand to a
/// session is never left on the seven-day window of an unused attachment. What the draft gets
/// after that is held too. A prompt that is refused before it is forwarded, for want of the right
/// to prompt, records nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_naming_a_draft_puts_its_attachments_under_the_sessions_retention_when_forwarded()
{
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, prompting_and_viewing(controller, 41));
    let actor = connection.device.principal();
    let answered_ok = |answer: &super::Answered| {
        matches!(
            answer.frame(),
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Ok(_),
                ..
            })
        )
    };

    // A device that may not prompt is refused before anything is forwarded, and nothing is
    // recorded for the draft it named.
    let viewer = super::RemoteConnection::for_test(
        controller,
        paired(controller, 44, |grant| {
            grant.actions = [ActionRight::SessionView].into_iter().collect();
        }),
    );
    let viewer_actor = viewer.device.principal();
    let withheld = a_draft_holding_an_attachment(
        controller,
        world.environment_id,
        &viewer_actor,
        "viewer.bin",
    );
    script.accepts_prompts(true);
    let answer = viewer
        .answer_now(ControlFrame::Mutation(Box::new(a_prompt_naming(
            &world,
            &viewer,
            Method::AgentPromptSubmit,
            1,
            withheld,
        ))))
        .await
        .expect("the prompt is answered");
    assert!(!answered_ok(&answer), "{:?}", answer.frame());
    assert!(!is_submitted(controller, &viewer_actor, withheld));

    // The worker is still deciding, and the connection ends while it does: the record is already
    // there, and stays.
    let held = a_draft_holding_an_attachment(controller, world.environment_id, &actor, "held.bin");
    let (arrived, go) = script.hold_the_next_prompt();
    {
        let answering = connection.answer_now(ControlFrame::Mutation(Box::new(a_prompt_naming(
            &world,
            &connection,
            Method::AgentPromptSubmit,
            2,
            held,
        ))));
        tokio::pin!(answering);
        tokio::select! {
            _ = &mut answering => panic!("the worker was holding the prompt"),
            reached = arrived => reached.expect("the prompt reaches the worker"),
        }
        assert!(
            is_submitted(controller, &actor, held),
            "recorded before the worker has answered"
        );
        // The connection ends here: nothing is left to hear the answer.
    }
    let _ = go.send(());
    let handle = the_attachments_of(controller, &actor, held).remove(0);
    assert!(handle.submitted);
    assert_eq!(handle.session_id, Nullable::some(world.session_id));

    // An attachment belongs to one session. A prompt to another is refused before anything is
    // forwarded, and records nothing.
    let sent_before = script.forwarded().len();
    let foreign = a_published_attachment_for(
        controller,
        world.environment_id,
        &actor,
        "foreign.bin",
        Some(kr_protocol::ids::SessionId::new(kr_ipc::new_uuid())),
    );
    let foreign_draft = an_empty_draft(controller, world.environment_id, &actor);
    let foreign_draft = bound_to_a_draft(controller, &actor, &foreign_draft, &foreign).draft_id;
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(a_prompt_naming(
            &world,
            &connection,
            Method::AgentPromptSubmit,
            6,
            foreign_draft,
        ))))
        .await
        .expect("the prompt is answered");
    assert!(!answered_ok(&answer), "{:?}", answer.frame());
    assert_eq!(script.forwarded().len(), sent_before, "nothing was sent");
    assert!(!is_submitted(controller, &actor, foreign_draft));

    // A worker that refuses the prompt leaves the attachment with that session: it was sent one.
    let refused =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "refused.bin");
    script.accepts_prompts(false);
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(a_prompt_naming(
            &world,
            &connection,
            Method::AgentPromptSubmit,
            3,
            refused,
        ))))
        .await
        .expect("the prompt is answered");
    assert!(!answered_ok(&answer), "{:?}", answer.frame());
    assert!(is_submitted(controller, &actor, refused));

    // A queued prompt is held by the session's agent from the moment the worker takes it.
    let queued =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "queued.bin");
    script.accepts_prompts(true);
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(a_prompt_naming(
            &world,
            &connection,
            Method::AgentPromptQueue,
            4,
            queued,
        ))))
        .await
        .expect("the queued prompt is answered");
    assert!(answered_ok(&answer), "{:?}", answer.frame());
    assert!(is_submitted(controller, &actor, queued));

    // The session's agent reads the draft when it does, so an attachment bound after the draft was
    // sent is held as well.
    let later = a_published_attachment(controller, world.environment_id, &actor, "later.bin");
    let sent = controller
        .transfer()
        .service()
        .draft(&actor, queued)
        .expect("reads the draft");
    bound_to_a_draft(controller, &actor, &sent, &later);
    let held = the_attachments_of(controller, &actor, queued);
    assert_eq!(held.len(), 2);
    assert!(held.iter().all(|handle| handle.submitted));
    assert!(
        held.iter()
            .all(|handle| handle.session_id == Nullable::some(world.session_id))
    );

    // A caller cannot submit a draft that this host does not hold.
    let mut unknown = a_prompt_naming(&world, &connection, Method::AgentPromptSubmit, 5, queued);
    let mut params: kr_protocol::agent::AgentPromptParams =
        unknown.params.to_typed().expect("prompt");
    params.draft_id = Nullable::some(kr_protocol::ids::DraftId::new(kr_ipc::new_uuid()));
    unknown.params = ParamsValue::from_typed(&params).expect("encodes");
    let before = script.forwarded().len();
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(unknown)))
        .await
        .expect("the prompt is answered");
    assert!(!answered_ok(&answer), "{:?}", answer.frame());
    assert_eq!(script.forwarded().len(), before);
    world.serving.abort();
}

/// KR-REQ-14.11: a prompt that names a draft, made by a caller at this machine, is recorded as the
/// draft sent to the session before the worker is asked, exactly as a paired device's is, and
/// reaches the worker through this daemon as the local owner's own action.
///
/// The worker is still deciding when the check is made, so the record cannot be something the
/// worker's answer, or the connection that hears it, decides.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_prompt_naming_a_draft_is_recorded_before_the_worker_is_asked() {
    use kr_protocol::envelope::ControlFrame;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let admission = fake::admission(controller, world.accepted).await;
    let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let draft_id =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "local.bin");

    let mutation = a_local_prompt(
        &world,
        &admission,
        ActionId::new(kr_ipc::new_uuid()),
        Nullable::some(draft_id),
        Nullable::null(),
    );

    let (arrived, go) = script.hold_the_next_prompt();
    let mut performing = tokio::spawn({
        let controller = std::sync::Arc::clone(controller);
        let actor = actor.clone();
        async move {
            controller
                .perform(&actor, admission.connection_id, None, mutation)
                .await
        }
    });
    tokio::select! {
        answered = &mut performing => panic!("the worker was holding the prompt: {answered:?}"),
        reached = arrived => reached.expect("the prompt reaches the worker"),
    }
    assert!(
        is_submitted(controller, &actor, draft_id),
        "recorded before the worker has answered"
    );
    let handle = the_attachments_of(controller, &actor, draft_id).remove(0);
    assert_eq!(handle.session_id, Nullable::some(world.session_id));
    let _ = go.send(());
    let answer = performing.await.expect("the prompt is answered");
    assert!(
        matches!(
            answer,
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Ok(_),
                ..
            })
        ),
        "{answer:?}"
    );
    let sent = prompts_the_worker_was_asked_to_take(&script);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].actor.ingress,
        kr_protocol::actor::ActorIngress::LocalIpc
    );
    world.serving.abort();
}

/// KR-REQ-12.06: a draft written for one application is not sent by a prompt for another, whether
/// the prompt comes from a paired device or from a caller at this machine. It is refused as a
/// conflict before the draft is recorded as sent and before the worker is asked, and the draft is
/// left as it was; the prompt for the application the draft was written for goes through.
///
/// The paired device's refused prompt is a queued one and the local caller's is a submitted one:
/// both are the same record, and each method reaches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_06_a_draft_written_for_another_application_is_a_conflict_on_either_prompt_route()
{
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::ApplicationInstanceId;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let written_for = ApplicationInstanceId::new(kr_ipc::new_uuid());
    let elsewhere = ApplicationInstanceId::new(kr_ipc::new_uuid());
    let answered_ok = |frame: &ControlFrame| {
        matches!(
            frame,
            ControlFrame::Response(kr_protocol::envelope::Response {
                outcome: kr_protocol::envelope::Outcome::Ok(_),
                ..
            })
        )
    };

    // A paired device.
    let connection =
        super::RemoteConnection::for_test(controller, prompting_and_viewing(controller, 61));
    let actor = connection.device.principal();
    let draft_id = a_draft_written_for(
        controller,
        world.environment_id,
        &actor,
        written_for,
        "paired.bin",
    );
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(made_for_application(
            a_prompt_naming(&world, &connection, Method::AgentPromptQueue, 1, draft_id),
            elsewhere,
        ))))
        .await
        .expect("the prompt is answered");
    assert_eq!(
        error_of(answer.frame()).code,
        ErrorCode::DraftConflict,
        "{:?}",
        answer.frame()
    );
    assert!(
        prompts_the_worker_was_asked_to_take(&script).is_empty(),
        "nothing was sent"
    );
    assert!(
        !is_submitted(controller, &actor, draft_id),
        "and the draft was not recorded as sent"
    );
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(made_for_application(
            a_prompt_naming(&world, &connection, Method::AgentPromptQueue, 2, draft_id),
            written_for,
        ))))
        .await
        .expect("the prompt is answered");
    assert!(answered_ok(answer.frame()), "{:?}", answer.frame());
    assert!(is_submitted(controller, &actor, draft_id));
    assert_eq!(prompts_the_worker_was_asked_to_take(&script).len(), 1);

    // A caller at this machine.
    let admission = fake::admission(controller, world.accepted).await;
    let local = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let draft_id = a_draft_written_for(
        controller,
        world.environment_id,
        &local,
        written_for,
        "local.bin",
    );
    let prompt = |application| {
        made_for_application(
            a_local_prompt(
                &world,
                &admission,
                ActionId::new(kr_ipc::new_uuid()),
                Nullable::some(draft_id),
                Nullable::null(),
            ),
            application,
        )
    };
    let answer = controller
        .perform(&local, admission.connection_id, None, prompt(elsewhere))
        .await;
    assert_eq!(
        error_of(&answer).code,
        ErrorCode::DraftConflict,
        "{answer:?}"
    );
    assert_eq!(
        prompts_the_worker_was_asked_to_take(&script).len(),
        1,
        "nothing more was sent"
    );
    assert!(!is_submitted(controller, &local, draft_id));
    let answer = controller
        .perform(&local, admission.connection_id, None, prompt(written_for))
        .await;
    assert!(answered_ok(&answer), "{answer:?}");
    assert!(is_submitted(controller, &local, draft_id));
    assert_eq!(prompts_the_worker_was_asked_to_take(&script).len(), 2);
    world.serving.abort();
}

/// KR-REQ-12.06: a draft written under one binding revision of an application is not sent by a
/// prompt that names another, higher or lower, whether the prompt comes from a paired device or from
/// a caller at this machine. Each draft is written by its own route's `draft.create`, which states
/// the revision it was written under, and each prompt is refused as a conflict before the draft is
/// recorded as sent and before the worker is asked; the prompt for the revision the draft was
/// written under goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_06_a_draft_written_under_another_binding_revision_is_a_conflict_on_either_prompt_route()
 {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::{AgentBindingRevision, ApplicationInstanceId};
    use kr_protocol::rights::ActionRight;
    use kr_protocol::transfer::DraftCreateResult;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let application = ApplicationInstanceId::new(kr_ipc::new_uuid());
    let written_under = AgentBindingRevision::new(2);
    let answered_ok = |frame: &ControlFrame| {
        matches!(
            frame,
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        )
    };

    // A paired device.
    let device = paired(controller, 62, |grant| {
        grant.actions = ActionRight::ALL.iter().copied().collect();
    });
    let connection = super::RemoteConnection::for_test(controller, device);
    let actor = connection.device.principal();
    let handle = a_published_attachment(controller, world.environment_id, &actor, "paired.bin");
    let create = a_create_naming(
        device_mutation(
            &world,
            &connection,
            Method::DraftCreate,
            1,
            ParamsValue::empty(),
        ),
        world.environment_id,
        world.session_id,
        application,
        written_under,
    );
    let created = connection
        .answer_now(ControlFrame::Mutation(Box::new(create)))
        .await
        .expect("the create is answered");
    assert!(answered_ok(created.frame()), "{:?}", created.frame());
    let draft: kr_protocol::transfer::DraftRecord =
        super::a_draft_a_device_writes::result_of::<DraftCreateResult>(created.frame()).draft;
    let draft_id = bound_to_a_draft(controller, &actor, &draft, &handle).draft_id;
    for (request_id, revision) in [(2, 3), (3, 1)] {
        let answer = connection
            .answer_now(ControlFrame::Mutation(Box::new(made_at_binding(
                made_for_application(
                    a_prompt_naming(
                        &world,
                        &connection,
                        Method::AgentPromptQueue,
                        request_id,
                        draft_id,
                    ),
                    application,
                ),
                AgentBindingRevision::new(revision),
            ))))
            .await
            .expect("the prompt is answered");
        let ControlFrame::Response(Response {
            outcome: Outcome::Error(refused),
            ..
        }) = answer.frame()
        else {
            panic!(
                "a conflict was expected for revision {revision}: {:?}",
                answer.frame()
            );
        };
        assert_eq!(refused.code, ErrorCode::DraftConflict, "{refused:?}");
    }
    assert!(
        prompts_the_worker_was_asked_to_take(&script).is_empty(),
        "nothing was sent"
    );
    assert!(
        !is_submitted(controller, &actor, draft_id),
        "and the draft was not recorded as sent"
    );
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(made_at_binding(
            made_for_application(
                a_prompt_naming(&world, &connection, Method::AgentPromptQueue, 4, draft_id),
                application,
            ),
            written_under,
        ))))
        .await
        .expect("the prompt is answered");
    assert!(answered_ok(answer.frame()), "{:?}", answer.frame());
    assert!(is_submitted(controller, &actor, draft_id));
    assert_eq!(prompts_the_worker_was_asked_to_take(&script).len(), 1);

    // A caller at this machine.
    let admission = fake::admission(controller, world.accepted).await;
    let local = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let handle = a_published_attachment(controller, world.environment_id, &local, "local.bin");
    let create = a_create_naming(
        a_local_prompt(
            &world,
            &admission,
            ActionId::new(kr_ipc::new_uuid()),
            Nullable::null(),
            Nullable::some(kr_protocol::agent::PromptText::new("write it").expect("text")),
        ),
        world.environment_id,
        world.session_id,
        application,
        written_under,
    );
    let created = controller
        .perform(&local, admission.connection_id, None, create)
        .await;
    assert!(answered_ok(&created), "{created:?}");
    let draft: kr_protocol::transfer::DraftRecord =
        super::a_draft_a_device_writes::result_of::<DraftCreateResult>(&created).draft;
    let draft_id = bound_to_a_draft(controller, &local, &draft, &handle).draft_id;
    let prompt = |revision: u64| {
        made_at_binding(
            made_for_application(
                a_local_prompt(
                    &world,
                    &admission,
                    ActionId::new(kr_ipc::new_uuid()),
                    Nullable::some(draft_id),
                    Nullable::null(),
                ),
                application,
            ),
            AgentBindingRevision::new(revision),
        )
    };
    for revision in [3, 1] {
        let answer = controller
            .perform(&local, admission.connection_id, None, prompt(revision))
            .await;
        let ControlFrame::Response(Response {
            outcome: Outcome::Error(refused),
            ..
        }) = &answer
        else {
            panic!("a conflict was expected for revision {revision}: {answer:?}");
        };
        assert_eq!(refused.code, ErrorCode::DraftConflict, "{refused:?}");
    }
    assert_eq!(
        prompts_the_worker_was_asked_to_take(&script).len(),
        1,
        "nothing more was sent"
    );
    assert!(!is_submitted(controller, &local, draft_id));
    let answer = controller
        .perform(&local, admission.connection_id, None, prompt(2))
        .await;
    assert!(answered_ok(&answer), "{answer:?}");
    assert!(is_submitted(controller, &local, draft_id));
    assert_eq!(prompts_the_worker_was_asked_to_take(&script).len(), 2);
    world.serving.abort();
}

/// KR-REQ-14.11: a prompt made under an action identifier the worker has already used for another
/// payload is refused as a reused identifier before the draft it names is recorded or anything is
/// sent, whichever way the first prompt reached the worker, so one prompt's identifier cannot put
/// another draft's attachments under the session's retention.
///
/// The first prompt carries its text inline, so nothing here ever recorded or claimed it: only the
/// worker knows it holds the action.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_prompt_reusing_an_action_for_a_draft_is_refused_before_it_is_recorded() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let admission = fake::admission(controller, world.accepted).await;
    let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let draft_id =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "reused.bin");
    let action_id = ActionId::new(kr_ipc::new_uuid());

    let inline = a_local_prompt(
        &world,
        &admission,
        action_id,
        Nullable::null(),
        Nullable::some(kr_protocol::agent::PromptText::new("run the tests").expect("text")),
    );
    let sent = controller
        .perform(&actor, admission.connection_id, None, inline)
        .await;
    assert!(
        matches!(
            sent,
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "{sent:?}"
    );

    let reused = controller
        .perform(
            &actor,
            admission.connection_id,
            None,
            a_local_prompt(
                &world,
                &admission,
                action_id,
                Nullable::some(draft_id),
                Nullable::null(),
            ),
        )
        .await;
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(error),
        ..
    }) = reused
    else {
        panic!("a reused identifier is refused: {reused:?}");
    };
    assert_eq!(error.code, kr_protocol::error::ErrorCode::IdConflict);
    assert!(
        !is_submitted(controller, &actor, draft_id),
        "the draft was recorded under an identifier that is not its own"
    );
    assert_eq!(prompts_the_worker_was_asked_to_take(&script).len(), 1);
    world.serving.abort();
}

/// KR-REQ-14.11: a repeat of a prompt whose first attempt reached the worker is answered from the
/// receipt the worker holds, and nothing about the draft is recorded or sent again, so a record
/// that would now be refused cannot replace the answer the caller is owed.
///
/// The draft's attachment belongs to another session, so recording it for this one is refused. The
/// worker holds a receipt for this actor and this exact request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_the_worker_holds_a_receipt_for_is_answered_from_it_and_not_recorded_again() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::error::{ErrorCode, ProtocolError};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let admission = fake::admission(controller, world.accepted).await;
    let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let draft_id =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "repeat.bin");
    record_directly(
        &world,
        &actor,
        draft_id,
        kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
    )
    .await
    .expect("records the submission to another session");
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let mutation = a_local_prompt(
        &world,
        &admission,
        action_id,
        Nullable::some(draft_id),
        Nullable::null(),
    );
    script.holds_a_refused_prompt(
        &mutation,
        &actor,
        ProtocolError::new(
            ErrorCode::UnsupportedCapability,
            "no upstream takes prompts",
        ),
    );

    let repeated = controller
        .perform(&actor, admission.connection_id, None, mutation)
        .await;
    let ControlFrame::Response(Response {
        outcome: Outcome::Ok(value),
        ..
    }) = repeated
    else {
        panic!("the worker answers the repeat from its receipt: {repeated:?}");
    };
    let receipt: kr_protocol::receipt::ReceiptResponse = value.to_typed().expect("a receipt");
    assert_eq!(receipt.receipt.action_id, action_id);
    assert_eq!(receipt.receipt.actor_id, actor);
    assert_eq!(
        receipt.receipt.error.0.map(|error| error.code),
        Some(ErrorCode::UnsupportedCapability)
    );
    assert!(
        prompts_the_worker_was_asked_to_take(&script).is_empty(),
        "nothing is sent again"
    );
    world.serving.abort();
}

/// KR-REQ-14.11: a prompt the worker cannot say whether it holds a receipt for is refused with
/// what the worker said, and the draft it names is not recorded, because the worker may hold a
/// receipt that makes this a reused identifier or a repeat.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_prompt_the_worker_cannot_look_up_is_refused_and_its_draft_is_not_recorded() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    script.accepts_prompts(true);
    script.cannot_read_its_receipts();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let admission = fake::admission(controller, world.accepted).await;
    let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let draft_id =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "unknown.bin");

    let answered = controller
        .perform(
            &actor,
            admission.connection_id,
            None,
            a_local_prompt(
                &world,
                &admission,
                ActionId::new(kr_ipc::new_uuid()),
                Nullable::some(draft_id),
                Nullable::null(),
            ),
        )
        .await;
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(error),
        ..
    }) = answered
    else {
        panic!("the worker's refusal is the answer: {answered:?}");
    };
    assert_eq!(
        error.code,
        kr_protocol::error::ErrorCode::StorageUnavailable
    );
    assert!(
        !is_submitted(controller, &actor, draft_id),
        "the draft was recorded though the worker could not say whether it held a receipt"
    );
    assert!(prompts_the_worker_was_asked_to_take(&script).is_empty());
    world.serving.abort();
}

/// KR-REQ-09.12: a prompt a caller at this machine makes to a session that has closed is answered
/// that the session closed, from the closure the host recorded, as a paired device's read of it is,
/// and not that the session is unknown, which is the answer for a session this daemon holds neither
/// a worker nor a closure for. The prompt names a draft, and nothing is recorded for a session that
/// is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_prompt_for_a_session_that_closed_is_told_it_closed_and_not_that_it_is_unknown() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::error::ErrorCode;
    use kr_transport::window::{AcceptedDeadline, DeadlineBound};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_link_that_is_not_given_back::Served;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::closure_of;

    let world = Served::start().await;
    let controller = &world.controller;
    let environment_id = controller.paths().environment_id();
    let accepted = AcceptedDeadline {
        deadline: controller
            .clock
            .now()
            .checked_add(std::time::Duration::from_secs(300))
            .expect("a deadline five minutes out"),
        bound: DeadlineBound::RequestedTtl,
    };
    let admission = fake::admission(controller, accepted).await;
    let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let draft_id = a_draft_holding_an_attachment(controller, environment_id, &actor, "closed.bin");
    controller
        .retire(&closure_of(world.session_id))
        .await
        .expect("the closure is recorded");

    let code_of = |answered: ControlFrame| match answered {
        ControlFrame::Response(Response {
            outcome: Outcome::Error(error),
            ..
        }) => error.code,
        other => panic!("the prompt is refused: {other:?}"),
    };
    let closed = controller
        .perform(
            &actor,
            admission.connection_id,
            None,
            a_local_prompt_to(
                controller,
                environment_id,
                world.session_id,
                &admission,
                ActionId::new(kr_ipc::new_uuid()),
                Nullable::some(draft_id),
                Nullable::null(),
            ),
        )
        .await;
    assert_eq!(code_of(closed), ErrorCode::SessionClosed);
    assert!(
        !is_submitted(controller, &actor, draft_id),
        "a draft was recorded as sent to a session that is gone"
    );

    let unknown = controller
        .perform(
            &actor,
            admission.connection_id,
            None,
            a_local_prompt_to(
                controller,
                environment_id,
                SessionId::new(kr_ipc::new_uuid()),
                &admission,
                ActionId::new(kr_ipc::new_uuid()),
                Nullable::some(draft_id),
                Nullable::null(),
            ),
        )
        .await;
    assert_eq!(code_of(unknown), ErrorCode::UnknownSession);
}

/// KR-REQ-09.12: a prompt a caller at this machine makes to a session the registry lists as live,
/// whose worker the daemon had not reached when it started, is put to that worker, as a device's
/// attach to the session and a read of it are, and is not refused as for a session nobody holds.
/// The daemon looks for the worker again before it says there is none.
///
/// The control is a reservation the host has fenced: looking again does not undo the fence, so the
/// worker is never connected to and the prompt is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_prompt_for_a_live_session_whose_worker_was_not_reached_at_start_finds_it_first() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for fenced in [false, true] {
        let script = Scripted::new();
        script.accepts_prompts(true);
        let world = scripted::recorded_unreached(&script).await;
        let controller = &world.controller;
        if fenced {
            let mut registry = controller.registry.lock().await;
            let reservation = registry
                .reservation_for_session(world.session_id)
                .expect("the registry answers")
                .expect("the create's reservation");
            registry
                .fence(reservation.reservation_id)
                .expect("fences the reservation");
        }
        assert!(
            controller
                .directory
                .lock()
                .await
                .get(world.session_id)
                .is_none(),
            "the daemon has not reached the worker"
        );
        let admission = fake::admission(controller, world.accepted).await;
        let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
        let answered = controller
            .perform(
                &actor,
                admission.connection_id,
                None,
                a_local_prompt(
                    &world,
                    &admission,
                    ActionId::new(kr_ipc::new_uuid()),
                    Nullable::null(),
                    Nullable::some(
                        kr_protocol::agent::PromptText::new("run the tests").expect("text"),
                    ),
                ),
            )
            .await;
        if fenced {
            assert!(
                matches!(
                    answered,
                    ControlFrame::Response(Response {
                        outcome: Outcome::Error(_),
                        ..
                    })
                ),
                "a fenced reservation's worker is not reached: {answered:?}"
            );
            assert_eq!(script.connections(), 0, "nothing reached the worker");
            assert!(prompts_the_worker_was_asked_to_take(&script).is_empty());
        } else {
            assert!(
                matches!(
                    answered,
                    ControlFrame::Response(Response {
                        outcome: Outcome::Ok(_),
                        ..
                    })
                ),
                "{answered:?}"
            );
            assert_eq!(prompts_the_worker_was_asked_to_take(&script).len(), 1);
            assert!(
                controller
                    .directory
                    .lock()
                    .await
                    .get(world.session_id)
                    .is_some(),
                "the worker the prompt reached is in the directory"
            );
        }
        world.serving.abort();
    }
}

/// KR-REQ-09.12: a prompt a caller at this machine makes while another exchange holds the daemon's
/// one link to the worker waits for its turn, and a session that closes meanwhile is closed to it:
/// it is answered that the session closed, from the closure the host recorded, and nothing is
/// recorded, and nothing the worker could take is sent, for a session that is gone. It is not
/// answered as a failure of the worker, whether the link it then gets still reaches the worker or
/// the worker has ended and the daemon cannot open another.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_prompt_waiting_for_the_workers_link_while_the_session_closes_is_told_it_closed() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::error::ErrorCode;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{
        self as scripted, Scripted, closure_of,
    };

    for worker_ended in [false, true] {
        let script = Scripted::new();
        script.accepts_prompts(true);
        let world = scripted::scripted(&script).await;
        let controller = &world.controller;
        let admission = fake::admission(controller, world.accepted).await;
        let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
        let draft_id =
            a_draft_holding_an_attachment(controller, world.environment_id, &actor, "waiting.bin");

        // Another exchange holds the link, and the prompt queues behind it.
        let mut held = controller
            .worker_client(&world.worker)
            .await
            .expect("the daemon's own link");
        let mutation = a_local_prompt(
            &world,
            &admission,
            ActionId::new(kr_ipc::new_uuid()),
            Nullable::some(draft_id),
            Nullable::null(),
        );
        let prompting = tokio::spawn({
            let controller = std::sync::Arc::clone(controller);
            let actor = actor.clone();
            async move {
                controller
                    .perform(&actor, admission.connection_id, None, mutation)
                    .await
            }
        });
        // The prompt is waiting for the slot once something besides the table and the holder has
        // taken it: the slot is shared by all three.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        while controller
            .connections
            .lock()
            .await
            .get(&world.session_id)
            .map(std::sync::Arc::strong_count)
            != Some(3)
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the prompt did not queue for the worker's link"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        controller
            .retire(&closure_of(world.session_id))
            .await
            .expect("the closure is recorded");
        if worker_ended {
            // The worker has gone and its link with it, so the daemon has none to hand over and
            // none it can open.
            world.serving.abort();
            drop(held);
        } else {
            held.give_back();
            drop(held);
        }

        let answered = prompting.await.expect("the prompt's task ends");
        let ControlFrame::Response(Response {
            outcome: Outcome::Error(error),
            ..
        }) = answered
        else {
            panic!("a prompt for a session that closed was taken: {answered:?}");
        };
        assert_eq!(
            error.code,
            ErrorCode::SessionClosed,
            "worker ended: {worker_ended}: {error}"
        );
        assert!(
            !is_submitted(controller, &actor, draft_id),
            "a draft was recorded as sent to a session that is gone"
        );
        assert!(
            prompts_the_worker_was_asked_to_take(&script).is_empty(),
            "nothing was sent to the worker of a session that closed"
        );
        world.serving.abort();
    }
}

/// KR-REQ-09.12: an exact repeat of a prompt, made while another exchange holds the daemon's one
/// link to the worker, is answered from the receipt the worker holds for its first attempt even when
/// the session closes while it waits: the closure is recorded and the worker still answers, and what
/// a duplicate is owed is the existing receipt. Nothing is recorded, and nothing the worker could
/// take is sent, whether the repeat carries the window of the connection it is made on or one this
/// connection never issued, and whether it carries its text or names a draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_waiting_for_the_workers_link_while_the_session_closes_is_answered_from_its_receipt()
 {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::error::{ErrorCode, ProtocolError};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{
        self as scripted, Scripted, closure_of,
    };

    for (own_window, names_a_draft) in [(true, false), (false, false), (true, true), (false, true)]
    {
        let script = Scripted::new();
        script.accepts_prompts(true);
        let world = scripted::scripted(&script).await;
        let controller = &world.controller;
        let admission = fake::admission(controller, world.accepted).await;
        // The window a repeat from a replacement connection carries is one this connection never
        // issued, so it arrives with no deadline.
        let other_connection = fake::admission(controller, world.accepted).await;
        let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
        let action_id = ActionId::new(kr_ipc::new_uuid());
        let draft_id =
            a_draft_holding_an_attachment(controller, world.environment_id, &actor, "repeat.bin");
        let (draft, text) = if names_a_draft {
            (Nullable::some(draft_id), Nullable::null())
        } else {
            (
                Nullable::null(),
                Nullable::some(kr_protocol::agent::PromptText::new("run the tests").expect("text")),
            )
        };
        let mutation = a_local_prompt(
            &world,
            if own_window {
                &admission
            } else {
                &other_connection
            },
            action_id,
            draft,
            text,
        );
        script.holds_a_refused_prompt(
            &mutation,
            &actor,
            ProtocolError::new(
                ErrorCode::UnsupportedCapability,
                "no upstream takes prompts",
            ),
        );

        let mut held = controller
            .worker_client(&world.worker)
            .await
            .expect("the daemon's own link");
        let repeating = tokio::spawn({
            let controller = std::sync::Arc::clone(controller);
            let actor = actor.clone();
            async move {
                controller
                    .perform(&actor, admission.connection_id, None, mutation)
                    .await
            }
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        while controller
            .connections
            .lock()
            .await
            .get(&world.session_id)
            .map(std::sync::Arc::strong_count)
            != Some(3)
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the repeat did not queue for the worker's link"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        controller
            .retire(&closure_of(world.session_id))
            .await
            .expect("the closure is recorded");
        held.give_back();
        drop(held);

        let repeated = repeating.await.expect("the repeat's task ends");
        let ControlFrame::Response(Response {
            outcome: Outcome::Ok(value),
            ..
        }) = repeated
        else {
            panic!(
                "the worker answers the repeat from its receipt (own window {own_window}, draft \
                 {names_a_draft}): {repeated:?}"
            );
        };
        let receipt: kr_protocol::receipt::ReceiptResponse = value.to_typed().expect("a receipt");
        assert_eq!(receipt.receipt.action_id, action_id);
        assert!(prompts_the_worker_was_asked_to_take(&script).is_empty());
        assert!(
            !is_submitted(controller, &actor, draft_id),
            "nothing is recorded for a session that is gone"
        );
        world.serving.abort();
    }
}

/// KR-REQ-14.11: the first time a daemon of this build starts over a transfer journal an earlier
/// build wrote it notes every session the host knows, because each was started by a daemon of an
/// earlier build whose worker may take a draft prompt this host is not told of. A daemon that starts
/// again over the same journal notes nothing: a session started since has a worker that refuses such
/// a prompt. A journal this build makes has no earlier session to note.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sessions_a_daemon_knows_at_its_first_start_over_an_earlier_builds_journal_are_noted() {
    use std::collections::BTreeSet;

    use kr_transfer::Noting;

    use crate::service::a_close_a_worker_never_answers::Silent;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{
        self as scripted, Scripted, restarted,
    };

    let noted = |world: &Silent| -> BTreeSet<kr_protocol::ids::SessionId> {
        world
            .controller
            .transfer()
            .service()
            .unseen_prompt_sessions()
            .expect("reads the journal")
    };
    let noting = |world: &Silent| {
        world
            .controller
            .transfer()
            .service()
            .noting()
            .expect("reads the journal")
    };

    // A journal this build made has nothing to note, whatever session the host comes to know.
    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    assert_eq!(noting(&world), Noting::Done);
    let world = restarted(world).await;
    assert_eq!(noting(&world), Noting::Done);
    assert!(noted(&world).is_empty());

    // A journal an earlier build wrote has never been noted, and its start notes the session.
    rusqlite::Connection::open(kr_transfer::staging::StagingArea::store_path(
        &world._temp.environment(),
    ))
    .expect("opens the transfer journal")
    .execute("UPDATE schema_version SET version = 2", [])
    .expect("makes the journal one an earlier build wrote");
    let world = restarted(world).await;
    assert_eq!(noting(&world), Noting::Held);
    assert_eq!(noted(&world), BTreeSet::from([world.session_id]));

    // A start after that notes nothing more.
    let world = restarted(world).await;
    assert_eq!(noted(&world), BTreeSet::from([world.session_id]));
    world.serving.abort();
}

/// KR-REQ-14.11: the sessions noted at a first start are settled once none of them can run a worker,
/// and not before. Settling puts what a noted session names under that session's retention, as if
/// it had been submitted to it, and forgets the sessions, so the sweep no longer reads them. A start
/// that follows notes nothing again, and an attachment that names no noted session is not touched.
///
/// A noted session that is live keeps the noting, and so does a fenced launch whose process still
/// runs: the host never reaches its worker and has no closure for it. A session that closed, a launch
/// that failed and a fenced launch whose process has ended do not, though only the first has a
/// closure record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sessions_noted_at_a_first_start_are_settled_once_none_of_them_can_run_a_worker() {
    use std::collections::BTreeSet;

    use crate::registry::LaunchPhase;
    use crate::service::a_close_a_worker_never_answers::Silent;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{
        self as scripted, Scripted, closure_of, restarted,
    };

    let noted = |world: &Silent| -> BTreeSet<kr_protocol::ids::SessionId> {
        world
            .controller
            .transfer()
            .service()
            .unseen_prompt_sessions()
            .expect("reads the journal")
    };
    let sweep = |world: &Silent| {
        let swept = world
            .controller
            .transfer()
            .sweep(&std::sync::Arc::downgrade(&world.controller));
        async move { swept.await.expect("the sweep runs") }
    };
    let submitted = |world: &Silent,
                     actor: &kr_protocol::ids::ActorId,
                     handle: &kr_protocol::transfer::AttachmentHandle| {
        world
            .controller
            .transfer()
            .service()
            .attachment_handle(actor, handle.transfer_id)
            .expect("reads the attachment")
            .submitted
    };

    // A start over a journal no earlier build noted finds a live session and two launches that
    // never started, and notes all three.
    let script = Scripted::new();
    let world = scripted::reported_late(&script).await;
    let failed = scripted::reserved(&world, None, "/").await;
    let fenced = scripted::reserved(&world, None, "/").await;
    let path = kr_transfer::staging::StagingArea::store_path(&world._temp.environment());
    let journal = || rusqlite::Connection::open(&path).expect("opens the transfer journal");
    let tables = |journal: &rusqlite::Connection| -> i64 {
        journal
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name IN
                     ('unseen_prompt_sessions', 'unseen_prompts_noted')",
                [],
                |row| row.get(0),
            )
            .expect("reads the journal's tables")
    };
    assert_eq!(
        tables(&journal()),
        0,
        "a journal this build made has neither"
    );
    journal()
        .execute("UPDATE schema_version SET version = 2", [])
        .expect("makes the journal one an earlier build wrote");
    let world = restarted(world).await;
    let controller = &world.controller;
    let all = BTreeSet::from([world.session_id, failed.session_id, fenced.session_id]);
    assert_eq!(noted(&world), all);
    assert_eq!(tables(&journal()), 2, "the noting is kept in two tables");
    for launch in [&failed, &fenced] {
        assert_eq!(
            controller
                .registry
                .lock()
                .await
                .reservation(launch.reservation_id)
                .expect("the registry answers")
                .expect("the launch's reservation")
                .phase,
            LaunchPhase::Failed,
            "the start resolved a launch that never started"
        );
    }

    let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let belonging = a_published_attachment_for(
        controller,
        world.environment_id,
        &actor,
        "belonging.bin",
        Some(world.session_id),
    );
    let loose = a_published_attachment(controller, world.environment_id, &actor, "loose.bin");

    // The session runs, so nothing is settled.
    sweep(&world).await;
    assert_eq!(noted(&world), all);
    assert_eq!(tables(&journal()), 2);
    assert!(!submitted(&world, &actor, &belonging));

    // It closes just now, so what was submitted to it is within the thirty days a closed session
    // keeps it, but one launch was fenced after all, and its process runs.
    let mut closure = closure_of(world.session_id);
    closure.closed_at_ms = kr_protocol::scalars::TimestampMs::new(controller.settled_now_ms());
    controller
        .retire(&closure)
        .await
        .expect("the closure is recorded");
    {
        let mut registry = controller.registry.lock().await;
        registry
            .fence(fenced.reservation_id)
            .expect("fences the reservation");
        registry
            .record_launch(
                fenced.reservation_id,
                &kr_ipc::identity::current_process_start_identity().expect("a process identity"),
            )
            .expect("records the launcher");
    }
    sweep(&world).await;
    assert_eq!(noted(&world), all);
    assert_eq!(tables(&journal()), 2);
    assert!(!submitted(&world, &actor, &belonging));

    // Its process has ended, and nothing noted can run a worker.
    controller
        .registry
        .lock()
        .await
        .record_launch(
            fenced.reservation_id,
            &kr_ipc::identity::ended_process_identity(4_000_001),
        )
        .expect("records the launcher");
    sweep(&world).await;
    assert!(noted(&world).is_empty(), "the sessions are forgotten");
    assert_eq!(tables(&journal()), 0, "and both tables are gone");
    assert!(
        submitted(&world, &actor, &belonging),
        "what a noted session names is under its retention"
    );
    assert!(
        !submitted(&world, &actor, &loose),
        "what names no noted session is on its own window"
    );

    // A start after that notes nothing: the sessions are in the registry still, and what was
    // settled stays settled.
    let world = restarted(world).await;
    assert!(noted(&world).is_empty());
    assert_eq!(tables(&journal()), 0);
    world.serving.abort();
}

/// Records that a draft is sent to a session as the daemon does for a prompt, under an admission
/// that stands.
async fn record_directly(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    actor: &kr_protocol::ids::ActorId,
    draft_id: kr_protocol::ids::DraftId,
    session_id: kr_protocol::ids::SessionId,
) -> Result<usize, kr_protocol::error::ProtocolError> {
    let admission = crate::service::a_close_a_worker_never_answers::admission(
        &world.controller,
        world.accepted,
    )
    .await;
    world
        .controller
        .transfer()
        .record_submission(
            actor,
            crate::transfer::PromptedDraft {
                draft_id,
                application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(
                    kr_ipc::new_uuid(),
                ),
                binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
            },
            world
                .controller
                .transfer()
                .service()
                .draft(actor, draft_id)
                .expect("reads the draft")
                .revision,
            session_id,
            0,
            crate::transfer::TransferAdmission::new(
                std::sync::Arc::clone(&world.controller),
                admission,
            ),
        )
        .await
}

/// Stops the record of a draft where it has passed the daemon's own check and not yet entered the
/// transfer service, brings `lapse` about there, and lets the record go on.
async fn lapsing_before_the_record(
    controller: &std::sync::Arc<crate::service::Controller>,
    lapse: impl FnOnce(),
    prompt: impl std::future::Future<Output = ()>,
) {
    let (arrived, release) = controller.transfer().pause_after_the_outer_check();
    let lapsing = async {
        tokio::task::spawn_blocking(move || {
            arrived.recv_timeout(std::time::Duration::from_secs(30))
        })
        .await
        .expect("the waiting thread finishes")
        .expect("the record reaches the place it is stopped at");
        lapse();
        release.send(()).expect("the record goes on");
    };
    tokio::join!(prompt, lapsing);
}

/// KR-REQ-14.11, KR-REQ-09.09: the record of the draft a local prompt names is made under the
/// admission the prompt arrived under, asked where the transfer service writes. A registration
/// withdrawn after the daemon's own check and before the service's lock leaves the draft as it was,
/// and the prompt is refused and not sent.
///
/// The control is the same prompt with its registration standing, which the neighbouring tests
/// carry: it is recorded and sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_prompt_whose_admission_lapses_before_its_draft_is_recorded_records_nothing() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let admission = fake::admission(controller, world.accepted).await;
    let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let draft_id =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "lapsed.bin");
    let mutation = a_local_prompt(
        &world,
        &admission,
        ActionId::new(kr_ipc::new_uuid()),
        Nullable::some(draft_id),
        Nullable::null(),
    );

    let mut answered = None;
    lapsing_before_the_record(
        controller,
        || {
            controller.admitted_write().remove(&admission.connection_id);
        },
        async {
            answered = Some(
                controller
                    .perform(&actor, admission.connection_id, None, mutation)
                    .await,
            );
        },
    )
    .await;
    let Some(ControlFrame::Response(Response {
        outcome: Outcome::Error(error),
        ..
    })) = answered
    else {
        panic!("the prompt is refused: {answered:?}");
    };
    // The route is the worker's, whose answer is a copy as far as the door can tell: with the
    // registration gone the caller is not shown what became of the prompt, whatever the refusal.
    assert_eq!(error.code, kr_protocol::error::ErrorCode::OutcomeUnknown);
    assert!(
        !is_submitted(controller, &actor, draft_id),
        "the draft was recorded after its admission had lapsed"
    );
    assert!(
        prompts_the_worker_was_asked_to_take(&script).is_empty(),
        "and the prompt was sent"
    );
    world.serving.abort();
}

/// KR-REQ-09.09: what a worker answers a local prompt with is a copy as far as the host can tell, so
/// it is told under the strict check wherever the fence lands once it has arrived: the worker's
/// acceptance, and the refusal of a worker that does not accept it, are both not shown. The controls: with no fence the acceptance, and the
/// worker's own refusal, are given as they are.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workers_answer_to_a_local_prompt_is_not_shown_once_a_fence_lands_after_it_arrives() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::error::ErrorCode;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for (refused, fenced) in [(false, false), (true, false), (false, true), (true, true)] {
        let script = Scripted::new();
        script.accepts_prompts(!refused);
        // A refusal that says the prompt was not taken: the fence must turn it into what the
        // host cannot say, and not into the fence's own refusal.
        script.refuses_with(ErrorCode::InvalidArgument);
        let world = scripted::scripted(&script).await;
        let controller = &world.controller;
        let admission = fake::admission(controller, world.accepted).await;
        let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
        let mutation = a_local_prompt(
            &world,
            &admission,
            ActionId::new(kr_ipc::new_uuid()),
            Nullable::null(),
            Nullable::some(kr_protocol::agent::PromptText::new("run the tests").expect("text")),
        );
        let (arrived, release) = controller.pause_after_a_route_answers();
        let door = controller.perform(&actor, admission.connection_id, None, mutation);
        let landing = async {
            tokio::time::timeout(std::time::Duration::from_secs(30), arrived)
                .await
                .expect("the worker's answer arrives")
                .expect("the pause is armed");
            if fenced {
                controller.hold_fence(true);
            }
            release.send(()).expect("the door goes on");
        };
        let (answered, ()) = tokio::join!(door, landing);
        match (&answered, refused, fenced) {
            (
                ControlFrame::Response(Response {
                    outcome: Outcome::Ok(_),
                    ..
                }),
                false,
                false,
            ) => {}
            (
                ControlFrame::Response(Response {
                    outcome: Outcome::Error(error),
                    ..
                }),
                true,
                false,
            ) => assert_eq!(
                error.code,
                ErrorCode::InvalidArgument,
                "the worker's own refusal is given as it is: {error:?}"
            ),
            (
                ControlFrame::Response(Response {
                    outcome: Outcome::Error(error),
                    ..
                }),
                _,
                true,
            ) => {
                assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{error:?}");
                assert_eq!(
                    error.message,
                    crate::error::ControllerError::outcome_not_shown().to_string()
                );
            }
            _ => panic!("refused {refused}, fenced {fenced}: {answered:?}"),
        }
        world.serving.abort();
    }
}

/// KR-REQ-09.09: what a worker answers a local prompt with is a copy as far as the host can tell, so
/// a withdrawal of another device that restamps the registration after the worker's answer arrived
/// and before it is told has the caller not shown the acceptance, whose effect stands: the worker
/// was sent the prompt once. A repeat of the prompt on the same connection is admitted under the
/// new revision and answered from the worker's receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workers_acceptance_across_a_restamp_is_not_shown_and_the_repeat_is_answered() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_copy_meets_a_restamp::another_devices_withdrawal;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let admission = fake::admission(controller, world.accepted).await;
    let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let mutation = a_local_prompt(
        &world,
        &admission,
        ActionId::new(kr_ipc::new_uuid()),
        Nullable::null(),
        Nullable::some(kr_protocol::agent::PromptText::new("run the tests").expect("text")),
    );
    let before = controller
        .admitted_revision(admission.connection_id)
        .expect("the connection stands")
        .get();

    let (arrived, release) = controller.pause_after_a_route_answers();
    let door = controller.perform(&actor, admission.connection_id, None, mutation.clone());
    let restamping = async {
        tokio::time::timeout(std::time::Duration::from_secs(30), arrived)
            .await
            .expect("the worker's answer arrives")
            .expect("the pause is armed");
        another_devices_withdrawal(controller).await;
        release.send(()).expect("the door goes on");
    };
    let (told, ()) = tokio::join!(door, restamping);
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(error),
        ..
    }) = &told
    else {
        panic!("a copy across a restamp is not shown: {told:?}");
    };
    assert_eq!(
        error.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{error:?}"
    );
    assert!(
        controller
            .admitted_revision(admission.connection_id)
            .expect("the connection stands")
            .get()
            > before,
        "the registration was restamped"
    );
    assert_eq!(
        prompts_the_worker_was_asked_to_take(&script).len(),
        1,
        "the prompt was sent: its effect stands"
    );

    let again = controller
        .perform(&actor, admission.connection_id, None, mutation)
        .await;
    assert!(
        matches!(
            &again,
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "a repeat on the same connection is answered from the worker's receipt: {again:?}"
    );
    let asked = prompts_the_worker_was_asked_to_take(&script);
    assert!(
        asked.len() == 2 && asked[0].mutation.action_id == asked[1].mutation.action_id,
        "the repeat reaches the worker as the same action, which it answers from its receipt"
    );
    world.serving.abort();
}

/// KR-REQ-14.11, KR-REQ-09.09: the same for a paired device's prompt. The record is made under the
/// admission the prompt arrived under, so a device whose registration is withdrawn while the
/// prompt waits for its worker's link records nothing and sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_prompt_whose_admission_lapses_before_its_draft_is_recorded_records_nothing() {
    use kr_protocol::envelope::ControlFrame;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, prompting_and_viewing(controller, 45));
    let actor = connection.device.principal();
    let draft_id =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "paired.bin");
    let prompt = a_prompt_naming(&world, &connection, Method::AgentPromptSubmit, 7, draft_id);

    let mut answered = None;
    lapsing_before_the_record(
        controller,
        || {
            controller
                .admitted_write()
                .remove(&connection.connection_id());
        },
        async {
            answered = Some(
                connection
                    .answer_now(ControlFrame::Mutation(Box::new(prompt)))
                    .await
                    .expect("the prompt is answered"),
            );
        },
    )
    .await;
    let answered = answered.expect("the prompt was answered");
    let ControlFrame::Response(kr_protocol::envelope::Response {
        outcome: kr_protocol::envelope::Outcome::Error(error),
        ..
    }) = answered.frame()
    else {
        panic!("the prompt is refused: {:?}", answered.frame());
    };
    assert_eq!(error.code, kr_protocol::error::ErrorCode::PermissionDenied);
    assert!(
        !is_submitted(controller, &actor, draft_id),
        "the draft was recorded after its admission had lapsed"
    );
    assert!(
        prompts_the_worker_was_asked_to_take(&script).is_empty(),
        "and the prompt was sent"
    );
    world.serving.abort();
}

/// KR-REQ-14.11, KR-REQ-09.09: the deadline a prompt was admitted under is asked again where its
/// draft is recorded. The clock is moved past the deadline at the place the record is stopped,
/// with the registration standing, so it is the deadline that refuses: nothing is recorded and
/// nothing is sent, on both routes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_whose_deadline_passes_before_its_draft_is_recorded_records_nothing() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let (continuous, _wall, clocks) = crate::service::net::tests::manual_clocks();
    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted_on(&script, Some(clocks)).await;
    let controller = &world.controller;
    let past_it = || continuous.advance(std::time::Duration::from_secs(3_600));

    // A caller at this machine.
    let admission = fake::admission(controller, world.accepted).await;
    let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
    let draft_id =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "late.bin");
    let mutation = a_local_prompt(
        &world,
        &admission,
        ActionId::new(kr_ipc::new_uuid()),
        Nullable::some(draft_id),
        Nullable::null(),
    );
    let mut answered = None;
    lapsing_before_the_record(controller, past_it, async {
        answered = Some(
            controller
                .perform(&actor, admission.connection_id, None, mutation)
                .await,
        );
    })
    .await;
    let Some(ControlFrame::Response(Response {
        outcome: Outcome::Error(error),
        ..
    })) = answered
    else {
        panic!("the local prompt is refused: {answered:?}");
    };
    assert_eq!(error.code, kr_protocol::error::ErrorCode::PermissionDenied);
    assert!(
        error.message.contains("deadline"),
        "it is the deadline that refused: {}",
        error.message
    );
    assert!(!is_submitted(controller, &actor, draft_id));

    // A paired device.
    let connection =
        super::RemoteConnection::for_test(controller, prompting_and_viewing(controller, 47));
    let device = connection.device.principal();
    let draft_id =
        a_draft_holding_an_attachment(controller, world.environment_id, &device, "later.bin");
    let prompt = a_prompt_naming(&world, &connection, Method::AgentPromptSubmit, 8, draft_id);
    let mut answered = None;
    lapsing_before_the_record(controller, past_it, async {
        answered = Some(
            connection
                .answer_now(ControlFrame::Mutation(Box::new(prompt)))
                .await
                .expect("the prompt is answered"),
        );
    })
    .await;
    let answered = answered.expect("the prompt was answered");
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(error),
        ..
    }) = answered.frame()
    else {
        panic!("the paired prompt is refused: {:?}", answered.frame());
    };
    assert_eq!(error.code, kr_protocol::error::ErrorCode::PermissionDenied);
    assert!(
        error.message.contains("deadline"),
        "it is the deadline that refused: {}",
        error.message
    );
    assert!(!is_submitted(controller, &device, draft_id));
    assert!(
        prompts_the_worker_was_asked_to_take(&script).is_empty(),
        "and neither prompt was sent"
    );
    world.serving.abort();
}

/// A prompt a caller at this machine makes to the scripted session as `action_id`, naming a draft
/// or carrying its text inline, under a window issued to `admission`'s connection.
pub(super) fn a_local_prompt(
    world: &crate::service::a_close_a_worker_never_answers::Silent,
    admission: &crate::authority::AdmittedMutation,
    action_id: ActionId,
    draft_id: Nullable<kr_protocol::ids::DraftId>,
    text: Nullable<kr_protocol::agent::PromptText>,
) -> MutationRequest {
    a_local_prompt_to(
        &world.controller,
        world.environment_id,
        world.session_id,
        admission,
        action_id,
        draft_id,
        text,
    )
}

/// A prompt a caller at this machine makes to `session_id` as `action_id`, naming a draft or
/// carrying its text inline, under a window issued to `admission`'s connection.
fn a_local_prompt_to(
    controller: &crate::service::Controller,
    environment_id: kr_protocol::ids::EnvironmentId,
    session_id: SessionId,
    admission: &crate::authority::AdmittedMutation,
    action_id: ActionId,
    draft_id: Nullable<kr_protocol::ids::DraftId>,
    text: Nullable<kr_protocol::agent::PromptText>,
) -> MutationRequest {
    let window = controller
        .windows
        .issue(admission.connection_id, controller.boot_epoch)
        .expect("a window");
    let params = kr_protocol::agent::AgentPromptParams {
        target: kr_protocol::agent::AgentMutationTarget {
            subject: kr_protocol::agent::AgentSubject {
                session_id,
                application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(
                    kr_ipc::new_uuid(),
                ),
            },
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
        },
        draft_id,
        text,
    };
    MutationRequest {
        request_id: RequestId::new(1),
        method: Method::AgentPromptSubmit.into(),
        method_version: MethodVersion::V1,
        action_id,
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id,
            session_id: Nullable::some(session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::some(params.target.subject.application_instance_id),
            agent_binding_revision: Nullable::some(params.target.binding_revision),
        },
        expected: params.draft_id.0.map_or_else(ParamsValue::empty, |id| {
            let actor = kr_protocol::ids::ActorId::new("local:test").expect("a principal");
            confirmed_draft(controller, &actor, id)
        }),
        action_window_id: window.action_window_id,
        requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
        params: ParamsValue::from_typed(&params).expect("encodes"),
    }
}

/// The prompts a scripted worker was asked to take, which are the ones forwarded with a lifetime:
/// a prompt forwarded with none is only asked whether the worker holds a receipt for it.
fn prompts_the_worker_was_asked_to_take(
    script: &crate::service::a_read_that_meets_a_worker_on_its_way_out::Scripted,
) -> Vec<kr_protocol::local::ForwardedMutation> {
    script
        .forwarded()
        .into_iter()
        .filter(|forwarded| forwarded.accepted_deadline_boot_ms.get() != 0)
        .collect()
}

/// KR-REQ-14.11: a sweep judges an attachment only against a view of retention taken after the
/// attachment was read, so a draft sent to a session that began while the sweep was asking is left
/// for the next sweep and is not expired as the attachment of a session nobody knew.
///
/// The sweep stops once it has asked which sessions retain. A session this host did not know
/// then receives the draft, and the sweep, let go, expires nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sweep_leaves_a_draft_sent_to_a_session_that_began_after_it_asked() {
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let actor = prompting_and_viewing(controller, 61).principal();
    let draft_id =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "began.bin");

    let (arrived, go, swept) = controller
        .transfer()
        .sweep_paused(&std::sync::Arc::downgrade(controller));
    tokio::time::timeout(std::time::Duration::from_secs(30), arrived)
        .await
        .expect("the sweep reaches the question in time")
        .expect("the sweep says it has arrived");

    // A session the sweep's question did not cover begins, and the draft is sent to it.
    let began = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
    record_directly(&world, &actor, draft_id, began)
        .await
        .expect("records the submission");
    assert!(is_submitted(controller, &actor, draft_id));
    let _ = go.send(());

    let swept = swept.await.expect("the sweep runs");
    assert_eq!(
        swept.expired_attachments, 0,
        "an attachment submitted after the sweep asked is not judged by its answer"
    );
    world.serving.abort();
}

/// KR-REQ-10.49: the daemon's own link to a worker, the one a close made at the local door and a
/// supervised action go through, carries no history scope on the wire: it acts as the owner, whom
/// no scope bounds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_the_daemons_own_link_forwards_no_history_member() {
    use kr_protocol::rights::ActionRight;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let mut client = world
        .controller
        .worker_client(&world.worker)
        .await
        .expect("the daemon's own link");
    let rights: CanonicalSet<ActionRight> = [ActionRight::SessionClose].into_iter().collect();
    let answered = client
        .client()
        .forward(
            &fake::close_request(world.environment_id, world.session_id),
            &world.actor,
            &rights,
            kr_protocol::scalars::U64::new(u64::MAX),
            None,
        )
        .await
        .expect("the worker answers the daemon's own close");
    assert!(answered.is_ok(), "the close is accepted: {answered:?}");
    drop(client);
    assert_eq!(script.forwarded().len(), 1);
    assert_eq!(
        script.forwarded_with_history(),
        vec![false],
        "no history member reaches the worker"
    );
    world.serving.abort();
}

/// KR-REQ-10.49: a device's retry of a close whose answer the worker kept is answered, and the
/// daemon settles the kept answer first, as it settles one given now: the worker keeps the answer
/// whole, which the daemon uses for its own record. What the device is shown of a kept answer is
/// held to its grant by the worker; `kr_req_10_49_a_kept_result_is_not_shown_to_a_device` shows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_retried_close_is_answered_and_the_kept_answer_is_settled() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::session::SessionState;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    script.refuse_reads(true);
    let world = scripted::restarted(world).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 33));
    let close = fake::close_request(world.environment_id, world.session_id);
    assert!(
        connection
            .claim_route(
                &close,
                Some(world.session_id),
                connection
                    .admitted_at()
                    .await
                    .expect("the registration stands"),
                &super::forwarding::OwnClaim::none()
            )
            .is_ok(),
        "the route of the close is on record"
    );
    let accepted = script.acceptance(world.session_id);
    script.kept(
        close.action_id,
        ParamsValue::from_typed(&accepted).expect("encodes"),
    );

    let answered = connection
        .answer_now(ControlFrame::Mutation(Box::new(close)))
        .await
        .expect("the retry is answered");
    let ControlFrame::Response(Response {
        outcome: Outcome::Ok(_),
        ..
    }) = answered.frame()
    else {
        panic!("the retry is answered: {:?}", answered.frame());
    };

    // The daemon kept what the worker said of the session, so a read answers closing once the
    // worker has stopped answering.
    let (_arrived, go) = script.end_at_next_read();
    drop(go);
    let read = scripted::read(&world)
        .await
        .expect("a closing session is answered from the acceptance the worker kept");
    assert_eq!(Some(read.session), accepted.session);
    assert_eq!(
        scripted::list(&world, false).await,
        vec![(world.session_id, SessionState::Closing)]
    );
    world.serving.abort();
}

/// KR-REQ-10.49: the close result a worker kept inside its answer is read in the shape of the
/// worker's level too. One that does not read there is not passed on, the device is told the
/// outcome of its close is unknown, and the close is not sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_kept_close_result_that_does_not_read_is_not_passed_on() {
    use kr_protocol::envelope::ControlFrame;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 37));
    let close = fake::close_request(world.environment_id, world.session_id);
    assert!(
        connection
            .claim_route(
                &close,
                Some(world.session_id),
                connection
                    .admitted_at()
                    .await
                    .expect("the registration stands"),
                &super::forwarding::OwnClaim::none()
            )
            .is_ok(),
        "the route of the close is on record"
    );
    let unreadable = ParamsValue::new(kr_cbor::CanonicalValue::Map(
        kr_cbor::CanonicalMap::from_entries([(
            "a_member_no_level_has".to_owned(),
            kr_cbor::CanonicalValue::integer(1).expect("an integer"),
        )])
        .expect("a map"),
    ));
    script.kept(close.action_id, unreadable);
    let answered = connection
        .answer_now(ControlFrame::Mutation(Box::new(close)))
        .await
        .expect("the retry is answered");
    let error = error_of(answered.frame());
    assert_eq!(
        error.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{error}"
    );
    assert_eq!(
        script.forwarded().len(),
        0,
        "the close was not sent again to get another answer"
    );
    world.serving.abort();
}

/// A close the worker took and answered in a form this host cannot read in the worker's level is
/// not refused: the close happened, and the device is told that what became of it is unknown. The
/// close reaches the worker once, because no route of it was on record to answer the repeat first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_whose_answer_does_not_read_in_the_workers_level_is_told_as_unknown() {
    use kr_protocol::envelope::ControlFrame;

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 39));
    let mut close = fake::close_request(world.environment_id, world.session_id);
    let unreadable = ParamsValue::new(kr_cbor::CanonicalValue::Map(
        kr_cbor::CanonicalMap::from_entries([(
            "a_member_no_level_has".to_owned(),
            kr_cbor::CanonicalValue::integer(1).expect("an integer"),
        )])
        .expect("a map"),
    ));
    script.kept(close.action_id, unreadable);
    // A first presentation of an action is admitted under a window this connection holds.
    close.action_window_id = connection
        .windows
        .issue(connection.connection_id, controller.boot_epoch)
        .expect("a window")
        .action_window_id;
    let answered = connection
        .answer_now(ControlFrame::Mutation(Box::new(close)))
        .await
        .expect("the close is answered");
    let error = error_of(answered.frame());
    assert_eq!(
        error.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{error}"
    );
    assert_eq!(script.forwarded().len(), 1, "the close reached the worker");
    world.serving.abort();
}

/// KR-REQ-10.49: the receipt a worker keeps for a refused action holds no result and an error whose
/// text the device is not shown: the retry is answered with the receipt as the worker held it to
/// the device's grant, and nothing the device receives carries the worker's words.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_kept_result_is_not_shown_to_a_device() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection = super::RemoteConnection::for_test(
        controller,
        paired(controller, 34, |grant| {
            grant.actions = [ActionRight::SessionView, ActionRight::AgentPrompt]
                .into_iter()
                .collect();
        }),
    );
    let prompt = device_mutation(
        &world,
        &connection,
        Method::AgentPromptSubmit,
        51,
        ParamsValue::empty(),
    );
    assert!(
        connection
            .claim_route(
                &prompt,
                Some(world.session_id),
                connection
                    .admitted_at()
                    .await
                    .expect("the registration stands"),
                &super::forwarding::OwnClaim::none()
            )
            .is_ok(),
        "the route of the prompt is on record"
    );
    script.kept_without_a_result(
        prompt.action_id,
        Method::AgentPromptSubmit,
        kr_protocol::error::ProtocolError::new(
            kr_protocol::error::ErrorCode::InvalidArgument,
            "the agent said the prompt quoted /home/person/secret-notes",
        ),
    );
    let answered = connection
        .answer_now(ControlFrame::Mutation(Box::new(prompt)))
        .await
        .expect("the retry is answered");
    assert!(
        matches!(answered.frame(), ControlFrame::Receipt(_)),
        "{:?}",
        answered.frame()
    );
    let shown = format!("{:?}", answered.frame());
    assert!(!shown.contains("secret-notes"), "{shown}");
    assert!(!shown.contains("the agent said"), "{shown}");
    world.serving.abort();
}

/// KR-REQ-10.49: what a worker kept is passed to a device only as the daemon reads it in the shape
/// of the worker's level. An answer that does not read there is not passed on as it came, the
/// device is told the outcome of its action is unknown, and the action is not dispatched again to
/// get another. The control is the same retry answered by a worker whose answer reads: it is
/// answered, with the worker's words withheld.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_49_a_kept_answer_that_does_not_read_in_the_workers_level_is_not_passed_on() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for readable in [true, false] {
        let script = Scripted::new();
        if !readable {
            script.answers_receipts_in_no_known_form();
        }
        let world = scripted::scripted(&script).await;
        let controller = &world.controller;
        let connection = super::RemoteConnection::for_test(
            controller,
            paired(controller, 36, |grant| {
                grant.actions = [ActionRight::SessionView, ActionRight::AgentPrompt]
                    .into_iter()
                    .collect();
            }),
        );
        let prompt = device_mutation(
            &world,
            &connection,
            Method::AgentPromptSubmit,
            52,
            ParamsValue::empty(),
        );
        assert!(
            connection
                .claim_route(
                    &prompt,
                    Some(world.session_id),
                    connection
                        .admitted_at()
                        .await
                        .expect("the registration stands"),
                    &super::forwarding::OwnClaim::none()
                )
                .is_ok(),
            "the route of the prompt is on record"
        );
        script.kept_without_a_result(
            prompt.action_id,
            Method::AgentPromptSubmit,
            kr_protocol::error::ProtocolError::new(
                kr_protocol::error::ErrorCode::InvalidArgument,
                "the agent said the prompt quoted /home/person/secret-notes",
            ),
        );
        let answered = connection
            .answer_now(ControlFrame::Mutation(Box::new(prompt)))
            .await
            .expect("the retry is answered");
        if readable {
            assert!(
                matches!(answered.frame(), ControlFrame::Receipt(_)),
                "{:?}",
                answered.frame()
            );
        } else {
            let error = error_of(answered.frame());
            assert_eq!(
                error.code,
                kr_protocol::error::ErrorCode::OutcomeUnknown,
                "{error}"
            );
            assert!(!error.message.contains("secret-notes"), "{error}");
            assert_eq!(
                script.forwarded().len(),
                0,
                "the action was not dispatched again"
            );
        }
        world.serving.abort();
    }
}

/// An action a worker answers from a receipt it already held, to a device that may not read the
/// session's receipts, is not passed on, and the device is told the outcome is unknown: the worker
/// took the action, so it is not refused. The route of the action is not on record, so the answer
/// comes back with the worker's, as it does when two submissions of one action meet at the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_action_a_worker_answers_from_its_receipt_is_not_refused_to_a_device_that_may_not_read_it()
 {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection = super::RemoteConnection::for_test(
        controller,
        paired(controller, 38, |grant| {
            grant.actions = [ActionRight::AgentPrompt].into_iter().collect();
        }),
    );
    let prompt = device_mutation(
        &world,
        &connection,
        Method::AgentPromptSubmit,
        53,
        ParamsValue::empty(),
    );
    script.kept_without_a_result(
        prompt.action_id,
        Method::AgentPromptSubmit,
        kr_protocol::error::ProtocolError::new(
            kr_protocol::error::ErrorCode::InvalidArgument,
            "the agent said no",
        ),
    );
    let answered = connection
        .answer_now(ControlFrame::Mutation(Box::new(prompt)))
        .await
        .expect("the action is answered");
    let error = error_of(answered.frame());
    assert_eq!(
        error.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{error}"
    );
    assert_eq!(error.message, super::outcome_not_shown().message);
    assert_eq!(script.forwarded().len(), 1, "the worker was asked once");
    world.serving.abort();
}

/// KR-REQ-23.34: a caller that may close a session and may not read its receipts has the close
/// made, whether or not its route was already on record: section 7 lets an authorised stop go
/// ahead, and what a worker answers a retried close with is checked on its way back. The route is
/// recorded before the close is sent, and a link that fails after that leaves a route and no
/// receipt, which is not a reason to refuse a close the caller may make. A close the worker
/// already kept is made again and not shown, and the daemon settles what the worker kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_34_a_close_is_made_for_a_caller_that_may_not_read_its_receipt() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::{SessionCloseResult, SessionState};

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for kept in [false, true] {
        let script = Scripted::new();
        let world = scripted::scripted(&script).await;
        script.refuse_reads(true);
        let world = scripted::restarted(world).await;
        let controller = &world.controller;
        let connection = super::RemoteConnection::for_test(
            controller,
            paired(controller, 35, |grant| {
                grant.actions = [ActionRight::SessionClose].into_iter().collect();
            }),
        );
        let close = device_mutation(
            &world,
            &connection,
            Method::SessionClose,
            1,
            ParamsValue::from_typed(&kr_protocol::session::SessionCloseParams {
                session_id: world.session_id,
            })
            .expect("encodes"),
        );
        assert!(
            connection
                .claim_route(
                    &close,
                    Some(world.session_id),
                    connection
                        .admitted_at()
                        .await
                        .expect("the registration stands"),
                    &super::forwarding::OwnClaim::none()
                )
                .is_ok(),
            "the route of the close is on record"
        );
        let accepted = script.acceptance(world.session_id);
        if kept {
            script.kept(
                close.action_id,
                ParamsValue::from_typed(&accepted).expect("encodes"),
            );
        }
        let answered = connection
            .answer_now(ControlFrame::Mutation(Box::new(close)))
            .await
            .expect("the close is answered");
        assert_eq!(
            script.forwarded().len(),
            1,
            "the close reaches the worker once, whatever it kept, kept {kept}: {:?}",
            answered.frame()
        );
        if kept {
            // The close was made, so the caller is not refused what it is not shown.
            let error = error_of(answered.frame());
            assert_eq!(
                error.code,
                kr_protocol::error::ErrorCode::OutcomeUnknown,
                "{error}"
            );
            assert_eq!(error.message, super::outcome_not_shown().message);
            // What it kept is settled all the same.
            let (_arrived, go) = script.end_at_next_read();
            drop(go);
            let read = scripted::read(&world)
                .await
                .expect("a closing session is answered from the acceptance the worker kept");
            assert_eq!(Some(read.session), accepted.session);
            assert_eq!(
                scripted::list(&world, false).await,
                vec![(world.session_id, SessionState::Closing)]
            );
        } else {
            let ControlFrame::Response(Response {
                outcome: Outcome::Ok(value),
                ..
            }) = answered.frame()
            else {
                panic!("the close is made: {:?}", answered.frame());
            };
            let made: SessionCloseResult = value.to_typed().expect("a close answer");
            assert_eq!(made.state, SessionState::Closing);
        }
        world.serving.abort();
    }
}

/// KR-REQ-23.34: a retained answer of this daemon's own is written under the read that is its
/// authority. A mutation that names a session is decided as a read of a receipt over that session,
/// which needs `session.view`; a create, whose request names none, is decided over the session its
/// answer names; an owner confirmation's challenge is decided under the right to read challenges,
/// which is `host.manage`; and an answer about the environment is left under the decision its own
/// right gave, which goes on checking where the answer is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_34_a_retained_answer_of_the_daemons_own_is_decided_as_the_read_it_is() {
    use kr_protocol::rights::ActionRight;

    use crate::service::a_close_a_worker_never_answers as fake;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let with = |byte: u8, actions: &[ActionRight]| {
        super::RemoteConnection::for_test(
            controller,
            paired(controller, byte, |grant| {
                grant.actions = actions.iter().copied().collect();
            }),
        )
    };
    let viewer = with(61, &[ActionRight::SessionView]);
    let blind = with(62, &[ActionRight::SessionRename]);
    let owner = with(63, &[ActionRight::HostManage]);
    let nothing_to_manage = with(64, &[ActionRight::SessionView]);
    let on_the_session = |connection: &super::RemoteConnection, method: Method| {
        device_mutation(&world, connection, method, 71, ParamsValue::empty())
    };

    // A mutation that names a session: a rename, a review, a visit.
    for method in [
        Method::SessionRename,
        Method::ReviewAcknowledge,
        Method::VisitAcknowledge,
    ] {
        let read = viewer
            .read_of_retained(
                method,
                &on_the_session(&viewer, method),
                None,
                &viewer.pairing_acting(),
                kr_protocol::ids::AuthorityRevision::new(0),
            )
            .expect("a device that may view is answered")
            .expect("under the read of the receipt");
        assert_eq!(read.shown_as, method);
        let denied = blind
            .read_of_retained(
                method,
                &on_the_session(&blind, method),
                None,
                &blind.pairing_acting(),
                kr_protocol::ids::AuthorityRevision::new(0),
            )
            .expect_err("a device that may not view is not");
        assert_eq!(denied.code, kr_protocol::error::ErrorCode::PermissionDenied);
    }

    // A create names no session in its request, and the reservation it left holds the one it made.
    let mut create = on_the_session(&viewer, Method::SessionCreate);
    create.target.session_id = Nullable::null();
    assert!(
        viewer
            .read_of_retained(
                Method::SessionCreate,
                &create,
                Some(world.session_id),
                &viewer.pairing_acting(),
                kr_protocol::ids::AuthorityRevision::new(0)
            )
            .expect("answered")
            .is_some(),
        "decided over the session the create made"
    );
    assert!(
        blind
            .read_of_retained(
                Method::SessionCreate,
                &create,
                Some(world.session_id),
                &blind.pairing_acting(),
                kr_protocol::ids::AuthorityRevision::new(0)
            )
            .is_err(),
        "and refused to a device that may not view it"
    );

    // An owner confirmation's challenge: the right to read the challenges.
    for method in [
        Method::OwnerConfirmationRequest,
        Method::OwnerConfirmationComplete,
    ] {
        let mut asked = on_the_session(&owner, method);
        asked.target.session_id = Nullable::null();
        let read = owner
            .read_of_retained(
                method,
                &asked,
                None,
                &owner.pairing_acting(),
                kr_protocol::ids::AuthorityRevision::new(0),
            )
            .expect("a device that may manage the host is shown its challenge")
            .expect("under the read of the challenges");
        assert_eq!(read.shown_as, method);
        let mut refused = on_the_session(&nothing_to_manage, method);
        refused.target.session_id = Nullable::null();
        let denied = nothing_to_manage
            .read_of_retained(
                method,
                &refused,
                None,
                &nothing_to_manage.pairing_acting(),
                kr_protocol::ids::AuthorityRevision::new(0),
            )
            .expect_err("a device that no longer holds the right is not");
        assert_eq!(denied.code, kr_protocol::error::ErrorCode::PermissionDenied);

        // Whatever session the record's target names, which an owner confirmation is not
        // admitted with now but a record kept before that may carry: a device that may view
        // that session and no longer manages the host is not shown its challenge.
        let named = on_the_session(&nothing_to_manage, method);
        assert!(named.target.session_id.is_present());
        let denied = nothing_to_manage
            .read_of_retained(
                method,
                &named,
                None,
                &nothing_to_manage.pairing_acting(),
                kr_protocol::ids::AuthorityRevision::new(0),
            )
            .expect_err("the session its target names does not decide it");
        assert_eq!(denied.code, kr_protocol::error::ErrorCode::PermissionDenied);
        let named = on_the_session(&owner, method);
        let read = owner
            .read_of_retained(
                method,
                &named,
                None,
                &owner.pairing_acting(),
                kr_protocol::ids::AuthorityRevision::new(0),
            )
            .expect("a device that may manage the host is shown its challenge")
            .expect("under the read of the challenges");
        assert_eq!(read.shown_as, method);
    }

    // An answer about the environment stays under the decision its own right gave.
    let mut environment = on_the_session(&owner, Method::CatalogueAdd);
    environment.target.session_id = Nullable::null();
    assert!(
        owner
            .read_of_retained(
                Method::CatalogueAdd,
                &environment,
                None,
                &owner.pairing_acting(),
                kr_protocol::ids::AuthorityRevision::new(0)
            )
            .expect("no read is asked of it")
            .is_none()
    );
}

/// KR-REQ-23.34: an owner confirmation acts on this host and names no session at a paired door, as
/// it names none at the local one, so a request that names one is refused before it is decided
/// and cannot be kept with a target its retried answer would be decided over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_34_an_owner_confirmation_names_no_session_at_a_paired_door() {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};
    use kr_protocol::rights::ActionRight;

    use crate::service::a_close_a_worker_never_answers as fake;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let connection = super::RemoteConnection::for_test(
        controller,
        paired(controller, 66, |grant| {
            grant.actions = [ActionRight::HostManage, ActionRight::SessionView]
                .into_iter()
                .collect();
        }),
    );
    for method in [
        Method::OwnerConfirmationRequest,
        Method::OwnerConfirmationComplete,
    ] {
        let named = device_mutation(&world, &connection, method, 72, ParamsValue::empty());
        assert!(named.target.session_id.is_present());
        let answered = connection
            .answer_now(ControlFrame::Mutation(Box::new(named)))
            .await
            .expect("answered");
        let ControlFrame::Response(Response {
            outcome: Outcome::Error(error),
            ..
        }) = answered.frame()
        else {
            panic!("{method:?} with a session in its target is refused: {answered:?}");
        };
        assert_eq!(
            error.code,
            kr_protocol::error::ErrorCode::InvalidArgument,
            "{method:?}: {error}"
        );
        assert!(error.message.contains("names no session"), "{error}");
    }
}

/// KR-REQ-23.34: an `action.read` that names an action only is about the session the daemon
/// recorded the action's route to, which is the subject the read is decided over and the authority
/// its answer is written under. One that names a session is about that session, and one for an
/// action this host holds no route for is about none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_34_an_action_read_by_identifier_is_about_the_session_its_route_names() {
    use crate::service::a_close_a_worker_never_answers as fake;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 65));
    let read =
        |action_id: ActionId, session_id: Option<SessionId>| kr_protocol::envelope::Request {
            request_id: RequestId::new(5),
            method: Method::ActionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id,
            })
            .expect("encodes"),
        };
    let close = fake::close_request(world.environment_id, world.session_id);
    assert_eq!(
        connection.receipt_session(&read(close.action_id, None)),
        None,
        "an action this host holds no route for is about no session"
    );
    assert!(
        connection
            .claim_route(
                &close,
                Some(world.session_id),
                connection
                    .admitted_at()
                    .await
                    .expect("the registration stands"),
                &super::forwarding::OwnClaim::none()
            )
            .is_ok(),
        "the route of the close is on record"
    );
    assert_eq!(
        connection.receipt_session(&read(close.action_id, None)),
        Some(world.session_id),
        "the route names the session the action was performed on"
    );
    let other = SessionId::new(kr_ipc::new_uuid());
    assert_eq!(
        connection.receipt_session(&read(close.action_id, Some(other))),
        Some(other),
        "a read that names a session is about it"
    );
}

/// KR-REQ-23.34: a device that may not read a session's receipts is not answered its retry of an
/// action other than a close, and nothing reaches the worker: only a close is made for a caller
/// that may not read what it produced. The host cannot say what became of the earlier submission,
/// so the device is told the outcome is unknown and not that the action was refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_34_a_retry_of_an_action_other_than_a_close_is_not_answered_to_a_caller_that_may_not_view()
 {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection = super::RemoteConnection::for_test(
        controller,
        paired(controller, 66, |grant| {
            grant.actions = [ActionRight::AgentPrompt].into_iter().collect();
        }),
    );
    let prompt = device_mutation(
        &world,
        &connection,
        Method::AgentPromptSubmit,
        52,
        ParamsValue::empty(),
    );
    assert!(
        connection
            .claim_route(
                &prompt,
                Some(world.session_id),
                connection
                    .admitted_at()
                    .await
                    .expect("the registration stands"),
                &super::forwarding::OwnClaim::none()
            )
            .is_ok(),
        "the route of the prompt is on record"
    );
    script.kept_without_a_result(
        prompt.action_id,
        Method::AgentPromptSubmit,
        kr_protocol::error::ProtocolError::new(
            kr_protocol::error::ErrorCode::InvalidArgument,
            "the agent said the prompt quoted /home/person/secret-notes",
        ),
    );
    let answered = connection
        .answer_now(ControlFrame::Mutation(Box::new(prompt)))
        .await
        .expect("the retry is answered");
    let error = error_of(answered.frame());
    assert_eq!(
        error.code,
        kr_protocol::error::ErrorCode::OutcomeUnknown,
        "{error}"
    );
    assert_eq!(error.message, super::outcome_not_shown().message);
    assert!(!error.message.contains("secret-notes"), "{error}");
    assert_eq!(script.forwarded().len(), 0, "nothing reached the worker");
    world.serving.abort();
}

/// KR-REQ-23.34: a retried close of a session this daemon recorded the closure of is answered from
/// that record, which no worker gave and which therefore is not a worker's whole answer: it is the
/// daemon's own, and a device that may read it is shown it. It carries no description, because no
/// worker is left to describe the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_34_a_close_answered_from_the_closure_record_is_the_daemons_own() {
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::{SessionCloseResult, SessionState};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    controller
        .registry
        .lock()
        .await
        .record_closure(&scripted::closure_of(world.session_id))
        .expect("the closure is recorded");
    controller.directory.lock().await.remove(world.session_id);
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 67));

    let closed = close_for_a_device(
        &world,
        &connection,
        &fake::close_request(world.environment_id, world.session_id),
        &[ActionRight::SessionView, ActionRight::SessionClose],
    )
    .await;
    assert_eq!(closed.retained, crate::service::net::Retained::Record);
    let answer: SessionCloseResult = closed.value.to_typed().expect("a close answer");
    assert_eq!(answer.state, SessionState::Closed);
    assert!(answer.session.is_none(), "no worker is left to describe it");
    assert_eq!(script.forwarded().len(), 0, "no worker was asked");
    world.serving.abort();
}

/// A device whose pairing grant carries `session.view` and no voice right, and a voice grant of its
/// own that stands until `expires_at_ms` in UTC. Returns the device.
fn paired_with_a_voice_grant_until(
    controller: &crate::service::Controller,
    byte: u8,
    expires_at_ms: u64,
) -> crate::service::net::devices::DeviceRecord {
    use kr_protocol::rights::ActionRight;

    let device = paired(controller, byte, |grant| {
        grant.actions = [ActionRight::SessionView].into_iter().collect();
    });
    let voice_grant = kr_protocol::grant::Grant {
        grant_id: kr_protocol::ids::GrantId::new(kr_ipc::new_uuid()),
        issuer_device_id: controller.sharing().host_device_id(),
        actions: [ActionRight::VoiceUse, ActionRight::SessionView]
            .into_iter()
            .collect(),
        expiry: kr_protocol::grant::GrantExpiry::At {
            expires_at_ms: kr_protocol::scalars::TimestampMs::new(expires_at_ms),
        },
        ..device.grant.clone()
    };
    controller
        .sharing()
        .grants()
        .issue(
            &crate::grants::GrantRecord {
                grant: voice_grant,
                session_id: None,
                issued_at_ms: 1,
                activated_at_ms: Some(1),
                revoked_at_ms: None,
                revoked_by_parent: None,
            },
            || Ok(()),
        )
        .expect("a live voice grant");
    device
}

/// KR-REQ-09.09: a voice grant that ran out stays out when this host's wall clock is wound back,
/// because the lapse is decided on the reading this host's floor holds and not on the raw clock.
/// The control: the same grant is held while the clock has not reached its expiry, and the
/// method that needs it is decided with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_voice_grant_that_ran_out_does_not_come_back_when_the_wall_clock_is_wound_back() {
    use std::sync::atomic::Ordering;

    use kr_protocol::rights::ActionRight;

    let temp = kr_ipc::testing::TempHost::create();
    let (_continuous, wall, clocks) = crate::service::net::tests::manual_clocks();
    let controller = crate::service::net::tests::daemon_on(&temp, clocks).await;
    let now = wall.load(Ordering::SeqCst);
    let device = paired_with_a_voice_grant_until(&controller, 31, now + 60_000);
    let connection = super::RemoteConnection::for_test(&controller, device);
    let entry = Method::VoiceStart.entry();
    let decides_with_voice = || {
        connection
            .ask(None, entry, false)
            .map(|asked| asked.decision)
            .map(|decision| {
                decision
                    .decided
                    .permitted
                    .rights
                    .contains(&ActionRight::VoiceUse)
            })
            .map_err(|error| error.message)
    };

    assert_eq!(
        decides_with_voice(),
        Ok(true),
        "the voice grant stands until it expires"
    );

    // Past its expiry: this host's reading raises the floor, and the grant is out.
    wall.store(now + 120_000, Ordering::SeqCst);
    let refused = decides_with_voice().expect_err("a voice grant that ran out holds nothing");
    assert!(refused.contains("voice"), "{refused}");

    // Wound back to before the expiry: the floor holds the reading, so the grant stays out.
    wall.store(now + 10_000, Ordering::SeqCst);
    let refused = decides_with_voice().expect_err("a clock wound back does not lend it a life");
    assert!(refused.contains("voice"), "{refused}");
}

/// KR-REQ-09.09: while the floor an end of the voice grant was found on is not on record, the
/// method that needs it is refused as the floor's own refusal, and not as a device that holds no
/// voice grant: a daemon started in a new boot could decide the other way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_voice_grant_whose_end_is_not_on_record_is_refused_as_unrecorded() {
    use std::sync::atomic::Ordering;

    let temp = kr_ipc::testing::TempHost::create();
    let (_continuous, wall, clocks) = crate::service::net::tests::manual_clocks();
    let controller = crate::service::net::tests::daemon_on(&temp, clocks).await;
    let now = wall.load(Ordering::SeqCst);
    let device = paired_with_a_voice_grant_until(&controller, 32, now + 60_000);
    let connection = super::RemoteConnection::for_test(&controller, device);
    let entry = Method::VoiceStart.entry();
    connection
        .ask(None, entry, false)
        .map(|asked| asked.decision)
        .expect("the voice grant stands until it expires");

    // The store takes no record of an expiry, as on a full disk.
    let registry = rusqlite::Connection::open(temp.environment().registry_database())
        .expect("opens the registry");
    registry
        .execute_batch(
            "CREATE TRIGGER refuse_expiry BEFORE UPDATE ON grants
             WHEN NEW.expired_at_ms IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .expect("the fault is in place");
    wall.store(now + 120_000, Ordering::SeqCst);
    let refused = connection
        .ask(None, entry, false)
        .map(|asked| asked.decision)
        .expect_err("a lapse this host cannot record is not stated");
    assert_eq!(
        refused.message,
        crate::grants::Refusal::FloorUnrecorded.detail(),
        "{refused:?}"
    );
    registry
        .execute_batch("DROP TRIGGER refuse_expiry;")
        .expect("the fault is cleared");
}

/// KR-REQ-09.12: a device's retry that the worker answers from the receipt it kept goes back only
/// under the admission asked after that lookup, which the worker's own answer waits for. A fence
/// this host comes to owe while the lookup is under way stops the answer, and the device is told
/// the outcome of its action is unknown, as the worker took it.
///
/// The retry is stopped at the place its answer has been found and has not been given, so the
/// fence lands there and not before: the admission the retry arrived under stood when the lookup
/// began, which is what a check made before the lookup would have asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_answered_from_the_workers_receipt_is_not_answered_when_a_fence_lands_during_the_lookup()
 {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    use crate::service::a_close_a_worker_never_answers as fake;
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    script.refuse_reads(true);
    let world = scripted::restarted(world).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, closing_and_viewing(controller, 24));
    let close = fake::close_request(world.environment_id, world.session_id);
    assert!(
        connection
            .claim_route(
                &close,
                Some(world.session_id),
                connection
                    .admitted_at()
                    .await
                    .expect("the registration stands"),
                &super::forwarding::OwnClaim::none()
            )
            .is_ok(),
        "the route of the close is on record"
    );
    let accepted = script.acceptance(world.session_id);
    script.kept(
        close.action_id,
        ParamsValue::from_typed(&accepted).expect("encodes"),
    );

    let (arrived, release) = controller.pause_retained_lookup();
    let (answered, ()) = tokio::join!(
        connection.answer_now(ControlFrame::Mutation(Box::new(close))),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(30), arrived)
                .await
                .expect("the retry reaches the place it is stopped at")
                .expect("the pause is armed");
            controller.hold_fence(true);
            release.send(()).expect("the retry goes on");
        }
    );
    let answered = answered.expect("the retry is answered");
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(refused),
        ..
    }) = answered.frame()
    else {
        panic!(
            "a fence owed while the receipt was found stops the answer: {:?}",
            answered.frame()
        );
    };
    assert_eq!(refused.code, kr_protocol::error::ErrorCode::OutcomeUnknown);
    assert_eq!(refused.message, super::outcome_not_shown().message);
    world.serving.abort();
}

/// What a worker refuses a device with, and what names the host in it, reaches the device as a
/// sentence that names none of it; the code travels as the worker gave it.
///
/// The refusal is the worker's own text, which this daemon cannot make again, so it is held to the
/// rule where it is written to the device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workers_refusal_that_names_the_hosts_files_reaches_a_device_without_them() {
    use std::sync::Arc;

    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::{ErrorCode, ProtocolError};

    use crate::service::a_close_a_worker_never_answers as fake;

    let said = "the session journal is unavailable: open \
                /Users/marguerite/.local/state/kr/journal.sqlite3: permission denied";
    let world = answering_worker_refusing(
        Arc::new(|_| None),
        Arc::default(),
        reads_scopes(),
        ProtocolError::new(ErrorCode::ResourceUnavailable, said),
    )
    .await;
    fake::acknowledged(&world.controller, world.session_id);
    let (connection, kept) = viewing_connection(&world.controller, 62);

    let answer = connection
        .answer_now(ControlFrame::Request(history_page_of(world.session_id, 1)))
        .await
        .expect("an answer");
    assert!(
        connection.write_answer(connection.output(), answer).await,
        "the connection stands"
    );
    let told = error_of(&kept.frames()[0]).clone();
    assert_eq!(told.code, ErrorCode::ResourceUnavailable);
    assert!(
        told.message
            .starts_with("the session journal is unavailable;"),
        "{told:?}"
    );
    assert!(
        !told.message.contains("marguerite") && !told.message.contains('/'),
        "{told:?}"
    );
    world.serving.abort();
}

/// What the agent of a session refused a device's cancellation with is the agent's own words, and
/// the device is told the refusal's code and a sentence from it, whatever the words quote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agents_refusal_of_what_a_device_put_to_it_is_not_shown_to_the_device() {
    use std::sync::Arc;

    use kr_protocol::agent::{AgentCancelParams, AgentMutationTarget, AgentSubject};
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::rights::ActionRight;

    use crate::service::a_close_a_worker_never_answers as fake;

    let said = "account marguerite cannot run git status";
    let world = answering_worker_refusing(
        Arc::new(|_| None),
        Arc::default(),
        reads_scopes(),
        ProtocolError::new(ErrorCode::InvalidArgument, said),
    )
    .await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let connection = super::RemoteConnection::for_test(
        controller,
        paired(controller, 15, |grant| {
            grant.actions = [ActionRight::SessionView, ActionRight::AgentCancel]
                .into_iter()
                .collect();
        }),
    );
    let cancel = device_mutation(
        &world,
        &connection,
        Method::AgentTurnCancel,
        1,
        ParamsValue::from_typed(&AgentCancelParams {
            target: AgentMutationTarget {
                subject: AgentSubject {
                    session_id: world.session_id,
                    application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(
                        Uuid::from_bytes([5; 16]),
                    ),
                },
                binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
            },
            turn_id: kr_protocol::ids::AgentTurnId::new("turn-1").expect("a turn"),
        })
        .expect("encodes"),
    );
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(cancel)))
        .await
        .expect("the cancellation is answered");
    let told = error_of(answer.frame());
    assert_eq!(told.code, ErrorCode::InvalidArgument, "{told:?}");
    assert!(!told.message.contains("marguerite"), "{told:?}");
    world.serving.abort();
}

/// What this daemon says in refusing what a device put to the agent of a session is the daemon's
/// own sentence, and the device is told it as it is written; only what the agent said is replaced.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemons_own_refusal_of_what_a_device_put_to_an_agent_reaches_it_as_written() {
    use std::sync::Arc;

    use kr_protocol::agent::{AgentCancelParams, AgentMutationTarget, AgentSubject};
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_close_a_worker_never_answers as fake;

    let world = answering_worker(Arc::new(|_| None), Arc::default(), reads_scopes()).await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let connection = super::RemoteConnection::for_test(
        controller,
        paired(controller, 16, |grant| {
            grant.actions = [ActionRight::SessionView, ActionRight::AgentCancel]
                .into_iter()
                .collect();
        }),
    );
    let mut cancel = device_mutation(
        &world,
        &connection,
        Method::AgentTurnCancel,
        1,
        ParamsValue::from_typed(&AgentCancelParams {
            target: AgentMutationTarget {
                subject: AgentSubject {
                    session_id: world.session_id,
                    application_instance_id: kr_protocol::ids::ApplicationInstanceId::new(
                        Uuid::from_bytes([5; 16]),
                    ),
                },
                binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
            },
            turn_id: kr_protocol::ids::AgentTurnId::new("turn-1").expect("a turn"),
        })
        .expect("encodes"),
    );
    // A lifetime longer than any mutation may ask for is the daemon's own refusal, made before
    // the worker is asked anything.
    cancel.requested_ttl_ms =
        kr_protocol::scalars::DurationMs::new(kr_protocol::limits::MAX_MUTATION_TTL.get() + 1);
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(cancel)))
        .await
        .expect("the cancellation is answered");
    let told = error_of(answer.frame());
    assert_eq!(told.code, ErrorCode::InvalidArgument, "{told:?}");
    assert!(
        told.message.contains("a mutation lifetime is at most"),
        "{told:?}"
    );
    world.serving.abort();
}

/// What a closure left behind and could not establish, when it names the host, reaches a device as
/// the kind of thing it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_closure_left_behind_is_written_to_a_device_without_the_hosts_paths() {
    use kr_protocol::envelope::{ControlFrame, Notification};
    use kr_protocol::session::SurvivingResource;

    use crate::service::a_close_a_worker_never_answers as fake;

    let world = fake::fake_worker(None).await;
    let (connection, kept) = viewing_connection(&world.controller, 63);
    let record = kr_protocol::session::ClosureRecord {
        session_id: world.session_id,
        session_epoch: SessionEpoch::V1,
        reason: kr_protocol::session::ClosureReason::RootExit,
        root_exit_code: Nullable::null(),
        root_signal: Nullable::null(),
        terminated: Vec::new(),
        surviving: vec![SurvivingResource {
            kind: "unestablished".to_owned(),
            detail: "the control group /sys/fs/cgroup/user.slice/user-1000.slice could not be read"
                .to_owned(),
        }],
        ownership_coverage: kr_protocol::session::OwnershipCoverage::Incomplete,
        durability: kr_protocol::session::Durability::Durable,
        closed_at_ms: kr_protocol::scalars::TimestampMs::new(1),
    };
    let closed = ControlFrame::Notification(Notification {
        stream_id: kr_protocol::ids::StreamId::new("session").expect("a stream"),
        sequence: kr_protocol::ids::EventSequence::new(1),
        event_type: kr_protocol::ids::EventType::new(kr_protocol::session::SESSION_CLOSED_EVENT)
            .expect("an event type"),
        payload: ParamsValue::from_typed(&record).expect("encodes"),
    });
    assert!(
        connection.output.send(&closed).await,
        "the frame is written"
    );

    let ControlFrame::Notification(written) = kept.frames()[0].clone() else {
        panic!("a notification was written");
    };
    let written: kr_protocol::session::ClosureRecord =
        written.payload.to_typed().expect("a closure");
    assert_eq!(written.surviving[0].kind, "unestablished");
    assert!(
        !written.surviving[0].detail.contains("/sys")
            && !written.surviving[0].detail.contains("1000"),
        "{:?}",
        written.surviving
    );
    world.serving.abort();
}

/// KR-REQ-09.09: a paired device's key registration whose earlier attempt finishes after the first
/// lookup for a retained answer has found nothing is found by the second lookup, and goes back only
/// under the admission asked with it in hand. A fence this host comes to owe while that lookup is
/// under way stops the answer, and the device is told the outcome of its registration is unknown.
/// The control: the same registration, asked again once nothing is owed, is given its answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_registration_recorded_after_the_first_lookup_is_not_answered_when_a_fence_lands_during_the_second()
 {
    use kr_protocol::envelope::{ControlFrame, Outcome, Response};

    use crate::service::a_close_a_worker_never_answers as fake;

    let world = fake::fake_worker(None).await;
    let controller = &world.controller;
    let device = paired(controller, 41, |_| {});
    let connection = super::RemoteConnection::for_test(controller, device.clone());
    let rotated = kr_crypto::keys::NotificationPreviewKeyPair::generate().expect("a key");
    let registration = MutationRequest {
        request_id: RequestId::new(81),
        method: Method::DevicePreviewKeyUpdate.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget::environment(world.environment_id),
        expected: ParamsValue::empty(),
        action_window_id: connection
            .windows
            .issue(connection.connection_id, controller.boot_epoch)
            .expect("a window")
            .action_window_id,
        requested_ttl_ms: kr_protocol::scalars::DurationMs::new(30_000),
        params: ParamsValue::from_typed(&kr_protocol::sharing::DevicePreviewKeyUpdateParams {
            device_id: device.device_id,
            notification_preview: *rotated.public(),
            revision: kr_protocol::ids::DeviceKeyRevision::new(2),
        })
        .expect("encodes"),
    };
    let earlier_attempt = crate::authority::AdmittedMutation {
        connection_id: connection.connection_id,
        admitted_revision: controller.policy().authority_revision(),
        deadline: controller
            .continuous_now()
            .checked_add(std::time::Duration::from_secs(30)),
    };

    let (before, look_again) = controller.pause_before_the_second_retained_lookup();
    let (found, answer) = controller.pause_retained_lookup();
    let (answered, ()) = tokio::join!(
        connection.answer_now(ControlFrame::Mutation(Box::new(registration.clone()))),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(30), before)
                .await
                .expect("the registration reaches the place it is stopped at")
                .expect("the pause is armed");
            // An earlier attempt of the same action finishes and records its answer.
            controller
                .preview_key_update_action(&device.principal(), &registration, earlier_attempt)
                .await
                .into_answer_for_test()
                .expect("the earlier attempt registers the key");
            look_again.send(()).expect("the registration goes on");
            tokio::time::timeout(std::time::Duration::from_secs(30), found)
                .await
                .expect("the registration reaches its second lookup's answer")
                .expect("the pause is armed");
            controller.hold_fence(true);
            answer.send(()).expect("the registration goes on");
        }
    );
    let answered = answered.expect("the registration is answered");
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(refused),
        ..
    }) = answered.frame()
    else {
        panic!(
            "a fence owed while the recorded answer was found stops the answer: {:?}",
            answered.frame()
        );
    };
    assert_eq!(refused.code, kr_protocol::error::ErrorCode::OutcomeUnknown);
    assert_eq!(refused.message, super::outcome_not_shown().message);

    controller.hold_fence(false);
    let again = connection
        .answer_now(ControlFrame::Mutation(Box::new(registration)))
        .await
        .expect("the registration is answered");
    assert!(
        matches!(
            again.frame(),
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "with nothing owed the registration is given its answer: {:?}",
        again.frame()
    );
    world.serving.abort();
}

/// A place a call to the door can be stopped at, so that the world changes under it.
#[derive(Clone, Copy)]
enum Stopped {
    /// The call is not stopped: the world changes before it is served.
    Never,
    /// While it waits to open the link to the worker, which a repeat does first to ask for the
    /// receipt of its action.
    AtTheWorkersLink,
    /// While the dispatch lease for it is being taken, after the route is claimed.
    AtTheLease,
    /// While it waits for the write half of its link to the worker, after its lease is taken and
    /// its receipt lookup, if it has one, is over.
    AtTheWriter,
    /// After the door has refused it and before the refusal is worded for the device.
    BeforeTheRefusalIsWorded,
}

/// A repeat is the device's own route for the action id, with the same request. A refusal the host
/// makes of one on its own account is told as an unknown outcome, because the copy that went before
/// may have been carried out; a request the host never routed is refused as ever. This serves one
/// mutation of a device, routed beforehand when `routed` says so (to its session, or to no session
/// for an action the host owns the receipt of), and returns the refusal the device is told.
///
/// `change` alters the world: before the call is served when it is never stopped, and otherwise
/// once the call waits at the place `stopped` names.
async fn a_mutation_refused(
    method: Method,
    routed: Option<bool>,
    byte: u8,
    shape: impl FnOnce(&mut MutationRequest),
    stopped: Stopped,
    change: impl AsyncFnOnce(
        &crate::service::a_close_a_worker_never_answers::Silent,
        &super::RemoteConnection,
        &crate::service::a_read_that_meets_a_worker_on_its_way_out::Scripted,
        &MutationRequest,
    ),
) -> kr_protocol::error::ProtocolError {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection = super::RemoteConnection::for_test(
        controller,
        paired(controller, byte, |grant| {
            grant.actions = [
                ActionRight::SessionView,
                ActionRight::AgentPrompt,
                ActionRight::SessionRename,
                ActionRight::SessionClose,
            ]
            .into_iter()
            .collect();
        }),
    );
    let mut mutation = device_mutation(&world, &connection, method, 91, ParamsValue::empty());
    if method == Method::SessionRename {
        mutation.params = ParamsValue::from_typed(&kr_protocol::describe::SessionRenameParams {
            session_id: world.session_id,
            title: Nullable::some("a name".to_owned()),
        })
        .expect("encodes");
    }
    if method == Method::SessionClose {
        mutation.params = ParamsValue::from_typed(&kr_protocol::session::SessionCloseParams {
            session_id: world.session_id,
        })
        .expect("encodes");
    }
    shape(&mut mutation);
    if let Some(to_its_session) = routed {
        let session = to_its_session.then_some(world.session_id);
        assert!(
            connection
                .claim_route(
                    &mutation,
                    session,
                    connection
                        .admitted_at()
                        .await
                        .expect("the registration stands"),
                    &super::forwarding::OwnClaim::none()
                )
                .is_ok(),
            "the route of the action is on record"
        );
    }
    let pause = match stopped {
        Stopped::Never => None,
        Stopped::AtTheWorkersLink => Some(controller.before_a_proxy_is_opened.arm()),
        Stopped::AtTheLease | Stopped::AtTheWriter => Some(controller.before_the_lease.arm()),
        Stopped::BeforeTheRefusalIsWorded => Some(controller.before_a_refusal_is_worded.arm()),
    };
    let sent = mutation.clone();
    let frame = ControlFrame::Mutation(Box::new(mutation));
    let answered = match pause {
        None => {
            change(&world, &connection, &*script, &sent).await;
            connection.answer_now(frame).await
        }
        Some((arrived, go)) => {
            let (answered, ()) = tokio::join!(connection.answer_now(frame), async {
                tokio::time::timeout(std::time::Duration::from_secs(30), arrived)
                    .await
                    .expect("the call reaches the place it is stopped at")
                    .expect("the pause is armed");
                if matches!(stopped, Stopped::AtTheWriter) {
                    // The link is open, and a receipt lookup is over, so the writer is free to
                    // take. The call goes on to wait for it, and the world changes then.
                    let proxy = connection
                        .proxy
                        .lock()
                        .await
                        .clone()
                        .expect("the call opened the link");
                    let waiting = proxy.calls_at_the_writer() + 1;
                    let held = proxy.hold_the_writer().await;
                    go.send(()).expect("the call is waiting");
                    tokio::time::timeout(std::time::Duration::from_secs(60), async {
                        while proxy.calls_at_the_writer() < waiting {
                            tokio::task::yield_now().await;
                        }
                    })
                    .await
                    .expect("the call waits for the writer");
                    change(&world, &connection, &*script, &sent).await;
                    drop(held);
                } else {
                    change(&world, &connection, &*script, &sent).await;
                    go.send(()).expect("the call is waiting");
                }
            });
            answered
        }
    }
    .expect("the mutation is answered");
    let error = error_of(answered.frame()).clone();
    world.serving.abort();
    error
}

/// A device whose registration was withdrawn after it sent an action is not told the action it
/// presents again was refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_on_a_connection_whose_registration_was_withdrawn_is_told_the_outcome_is_unknown()
{
    use kr_protocol::error::ErrorCode;

    for (routed, expected) in [
        (Some(true), ErrorCode::OutcomeUnknown),
        (None, ErrorCode::PermissionDenied),
    ] {
        let error = a_mutation_refused(
            Method::AgentPromptSubmit,
            routed,
            71,
            |_| {},
            Stopped::Never,
            async |world, connection, _, _| {
                world
                    .controller
                    .admitted_write()
                    .remove(&connection.connection_id());
            },
        )
        .await;
        assert_eq!(error.code, expected, "routed {routed:?}: {error}");
    }
}

/// An action whose receipt the host owns, with no record of it yet, presented again under a window
/// this connection was never issued, is told as unknown; the same request, never routed, is refused
/// for the window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_of_an_action_the_host_owns_is_told_the_outcome_is_unknown_when_its_window_is_not_held()
 {
    use kr_protocol::error::ErrorCode;

    for (routed, expected) in [
        (Some(false), ErrorCode::OutcomeUnknown),
        (None, ErrorCode::PermissionDenied),
    ] {
        let error = a_mutation_refused(
            Method::SessionRename,
            routed,
            72,
            |mutation| {
                mutation.action_window_id =
                    kr_protocol::ids::ActionWindowId::new("elsewhere").expect("a window");
            },
            Stopped::Never,
            async |_, _, _, _| {},
        )
        .await;
        assert_eq!(error.code, expected, "routed {routed:?}: {error}");
    }
}

/// A worker's refusal of a repeat that is not read from a receipt says nothing of the copy that
/// went before: it checks the authority before it looks for the receipt. The repeat is told the
/// outcome is unknown, and the same request never routed is told the worker's word.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_the_worker_refuses_without_a_receipt_is_told_the_outcome_is_unknown() {
    use kr_protocol::error::ErrorCode;

    for (routed, expected) in [
        (Some(true), ErrorCode::OutcomeUnknown),
        (None, ErrorCode::ResourceUnavailable),
    ] {
        let error = a_mutation_refused(
            Method::AgentPromptSubmit,
            routed,
            73,
            |_| {},
            Stopped::Never,
            async |_, _, _, _| {},
        )
        .await;
        assert_eq!(error.code, expected, "routed {routed:?}: {error}");
    }
}

/// The session an action went to has closed, and the repeat arrives under the window its own
/// connection holds, so only the worker's absence refuses it. It is told the outcome is unknown,
/// and a prompt never routed is told the session is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_to_a_session_that_has_closed_is_told_the_outcome_is_unknown() {
    use kr_protocol::error::ErrorCode;

    for (routed, expected) in [
        (Some(true), ErrorCode::OutcomeUnknown),
        (None, ErrorCode::SessionClosed),
    ] {
        let error = a_mutation_refused(
            Method::AgentPromptSubmit,
            routed,
            75,
            |_| {},
            Stopped::Never,
            async |world, _, _, _| {
                world
                    .controller
                    .retire(
                        &crate::service::a_read_that_meets_a_worker_on_its_way_out::closure_of(
                            world.session_id,
                        ),
                    )
                    .await
                    .expect("the closure is recorded");
            },
        )
        .await;
        assert_eq!(error.code, expected, "routed {routed:?}: {error}");
    }
}

/// A copy of the same request that claims the action's route while this one waits for the worker's
/// link makes this one a repeat: the earlier copy may have been carried out, so a refusal of this
/// one is told as an unknown outcome. Without that copy the same refusal is the worker's word.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_claimed_the_route_while_this_one_waited_for_the_link_makes_this_one_a_repeat()
{
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for (copy_claims, expected) in [
        (true, ErrorCode::OutcomeUnknown),
        (false, ErrorCode::ResourceUnavailable),
    ] {
        let script = Scripted::new();
        let world = scripted::scripted(&script).await;
        let controller = &world.controller;
        let connection = super::RemoteConnection::for_test(
            controller,
            paired(controller, 76, |grant| {
                grant.actions = [ActionRight::SessionView, ActionRight::AgentPrompt]
                    .into_iter()
                    .collect();
            }),
        );
        let prompt = device_mutation(
            &world,
            &connection,
            Method::AgentPromptSubmit,
            92,
            ParamsValue::empty(),
        );
        let (arrived, go) = controller.before_a_proxy_is_opened.arm();
        let (answered, ()) = tokio::join!(
            connection.answer_now(ControlFrame::Mutation(Box::new(prompt.clone()))),
            async {
                arrived
                    .await
                    .expect("the request waits for the worker's link");
                if copy_claims {
                    assert!(
                        connection
                            .claim_route(
                                &prompt,
                                Some(world.session_id),
                                connection
                                    .admitted_at()
                                    .await
                                    .expect("the registration stands"),
                                &super::forwarding::OwnClaim::none()
                            )
                            .is_ok(),
                        "the other copy claims the route"
                    );
                }
                go.send(()).expect("the request is waiting");
            }
        );
        let answered = answered.expect("the request is answered");
        let error = error_of(answered.frame());
        assert_eq!(
            error.code, expected,
            "a copy claimed: {copy_claims}: {error}"
        );
        world.serving.abort();
    }
}

/// The connection's registration is withdrawn while a repeat waits for the worker's link, which it
/// opens to ask for the receipt of its action. The check the connection's own turn makes last
/// refuses it, and the device is told the outcome is unknown, not that the action was refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_whose_registration_is_withdrawn_while_it_waits_for_the_worker_is_told_the_outcome_is_unknown()
 {
    use kr_protocol::error::ErrorCode;

    let error = a_mutation_refused(
        Method::AgentPromptSubmit,
        Some(true),
        77,
        |_| {},
        Stopped::AtTheWorkersLink,
        async |world, connection, _, _| {
            world
                .controller
                .admitted_write()
                .remove(&connection.connection_id());
        },
    )
    .await;
    assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{error}");
}

/// A fence this host owes stops the forward of a mutation to its worker where the dispatch lease
/// is taken. For a repeat that refusal says nothing of the copy that went before, so it is told as
/// an unknown outcome; the same request never routed is refused for the fence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_whose_lease_is_refused_is_told_the_outcome_is_unknown() {
    use kr_protocol::error::ErrorCode;

    for (routed, expected) in [
        (Some(true), ErrorCode::OutcomeUnknown),
        (None, ErrorCode::PermissionDenied),
    ] {
        let error = a_mutation_refused(
            Method::AgentPromptSubmit,
            routed,
            78,
            |_| {},
            Stopped::AtTheLease,
            async |world, _, _, _| world.controller.hold_fence(true),
        )
        .await;
        assert_eq!(error.code, expected, "routed {routed:?}: {error}");
    }
}

/// A close whose session is still open in the registry and whose worker cannot be reached has no
/// closure record to answer it from, and the link its repeat opens for itself fails. The repeat is
/// told the outcome is unknown, not the error of a link; the same close never routed is told it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_close_whose_worker_cannot_be_reached_is_told_the_outcome_is_unknown() {
    use kr_protocol::error::ErrorCode;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out as scripted;

    for (routed, expected) in [
        (Some(true), ErrorCode::OutcomeUnknown),
        (None, ErrorCode::ResourceUnavailable),
    ] {
        let error = a_mutation_refused(
            Method::SessionClose,
            routed,
            79,
            |_| {},
            Stopped::Never,
            async |world, _, script, _| {
                // The worker goes while a read waits on it, and its endpoint is gone for the
                // close that follows.
                let (_arrived, go) = script.end_at_next_read();
                drop(go);
                scripted::read(world)
                    .await
                    .expect_err("the worker goes while the read waits on it");
            },
        )
        .await;
        assert_eq!(error.code, expected, "routed {routed:?}: {error}");
    }
}

/// A copy of a request claims the action's route after this one arrived and before the door words
/// its refusal of it. The route is read when the refusal is worded, so the device is told the
/// outcome is unknown: the copy may be carried out. Without that copy the same refusal, of a
/// request the host never routed, is its word.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_refused_after_a_copy_of_it_claimed_the_route_is_told_the_outcome_is_unknown() {
    use kr_protocol::error::ErrorCode;

    for (copy_claims, expected) in [
        (true, ErrorCode::OutcomeUnknown),
        (false, ErrorCode::PermissionDenied),
    ] {
        let error = a_mutation_refused(
            Method::AgentPromptSubmit,
            None,
            80,
            |mutation| {
                mutation.action_window_id =
                    kr_protocol::ids::ActionWindowId::new("elsewhere").expect("a window");
            },
            Stopped::BeforeTheRefusalIsWorded,
            async |world, connection, _, sent| {
                if copy_claims {
                    assert!(
                        connection
                            .claim_route(
                                sent,
                                Some(world.session_id),
                                connection
                                    .admitted_at()
                                    .await
                                    .expect("the registration stands"),
                                &super::forwarding::OwnClaim::none()
                            )
                            .is_ok(),
                        "the other copy claims the route"
                    );
                }
            },
        )
        .await;
        assert_eq!(
            error.code, expected,
            "a copy claimed: {copy_claims}: {error}"
        );
    }
}

/// A copy of a request is still before its own claim of the action's route, waiting for the
/// worker's link, when another copy of it is refused on a connection that was not issued its window.
/// There is no route to read yet, but the copy that has not claimed is going to carry the action
/// out, so the refusal is told as an unknown outcome and not as a refusal of the action. With no
/// such copy the same request is refused for the window, as it always was. Once both calls have
/// ended the set of calls that have not claimed holds nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_refused_while_a_copy_of_it_is_before_its_claim_is_told_the_outcome_is_unknown() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for (copy_before_its_claim, expected) in [
        (true, ErrorCode::OutcomeUnknown),
        (false, ErrorCode::PermissionDenied),
    ] {
        let script = Scripted::new();
        let world = scripted::scripted(&script).await;
        let controller = &world.controller;
        let record = paired(controller, 83, |grant| {
            grant.actions = [ActionRight::SessionView, ActionRight::AgentPrompt]
                .into_iter()
                .collect();
        });
        // The window is issued to the first connection, so the second is refused for it. Both
        // connections are the one device's.
        let first = super::RemoteConnection::for_test(controller, record.clone());
        let second = super::RemoteConnection::for_test(controller, record);
        let prompt = device_mutation(
            &world,
            &first,
            Method::AgentPromptSubmit,
            94,
            ParamsValue::empty(),
        );
        let refused = if copy_before_its_claim {
            // The first copy waits for the worker's link, which it opens before it claims the route.
            let (arrived, go) = controller.before_a_proxy_is_opened.arm();
            let (first_answered, refused) = tokio::join!(
                first.answer_now(ControlFrame::Mutation(Box::new(prompt.clone()))),
                async {
                    arrived
                        .await
                        .expect("the first copy waits for the worker's link");
                    assert_eq!(
                        controller.arrivals().entered(),
                        1,
                        "the first copy is among the calls that have not claimed"
                    );
                    assert!(
                        controller
                            .devices()
                            .action_route(&second.device.principal(), prompt.action_id)
                            .expect("the routes are readable")
                            .is_none(),
                        "the first copy has left no route"
                    );
                    let refused = second
                        .answer_now(ControlFrame::Mutation(Box::new(prompt.clone())))
                        .await
                        .expect("the second copy is answered");
                    go.send(()).expect("the first copy is waiting");
                    refused
                }
            );
            first_answered.expect("the first copy is answered");
            refused
        } else {
            second
                .answer_now(ControlFrame::Mutation(Box::new(prompt.clone())))
                .await
                .expect("the request is answered")
        };
        let error = error_of(refused.frame());
        assert_eq!(
            error.code, expected,
            "a copy before its claim: {copy_before_its_claim}: {error}"
        );
        assert_eq!(
            controller.arrivals().entered(),
            0,
            "no call is left among those that have not claimed"
        );
        world.serving.abort();
    }
}

/// A call is among those that have not claimed the route of their action until it has the route:
/// held at the dispatch lease, which it takes after its claim, it is no longer among them, whether
/// it wrote the route or found the one a copy of it wrote while it waited for the worker's link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_leaves_those_that_have_not_claimed_once_it_has_its_route() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for copy_claimed_first in [false, true] {
        let script = Scripted::new();
        let world = scripted::scripted(&script).await;
        let controller = &world.controller;
        let connection = super::RemoteConnection::for_test(
            controller,
            paired(controller, 84, |grant| {
                grant.actions = [ActionRight::SessionView, ActionRight::AgentPrompt]
                    .into_iter()
                    .collect();
            }),
        );
        let prompt = device_mutation(
            &world,
            &connection,
            Method::AgentPromptSubmit,
            95,
            ParamsValue::empty(),
        );
        let (waiting, release) = controller.before_a_proxy_is_opened.arm();
        let (arrived, go) = controller.before_the_lease.arm();
        let (answered, ()) = tokio::join!(
            connection.answer_now(ControlFrame::Mutation(Box::new(prompt.clone()))),
            async {
                waiting.await.expect("the call waits for the worker's link");
                assert_eq!(
                    controller.arrivals().entered(),
                    1,
                    "the call is among those that have not claimed"
                );
                if copy_claimed_first {
                    assert!(
                        connection
                            .claim_route(
                                &prompt,
                                Some(world.session_id),
                                connection
                                    .admitted_at()
                                    .await
                                    .expect("the registration stands"),
                                &super::forwarding::OwnClaim::none()
                            )
                            .is_ok(),
                        "a copy claims the route"
                    );
                }
                release.send(()).expect("the call is waiting");
                arrived.await.expect("the call waits for its lease");
                assert_eq!(
                    controller.arrivals().entered(),
                    0,
                    "a copy claimed first: {copy_claimed_first}: the call has the route, and is no \
                     longer among those that have not claimed"
                );
                go.send(()).expect("the call is waiting");
            }
        );
        answered.expect("the call is answered");
        world.serving.abort();
    }
}

/// A close whose route cannot be recorded goes on, because a stop is let through when storage
/// fails, and its work outlives the call that asked for it. A copy of the close that arrives while
/// that work runs and is refused on this host's own account is told the outcome is unknown, as it
/// is for a close with a route: the close is being carried out, and the host cannot say it was
/// not. When the work has ended the close is no longer among the calls that have not claimed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_whose_route_cannot_be_recorded_is_among_the_calls_until_its_work_ends() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::SessionCloseParams;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let record = paired(controller, 87, |grant| {
        grant.actions = [ActionRight::SessionView, ActionRight::SessionClose]
            .into_iter()
            .collect();
    });
    // The window is issued to the first connection, so the second is refused for it. Both
    // connections are the one device's.
    let first = super::RemoteConnection::for_test(controller, record.clone());
    let second = super::RemoteConnection::for_test(controller, record);
    let close = device_mutation(
        &world,
        &first,
        Method::SessionClose,
        98,
        ParamsValue::from_typed(&SessionCloseParams {
            session_id: world.session_id,
        })
        .expect("encodes"),
    );
    rusqlite::Connection::open(controller.paths.registry_database())
        .expect("the registry opens beside the daemon's own handle")
        .execute_batch(
            "CREATE TRIGGER the_route_is_not_kept BEFORE INSERT ON network_actions
             BEGIN SELECT RAISE(ABORT, 'the registry keeps no route'); END;",
        )
        .expect("the registry is made to refuse the write that records a route");

    let (arrived, go) = script.hold_the_next_close();
    let mut asking = Box::pin(first.answer_now(ControlFrame::Mutation(Box::new(close.clone()))));
    tokio::select! {
        arrived = arrived => arrived.expect("the worker holds the close"),
        answered = &mut asking => panic!("the close was answered before the worker took it: {answered:?}"),
    }
    assert!(
        controller
            .devices()
            .action_route(&second.device.principal(), close.action_id)
            .expect("the routes are readable")
            .is_none(),
        "the close went on without a route"
    );
    // The device's connection goes away with the close in the worker's hands.
    drop(asking);

    let refused = second
        .answer_now(ControlFrame::Mutation(Box::new(close.clone())))
        .await
        .expect("the copy is answered");
    let error = error_of(refused.frame());
    assert_eq!(
        error.code,
        ErrorCode::OutcomeUnknown,
        "a copy of a close that is being carried out: {error}"
    );

    go.send(()).expect("the worker goes on");
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while controller.arrivals().entered() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the close leaves the calls that have not claimed when its work has ended");
    assert_eq!(script.closes_taken(), 1, "the worker took the close once");
    world.serving.abort();
}

/// A close whose route cannot be recorded goes on, and its work ends. A copy of it that arrives
/// after that, while the route still cannot be recorded, and is refused on this host's own account,
/// is told the outcome is unknown: the session is closed, and the host cannot say the close was not
/// carried out. Without a route or an entry for it, the copy was refused as a request the host had
/// never seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_of_a_close_with_no_route_that_arrives_after_its_work_has_ended_is_told_the_outcome_is_unknown()
 {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::SessionCloseParams;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let record = paired(controller, 88, |grant| {
        grant.actions = [ActionRight::SessionView, ActionRight::SessionClose]
            .into_iter()
            .collect();
    });
    // The window is issued to the first connection, so the second is refused for it. Both
    // connections are the one device's.
    let first = super::RemoteConnection::for_test(controller, record.clone());
    let second = super::RemoteConnection::for_test(controller, record);
    let close = device_mutation(
        &world,
        &first,
        Method::SessionClose,
        99,
        ParamsValue::from_typed(&SessionCloseParams {
            session_id: world.session_id,
        })
        .expect("encodes"),
    );
    rusqlite::Connection::open(controller.paths.registry_database())
        .expect("the registry opens beside the daemon's own handle")
        .execute_batch(
            "CREATE TRIGGER the_route_is_not_kept BEFORE INSERT ON network_actions
             BEGIN SELECT RAISE(ABORT, 'the registry keeps no route'); END;",
        )
        .expect("the registry is made to refuse the write that records a route");

    let (arrived, go) = script.hold_the_next_close();
    let mut asking = Box::pin(first.answer_now(ControlFrame::Mutation(Box::new(close.clone()))));
    tokio::select! {
        arrived = arrived => arrived.expect("the worker holds the close"),
        answered = &mut asking => panic!("the close was answered before the worker took it: {answered:?}"),
    }
    drop(asking);
    go.send(()).expect("the worker goes on");
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while controller.arrivals().entered() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the close leaves the calls that have not claimed when its work has ended");
    assert_eq!(script.closes_taken(), 1, "the worker took the close once");
    assert!(
        controller
            .devices()
            .action_route(&second.device.principal(), close.action_id)
            .expect("the routes are readable")
            .is_none(),
        "the close went on without a route, and still has none"
    );

    let refused = second
        .answer_now(ControlFrame::Mutation(Box::new(close.clone())))
        .await
        .expect("the copy is answered");
    let error = error_of(refused.frame());
    assert_eq!(
        error.code,
        ErrorCode::OutcomeUnknown,
        "a copy of a close that was carried out with no route: {error}"
    );
    world.serving.abort();
}

/// A close whose route cannot be recorded goes on. Once storage records routes again, another
/// request claims the identifier. An exact copy of the close that arrives after that, while the
/// close runs or after it ended, is told the outcome is unknown, and not that the identifier was
/// used with a different request: the close was carried out, or is being, and the identifier was
/// taken after it began.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_conflicting_route_does_not_hide_a_close_that_went_on_without_a_route() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::SessionCloseParams;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for while_it_runs in [true, false] {
        let script = Scripted::new();
        let world = scripted::scripted(&script).await;
        let controller = &world.controller;
        let record = paired(controller, 91, |grant| {
            grant.actions = [ActionRight::SessionView, ActionRight::SessionClose]
                .into_iter()
                .collect();
        });
        let first = super::RemoteConnection::for_test(controller, record.clone());
        let second = super::RemoteConnection::for_test(controller, record);
        let close = device_mutation(
            &world,
            &first,
            Method::SessionClose,
            103,
            ParamsValue::from_typed(&SessionCloseParams {
                session_id: world.session_id,
            })
            .expect("encodes"),
        );
        let registry = rusqlite::Connection::open(controller.paths.registry_database())
            .expect("the registry opens beside the daemon's own handle");
        registry
            .execute_batch(
                "CREATE TRIGGER the_route_is_not_kept BEFORE INSERT ON network_actions
                 BEGIN SELECT RAISE(ABORT, 'the registry keeps no route'); END;",
            )
            .expect("the registry is made to refuse the write that records a route");

        let (arrived, go) = script.hold_the_next_close();
        let mut asking =
            Box::pin(first.answer_now(ControlFrame::Mutation(Box::new(close.clone()))));
        tokio::select! {
            arrived = arrived => arrived.expect("the worker holds the close"),
            answered = &mut asking => panic!("the close was answered before the worker took it: {answered:?}"),
        }
        drop(asking);
        let mut held = Some(go);
        if !while_it_runs {
            held.take()
                .expect("the close is held")
                .send(())
                .expect("the worker goes on");
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while controller.arrivals().entered() != 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the close leaves the calls that have not claimed when its work has ended");
            assert_eq!(script.closes_taken(), 1, "the worker took the close once");
        }

        // Storage records routes again, and another request takes the identifier.
        registry
            .execute_batch("DROP TRIGGER the_route_is_not_kept;")
            .expect("the registry records routes again");
        let mut other = close.clone();
        other.params = ParamsValue::from_typed(&kr_protocol::describe::SessionRenameParams {
            session_id: world.session_id,
            title: Nullable::some("a name".to_owned()),
        })
        .expect("encodes");
        assert!(
            first
                .claim_route(
                    &other,
                    Some(world.session_id),
                    first.admitted_at().await.expect("the registration stands"),
                    &super::forwarding::OwnClaim::none()
                )
                .is_ok(),
            "another request holds the route of the identifier"
        );

        let copy = second
            .answer_now(ControlFrame::Mutation(Box::new(close.clone())))
            .await
            .expect("the copy is answered");
        assert_eq!(
            error_of(copy.frame()).code,
            ErrorCode::OutcomeUnknown,
            "the close was carried out before the identifier was taken (while it runs: \
             {while_it_runs})"
        );
        if let Some(go) = held {
            go.send(()).expect("the worker goes on");
        }
        world.serving.abort();
    }
}

/// A close whose route cannot be recorded goes on, and its work does nothing: the deadline it was
/// admitted under passes before the work looks at it, so nothing reaches the worker. A copy of it
/// that arrives after the work has ended, while the route still cannot be recorded, and is refused
/// on this host's own account, is refused as ever. The host has no close to say may have been
/// carried out, so the copy is not told the outcome is unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_of_a_close_that_did_nothing_is_refused_as_ever() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::SessionCloseParams;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let (continuous, _wall, clocks) = crate::service::net::tests::manual_clocks();
    let script = Scripted::new();
    let world = scripted::scripted_on(&script, Some(clocks)).await;
    let controller = &world.controller;
    let record = paired(controller, 89, |grant| {
        grant.actions = [ActionRight::SessionView, ActionRight::SessionClose]
            .into_iter()
            .collect();
    });
    // The window is issued to the first connection, so the second is refused for it. Both
    // connections are the one device's.
    let first = super::RemoteConnection::for_test(controller, record.clone());
    let second = super::RemoteConnection::for_test(controller, record);
    let close = device_mutation(
        &world,
        &first,
        Method::SessionClose,
        100,
        ParamsValue::from_typed(&SessionCloseParams {
            session_id: world.session_id,
        })
        .expect("encodes"),
    );
    rusqlite::Connection::open(controller.paths.registry_database())
        .expect("the registry opens beside the daemon's own handle")
        .execute_batch(
            "CREATE TRIGGER the_route_is_not_kept BEFORE INSERT ON network_actions
             BEGIN SELECT RAISE(ABORT, 'the registry keeps no route'); END;",
        )
        .expect("the registry is made to refuse the write that records a route");

    // The close is admitted, and its deadline passes before its work looks at it.
    let (arrived, go) = controller.before_the_effect.arm();
    let (told, ()) = tokio::join!(
        first.answer_now(ControlFrame::Mutation(Box::new(close.clone()))),
        async {
            arrived.await.expect("the close waits before its effect");
            continuous.advance(std::time::Duration::from_secs(3_600));
            go.send(()).expect("the close is waiting");
        }
    );
    let told = told.expect("the close is answered");
    assert_ne!(
        error_of(told.frame()).code,
        ErrorCode::OutcomeUnknown,
        "a close that did nothing is refused for what it is"
    );
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while controller.arrivals().entered() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the close leaves the calls that have not claimed when its work has ended");
    assert_eq!(
        script.closes_taken(),
        0,
        "the worker was asked for no close"
    );
    assert!(
        controller
            .devices()
            .action_route(&second.device.principal(), close.action_id)
            .expect("the routes are readable")
            .is_none(),
        "the close has no route"
    );

    let copy = second
        .answer_now(ControlFrame::Mutation(Box::new(close.clone())))
        .await
        .expect("the copy is answered");
    let error = error_of(copy.frame());
    assert!(
        super::is_definite(error),
        "a copy of a close that did nothing is refused as ever: {error}"
    );
    world.serving.abort();
}

/// A close whose route cannot be recorded goes on and opens its link to the worker, but the
/// authority feed raises its refusal on remote grants before the close writes: the check of its
/// standing stops the frame, the worker has none of it, and the close did nothing. A copy of it
/// that arrives after the work has ended, and is refused on this host's own account, is refused as
/// ever. The host has no close to say may have been carried out, so the copy is not told the
/// outcome is unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_of_a_close_stopped_before_its_frame_was_sent_is_refused_as_ever() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::SessionCloseParams;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let record = paired(controller, 94, |grant| {
        grant.actions = [ActionRight::SessionView, ActionRight::SessionClose]
            .into_iter()
            .collect();
    });
    let first = super::RemoteConnection::for_test(controller, record.clone());
    let second = super::RemoteConnection::for_test(controller, record);
    let close = device_mutation(
        &world,
        &first,
        Method::SessionClose,
        106,
        ParamsValue::from_typed(&SessionCloseParams {
            session_id: world.session_id,
        })
        .expect("encodes"),
    );
    rusqlite::Connection::open(controller.paths.registry_database())
        .expect("the registry opens beside the daemon's own handle")
        .execute_batch(
            "CREATE TRIGGER the_route_is_not_kept BEFORE INSERT ON network_actions
             BEGIN SELECT RAISE(ABORT, 'the registry keeps no route'); END;",
        )
        .expect("the registry is made to refuse the write that records a route");

    // The close is admitted, and the refusal rises while it waits for its link to the worker.
    let (arrived, go) = controller.before_a_proxy_is_opened.arm();
    let (told, ()) = tokio::join!(
        first.answer_now(ControlFrame::Mutation(Box::new(close.clone()))),
        async {
            arrived.await.expect("the close reaches the worker's door");
            controller.raise_the_unverified_withdrawal_refusal().await;
            go.send(()).expect("the close is waiting");
        }
    );
    told.expect("the close is answered");
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while controller.arrivals().entered() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the close leaves the calls that have not claimed when its work has ended");
    assert_eq!(
        script.closes_taken(),
        0,
        "the worker was asked for no close"
    );
    assert!(
        controller
            .devices()
            .action_route(&second.device.principal(), close.action_id)
            .expect("the routes are readable")
            .is_none(),
        "the close has no route"
    );

    let copy = second
        .answer_now(ControlFrame::Mutation(Box::new(close.clone())))
        .await
        .expect("the copy is answered");
    let error = error_of(copy.frame());
    assert!(
        super::is_definite(error),
        "a copy of a close stopped before it was sent is refused as ever: {error}"
    );
    world.serving.abort();
}

/// KR-REQ-09.09: the route of an action that holds another request makes the identifier a spent
/// one for this request, so a refusal of it keeps its code however many copies of it are queued: no
/// copy can have been carried out under an identifier the route holds for another. The queued copy
/// makes the refusal of a request that has no route a repeat's, and does not make this one's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reused_identifier_is_refused_as_one_though_a_copy_of_the_request_is_queued() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::SessionCloseParams;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection = super::RemoteConnection::for_test(
        controller,
        paired(controller, 90, |grant| {
            grant.actions = [ActionRight::SessionView, ActionRight::AgentPrompt]
                .into_iter()
                .collect();
        }),
    );
    let held = device_mutation(
        &world,
        &connection,
        Method::AgentPromptSubmit,
        101,
        ParamsValue::empty(),
    );
    assert!(
        connection
            .claim_route(
                &held,
                Some(world.session_id),
                connection
                    .admitted_at()
                    .await
                    .expect("the registration stands"),
                &super::forwarding::OwnClaim::none()
            )
            .is_ok(),
        "the route holds the first request"
    );
    // The same identifier carrying another request, of which a copy is queued behind it.
    let mut reused = held.clone();
    reused.request_id = RequestId::new(102);
    reused.params = ParamsValue::from_typed(&SessionCloseParams {
        session_id: world.session_id,
    })
    .expect("encodes");
    let queued = controller.arrivals().arrive(
        crate::service::net::arrivals::request_of(&connection.device.principal(), &reused)
            .expect("a request"),
    );

    let refused = connection
        .answer_now(ControlFrame::Mutation(Box::new(reused.clone())))
        .await
        .expect("the request is answered");
    assert_eq!(
        error_of(refused.frame()).code,
        ErrorCode::IdConflict,
        "no copy of this request can have been carried out under the identifier"
    );
    drop(queued);
    world.serving.abort();
}

/// KR-REQ-09.09: a reused identifier is read from the route record, and goes back only under the
/// check every answer read from a record goes under, asked with it in hand: a device whose host
/// owes a fence is told the refusal of that check, which says nothing of the record, and not the
/// conflict. The record is found when a
/// retained answer is looked up (the route names a session, or none) and, where a copy of the
/// request claims the route after that lookup found none, when the claim is made. The control: with
/// no fence owed the device is told the conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reused_identifier_found_in_the_route_record_is_not_shown_while_a_fence_is_owed() {
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::session::SessionCloseParams;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for (routed_to_a_session, claimed_meanwhile) in [(true, false), (false, false), (true, true)] {
        for owed in [false, true] {
            let script = Scripted::new();
            let world = scripted::scripted(&script).await;
            let controller = &world.controller;
            let connection = super::RemoteConnection::for_test(
                controller,
                paired_with_every_right(controller, 93),
            );
            let held = device_mutation(
                &world,
                &connection,
                Method::AgentPromptSubmit,
                107,
                ParamsValue::empty(),
            );
            let claim_the_held_route = || async {
                connection
                    .claim_route(
                        &held,
                        routed_to_a_session.then_some(world.session_id),
                        connection
                            .admitted_at()
                            .await
                            .expect("the registration stands"),
                        &super::forwarding::OwnClaim::none(),
                    )
                    .is_ok()
            };
            let mut reused = held.clone();
            reused.request_id = RequestId::new(108);
            reused.params = ParamsValue::from_typed(&SessionCloseParams {
                session_id: world.session_id,
            })
            .expect("encodes");

            let told = if claimed_meanwhile {
                // The request finds no route, and is stopped before its effect; a copy claims the
                // route under the same identifier meanwhile.
                let (arrived, go) = controller.before_the_effect.arm();
                let (told, ()) = tokio::join!(
                    connection.answer_now(ControlFrame::Mutation(Box::new(reused))),
                    async {
                        tokio::time::timeout(std::time::Duration::from_secs(30), arrived)
                            .await
                            .expect("the request reaches the place it is stopped at")
                            .expect("the pause is armed");
                        assert!(
                            claim_the_held_route().await,
                            "a copy claims the route of the identifier"
                        );
                        controller.hold_fence(owed);
                        go.send(()).expect("the request goes on");
                    }
                );
                told
            } else {
                assert!(
                    claim_the_held_route().await,
                    "the route holds the first request"
                );
                controller.hold_fence(owed);
                connection
                    .answer_now(ControlFrame::Mutation(Box::new(reused)))
                    .await
            }
            .expect("the request is answered");
            let error = error_of(told.frame());
            // The request has no effect of its own, so the device is told the refusal of the check
            // that failed, which is the fence's, and not an unknown outcome.
            let expected = if owed {
                ErrorCode::PermissionDenied
            } else {
                ErrorCode::IdConflict
            };
            assert_eq!(
                error.code, expected,
                "a route to a session: {routed_to_a_session}, claimed meanwhile: \
                 {claimed_meanwhile}, a fence owed: {owed}: {error:?}"
            );
            controller.hold_fence(false);
            world.serving.abort();
        }
    }
}

/// KR-REQ-09.09: a voice delegation under an identifier whose route holds another request and
/// names a session is refused as one that nothing is carried out under, however many copies of it
/// are queued: a voice challenge gives back only a route that names no session, so this route is
/// not given back for it. Where the route names none it may be a challenge's, which is given back,
/// and a copy of the delegation can then be carried out: the queued copy makes the refusal a
/// repeat's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voice_delegation_under_an_identifier_a_session_holds_is_refused_though_a_copy_is_queued()
{
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::session::SessionCloseParams;

    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

    for held_by_a_session in [true, false] {
        let script = Scripted::new();
        let world = scripted::scripted(&script).await;
        let controller = &world.controller;
        let connection =
            super::RemoteConnection::for_test(controller, paired_with_every_right(controller, 92));
        let held = device_mutation(
            &world,
            &connection,
            Method::AgentPromptSubmit,
            104,
            ParamsValue::empty(),
        );
        assert!(
            connection
                .claim_route(
                    &held,
                    held_by_a_session.then_some(world.session_id),
                    connection
                        .admitted_at()
                        .await
                        .expect("the registration stands"),
                    &super::forwarding::OwnClaim::none()
                )
                .is_ok(),
            "the route holds the first request"
        );
        // The same identifier carrying a voice delegation, of which a copy is queued behind it.
        let mut delegation = held.clone();
        delegation.request_id = RequestId::new(105);
        delegation.method = Method::VoiceDelegate.into();
        delegation.params = ParamsValue::from_typed(&SessionCloseParams {
            session_id: world.session_id,
        })
        .expect("encodes");
        let queued = controller.arrivals().arrive(
            crate::service::net::arrivals::request_of(&connection.device.principal(), &delegation)
                .expect("a request"),
        );

        let refused = connection
            .answer_now(ControlFrame::Mutation(Box::new(delegation.clone())))
            .await
            .expect("the delegation is answered");
        let error = error_of(refused.frame());
        if held_by_a_session {
            assert!(
                super::is_definite(error),
                "a route that names a session is not given back for a delegation: {error}"
            );
        } else {
            assert_eq!(
                error.code,
                ErrorCode::OutcomeUnknown,
                "a route that names no session may be given back for a delegation: {error}"
            );
        }
        drop(queued);
        world.serving.abort();
    }
}

/// The authority feed raises a refusal on remote grants while a mutation, which has its lease,
/// waits for the write half of its link to the worker. For a repeat that refusal says nothing of
/// the copy that went before, so it is told as an unknown outcome; the same request never routed is
/// refused for the feed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_the_feed_refuses_before_it_is_sent_is_told_the_outcome_is_unknown() {
    use kr_protocol::error::ErrorCode;

    for (routed, expected) in [
        (Some(true), ErrorCode::OutcomeUnknown),
        (None, ErrorCode::PermissionDenied),
    ] {
        let error = a_mutation_refused(
            Method::AgentPromptSubmit,
            routed,
            81,
            |_| {},
            Stopped::AtTheWriter,
            async |world, _, _, _| {
                world
                    .controller
                    .raise_the_unverified_withdrawal_refusal()
                    .await;
            },
        )
        .await;
        assert_eq!(error.code, expected, "routed {routed:?}: {error}");
    }
}

/// A detach ends the attachment's input streams when it took effect or may have: an answer that is
/// an error counts, because the worker removes the attachment before a step that can fail, except
/// a refusal that comes before it acts, and so does a call whose outcome is unknown. A call this
/// host refused before it was sent did nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_detach_is_taken_to_have_acted_unless_it_was_refused_before_it_could() {
    use super::forwarding::a_detach_may_have_acted;
    use crate::error::ControllerError;
    use crate::service::net::proxy::Forwarded;
    use kr_protocol::envelope::{Outcome, Response};
    use kr_protocol::error::{ErrorCode, ProtocolError};

    let answered = |outcome: Outcome| {
        Ok(Ok(Forwarded {
            response: Response {
                request_id: RequestId::new(1),
                outcome,
            },
            retained: false,
            link_fenced: false,
        }))
    };
    let error = |code: ErrorCode| answered(Outcome::Error(ProtocolError::new(code, "the step")));

    assert!(
        a_detach_may_have_acted(&answered(Outcome::Ok(
            ParamsValue::from_typed(&()).unwrap()
        ))),
        "an answer that says the detach was made"
    );
    assert!(
        a_detach_may_have_acted(&error(ErrorCode::ResourceUnavailable)),
        "a refused resize after the attachment was removed counts"
    );
    assert!(
        a_detach_may_have_acted(&error(ErrorCode::OutcomeUnknown)),
        "an answer that says the outcome is unknown counts"
    );
    assert!(
        !a_detach_may_have_acted(&error(ErrorCode::PermissionDenied)),
        "a refusal before the worker acts does not"
    );
    assert!(
        a_detach_may_have_acted(&error(ErrorCode::InvalidArgument)),
        "the size's own validation after the removal gives this code, so it counts"
    );
    assert!(
        !a_detach_may_have_acted(&error(ErrorCode::AmbiguousAttachment)),
        "nor does an attachment the link does not hold"
    );
    assert!(
        !a_detach_may_have_acted(&error(ErrorCode::DraftConflict)),
        "nor does a precondition that no longer holds"
    );
    assert!(
        !a_detach_may_have_acted(&error(ErrorCode::StorageUnavailable)),
        "nor does a journal that refuses the intent before the worker dispatches it"
    );
    assert!(
        !a_detach_may_have_acted(&Ok(Err(ControllerError::PermissionDenied {
            detail: "refused before it was sent".to_owned(),
        }))),
        "a call this host refused before the send did nothing"
    );
    assert!(
        !a_detach_may_have_acted(&Ok(Err(ControllerError::InvalidArgument(
            "refused before it was sent".to_owned()
        )))),
        "nor did one it found malformed"
    );
    assert!(
        a_detach_may_have_acted(&Ok(Err(ControllerError::NotConfigured(
            "the link failed".to_owned()
        )))),
        "a call that failed after the send leaves the outcome unknown"
    );
    let lost = tokio::spawn(async { panic!("the task of the call ended") }).await;
    assert!(
        a_detach_may_have_acted(&lost.map(|()| unreachable!())),
        "a call whose task was lost leaves the outcome unknown"
    );
}

#[cfg(all(unix, debug_assertions, feature = "testing"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn setup_needs_a_live_paired_manager_and_fresh_admissions() {
    use crate::catalogue::{TestingPoint, agent_programs::Walk};
    use crate::service::the_fence_at_every_effect::{admitted, daemon};
    use kr_protocol::agent_programs::{HostAgentProgramsListParams, HostAgentProgramsListResult};
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;
    for scenario in [
        "viewer", "expired", "changed", "revoked", "missing", "replaced", "late",
    ] {
        let (temp, controller, _clock) = daemon().await;
        let (_, owner) = admitted(&controller).await;
        let environment = temp.environment_id();
        let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("bundle");
        let catalogue = controller.catalogue();
        catalogue
            .program_walk
            .set(Walk::within(temp.root()))
            .expect("one walk");
        let outcome = catalogue.seed(&bundle).await;
        assert!(outcome.failure.is_none(), "{}", outcome.report());
        let executable = temp.root().join("codex");
        std::fs::write(&executable, b"").expect("executable");
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))
            .expect("mode");
        catalogue
            .search_path()
            .report_at(
                &[temp.root().display().to_string()],
                std::time::Instant::now(),
            )
            .expect("path");
        let request = device_request(
            1,
            Method::HostAgentProgramsList,
            &HostAgentProgramsListParams {},
        );
        let local: HostAgentProgramsListResult =
            answered(controller.read_method(&owner, &request, false).await);
        assert!(local.setup.is_empty());
        let device = paired(&controller, 17, |grant| {
            if scenario != "viewer" {
                grant.actions = [ActionRight::SessionView, ActionRight::HostManage]
                    .into_iter()
                    .collect();
            }
            if scenario == "expired" {
                grant.expiry = kr_protocol::grant::GrantExpiry::At {
                    expires_at_ms: kr_protocol::scalars::TimestampMs::new(2),
                };
            }
        });
        let id = device.device_id;
        let kept = Kept::watching(controller.privacy.state().clone());
        let connection = super::RemoteConnection::for_test_writing_to(
            &controller,
            device,
            Box::new(Arc::clone(&kept)),
        );
        assert!(
            connection
                .acting_for(
                    None,
                    Some(kr_protocol::ids::GrantId::new(kr_ipc::new_uuid()))
                )
                .is_err()
        );
        if matches!(scenario, "viewer" | "expired") {
            assert_eq!(
                refusal(connection.read(&request).await).code,
                kr_protocol::error::ErrorCode::PermissionDenied,
                "{scenario}"
            );
            continue;
        }
        let first: HostAgentProgramsListResult = answered(connection.read(&request).await);
        assert_eq!(first.setup.len(), 1, "{first:?}");
        assert_eq!(first.setup[0].plugin_id.as_str(), "kalareach/codex");
        let plugin = first.setup[0].plugin_id.clone();
        if matches!(scenario, "missing" | "late") {
            let db = catalogue.catalogue().lock().await;
            let seed = db
                .installation(environment, &plugin)
                .expect("read")
                .expect("installed");
            let directory = db.store_of(&seed).package_dir(seed.package_digest);
            drop(db);
            let connector = directory.join("connector.json");
            if scenario == "late" {
                let moved = directory.join("removed");
                catalogue.at_testing_point(move |point| {
                    if point == TestingPoint::Resolved {
                        std::fs::rename(&connector, &moved).expect("remove connector");
                    }
                });
            } else {
                std::fs::rename(&connector, directory.join("removed")).expect("remove connector");
            }
            let second: HostAgentProgramsListResult = answered(connection.read(&request).await);
            assert!(second.setup.is_empty(), "{second:?}");
            if scenario == "late" {
                assert!(second.packages.iter().any(|row| row.plugin_id == plugin
                    && row.integration
                        == kr_protocol::hostinfo::CommandIntegrationState::Unreadable));
                continue;
            }
            let offer = &first.setup[0];
            let row = first
                .packages
                .iter()
                .find(|row| row.plugin_id == plugin)
                .expect("offer");
            let params = kr_protocol::catalogue::PluginSetupParams {
                action_id: kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
                device_id: id,
                grant_id: connection.device.grant.grant_id,
                environment_id: environment,
                catalogue_id: row.build_catalogue_id.0.clone().expect("id"),
                plugin_id: plugin.clone(),
                version: row.build_version.0.clone().expect("version"),
                package_digest: row.build_package_digest.0.clone().expect("digest"),
                grant: offer.grant.clone(),
                prior: offer.prior,
            };
            assert_eq!(
                controller
                    .setup_winner(&params)
                    .await
                    .err()
                    .map(|e| e.to_protocol_error().code),
                Some(kr_protocol::error::ErrorCode::StorageUnavailable)
            );
            assert!(directory.join("plugin.json").exists());
            continue;
        }
        if scenario == "replaced" {
            catalogue.at_testing_point(move |point| {
                if point == TestingPoint::Resolved {
                    std::fs::rename(&executable, executable.with_extension("old"))
                        .expect("replace");
                    std::fs::write(&executable, b"replacement").expect("file");
                    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))
                        .expect("mode");
                }
            });
            let second: HostAgentProgramsListResult = answered(connection.read(&request).await);
            assert!(second.setup.is_empty(), "{second:?}");
            assert!(temp.root().join("codex.old").exists());
            continue;
        }
        let weak = Arc::downgrade(&controller);
        let registration = connection.connection_id();
        let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = Arc::clone(&reached);
        catalogue.at_testing_point(move |point| {
            if point == TestingPoint::Look {
                let controller = weak.upgrade().expect("controller");
                if scenario == "changed" {
                    controller
                        .catalogue()
                        .catalogue()
                        .try_lock()
                        .expect("lock released")
                        .uninstall(environment, &plugin)
                        .expect("uninstall");
                } else {
                    controller
                        .devices()
                        .revoke(id, kr_protocol::scalars::TimestampMs::new(3))
                        .expect("revoke");
                    controller.admitted_write().remove(&registration);
                }
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let request = device_request(
            2,
            Method::HostAgentProgramsList,
            &HostAgentProgramsListParams {},
        );
        let reply = connection.answer_now(ControlFrame::Request(request)).await;
        assert!(reached.load(std::sync::atomic::Ordering::SeqCst));
        if scenario == "changed" {
            let result: HostAgentProgramsListResult =
                answered(reply.expect("response").frame().clone());
            assert!(result.setup.is_empty());
            let row = result
                .packages
                .iter()
                .find(|row| row.plugin_id.as_str() == "kalareach/codex")
                .expect("package");
            assert_eq!(row.admission.0, None);
            assert_eq!(
                row.integration,
                kr_protocol::hostinfo::CommandIntegrationState::Unknown
            );
        } else {
            let reply = reply.expect("a read produces one answer");
            let open = connection.write_answer(connection.output(), reply).await;
            let frames = kept.frames();
            if open {
                assert_eq!(frames.len(), 1);
            } else {
                assert!(frames.is_empty());
            }
            for frame in frames {
                assert_eq!(
                    refusal(frame).code,
                    kr_protocol::error::ErrorCode::PermissionDenied
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_read_and_list_held_across_a_privacy_cycle_keep_the_grant_without_the_program() {
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{Scripted, scripted};
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::grant::SessionSelector;
    use kr_protocol::session::{
        SessionListParams, SessionListResult, SessionReadParams, SessionReadResult,
    };

    let script = Scripted::new();
    script.show_application("sample-script.py");
    let world = scripted(&script).await;
    let controller = &world.controller;
    let session_id = world.session_id;
    let other = crate::service::a_close_a_worker_never_answers::open_session(controller).await;
    let list = SessionListParams {
        environment_id: Nullable::null(),
        include_closed: false,
    };
    let read = SessionReadParams { session_id };
    let device = paired(controller, 89, |grant| {
        grant.session_selector = SessionSelector::These {
            session_ids: [session_id].into_iter().collect(),
        };
        grant.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    });
    let kept = Kept::watching(controller.privacy.state());
    let connection = super::RemoteConnection::for_test_writing_to(
        controller,
        device,
        Box::new(std::sync::Arc::clone(&kept)),
    );
    let denied = device_request(
        1,
        Method::SessionRead,
        &SessionReadParams { session_id: other },
    );
    assert_eq!(
        refusal(connection.read(&denied).await).code,
        kr_protocol::error::ErrorCode::PermissionDenied
    );
    let live = connection
        .answer_now(ControlFrame::Request(device_request(
            2,
            Method::SessionRead,
            &read,
        )))
        .await
        .expect("a live read");
    assert!(connection.write_answer(connection.output(), live).await);
    let live: SessionReadResult = answered(kept.frames()[0].clone());
    assert_eq!(
        live.session.application.as_deref(),
        Some("sample-script.py")
    );
    assert!(live.last_command_block.is_present());

    let held = connection
        .answer_now(ControlFrame::Request(device_request(
            3,
            Method::SessionRead,
            &read,
        )))
        .await
        .expect("a read");
    let listed = connection
        .answer_now(ControlFrame::Request(device_request(
            4,
            Method::SessionList,
            &list,
        )))
        .await
        .expect("a list");
    privacy_mode_is_on_and_settled(controller, session_id).await;
    privacy_mode_is_turned_off(controller).await;
    assert!(connection.write_answer(connection.output(), held).await);
    assert!(connection.write_answer(connection.output(), listed).await);
    let frames = kept.frames();
    assert_eq!(frames.len(), 3);
    let shown: SessionReadResult = answered(frames[1].clone());
    let rows: SessionListResult = answered(frames[2].clone());
    assert_eq!(rows.sessions, std::slice::from_ref(&shown.session));
    assert_eq!(shown.session.session_id, session_id);
    assert!(
        shown.session.application.is_none(),
        "the paired write disclosed a program"
    );
    assert!(
        !shown.last_command_block.is_present(),
        "the paired write disclosed a command"
    );
    assert!(
        !kept.changeable_while_handed_over()[0],
        "the live name was not held to its generation"
    );
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_session_open_keeps_the_decided_rights_when_it_loses_the_program() {
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{Scripted, scripted};
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::session::{SessionOpenParams, SessionOpenResult};

    let script = Scripted::new();
    script.show_application("sample-script.py");
    let world = scripted(&script).await;
    let controller = &world.controller;
    let (connection, kept) = describing_connection(controller, 86);
    let params = SessionOpenParams {
        session_id: Nullable::some(world.session_id),
        grant_id: Nullable::null(),
    };
    let open = |id| ControlFrame::Request(device_request(id, Method::SessionOpen, &params));
    let first = connection.answer_now(open(1)).await.expect("opens");
    assert!(connection.write_answer(connection.output(), first).await);
    let mut expected: SessionOpenResult = answered(kept.frames()[0].clone());
    let SessionOpenResult::InForce {
        session, actions, ..
    } = &mut expected
    else {
        panic!("live")
    };
    assert!(actions.contains(&kr_protocol::rights::ActionRight::SessionView));
    assert_eq!(
        session
            .0
            .as_mut()
            .expect("named")
            .application
            .take()
            .as_deref(),
        Some("sample-script.py")
    );
    let held = connection.answer_now(open(2)).await.expect("opens again");
    privacy_mode_is_turned_on(controller).await;
    assert!(connection.write_answer(connection.output(), held).await);
    let actual: SessionOpenResult = answered(kept.frames()[1].clone());
    assert!(
        actual == expected,
        "the open reply disclosed a program or changed the grant"
    );
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_event_snapshot_does_not_forward_an_older_workers_program() {
    use super::a_share_that_names_a_current_decision::Holding;
    use crate::service::a_close_a_worker_never_answers as fake;
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::recovery::{EventsSnapshotParams, EventsSnapshotResult};
    use std::sync::Arc;

    let world = answering_worker(
        Arc::new(|request| {
            let params = request.params.to_typed::<EventsSnapshotParams>().ok()?;
            let page = Holding::default()
                .snapshot_page(params.session_id, request)
                .ok()?;
            let mut snapshot: EventsSnapshotResult = page.to_typed().ok()?;
            snapshot.session.application = Some("sample-script.py".to_owned());
            ParamsValue::from_typed(&snapshot).ok()
        }),
        Arc::default(),
        reads_scopes(),
    )
    .await;
    let controller = &world.controller;
    fake::acknowledged(controller, world.session_id);
    let (connection, kept) = viewing_connection(controller, 101);
    let request = device_request(
        1,
        Method::EventsSnapshot,
        &EventsSnapshotParams {
            session_id: world.session_id,
            agent_resources_from: Nullable::null(),
        },
    );
    let held = connection
        .answer_now(ControlFrame::Request(request))
        .await
        .expect("a snapshot");
    privacy_mode_is_turned_on(controller).await;
    assert!(connection.write_answer(connection.output(), held).await);
    let shown: EventsSnapshotResult = answered(kept.frames()[0].clone());
    assert_eq!(shown.session.session_id, world.session_id);
    assert_eq!(shown.agent_resources.cursor.get(), 1);
    assert!(
        shown.session.application.is_none(),
        "the paired snapshot disclosed a program"
    );
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_close_held_over_a_privacy_change_keeps_the_stop_without_the_program() {
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{Scripted, scripted};
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::session::{SessionCloseParams, SessionCloseResult, SessionState};
    use std::sync::Arc;

    let script = Scripted::new();
    script.show_application("sample-script.py");
    let world = scripted(&script).await;
    let controller = &world.controller;
    let device = paired(controller, 102, |grant| {
        grant.actions = [ActionRight::SessionView, ActionRight::SessionClose]
            .into_iter()
            .collect();
        grant.history.lower_bound_ms = Nullable::some(kr_protocol::scalars::TimestampMs::new(0));
    });
    let kept = Kept::watching(controller.privacy.state());
    let connection = super::RemoteConnection::for_test_writing_to(
        controller,
        device,
        Box::new(Arc::clone(&kept)),
    );
    let close = device_mutation(
        &world,
        &connection,
        Method::SessionClose,
        1,
        ParamsValue::from_typed(&SessionCloseParams {
            session_id: world.session_id,
        })
        .expect("encodes"),
    );
    let held = connection
        .answer_now(ControlFrame::Mutation(Box::new(close)))
        .await
        .expect("a close");
    privacy_mode_is_turned_on(controller).await;
    assert!(connection.write_answer(connection.output(), held).await);
    let shown: SessionCloseResult = answered(kept.frames()[0].clone());
    assert_eq!(script.closes_taken(), 1);
    assert_eq!(shown.state, SessionState::Closing);
    assert!(
        shown
            .session
            .expect("the viewer keeps the summary")
            .application
            .is_none(),
        "the paired close disclosed a program"
    );
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_receipt_of_an_earlier_close_keeps_the_result_without_the_program() {
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{Scripted, scripted};
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::receipt::{ActionReadParams, ActionReadResult};
    use kr_protocol::session::SessionCloseResult;

    let script = Scripted::new();
    script.show_application("sample-script.py");
    let world = scripted(&script).await;
    let original = script.acceptance(world.session_id);
    let action_id = ActionId::new(kr_ipc::new_uuid());
    script.kept(
        action_id,
        ParamsValue::from_typed(&original).expect("encodes"),
    );
    let (connection, kept) = viewing_connection(&world.controller, 103);
    let request = device_request(
        1,
        Method::ActionRead,
        &ActionReadParams {
            action_id,
            session_id: Some(world.session_id),
        },
    );
    let held = connection
        .answer_now(ControlFrame::Request(request))
        .await
        .expect("a receipt");
    assert!(connection.write_answer(connection.output(), held).await);
    let shown: ActionReadResult = answered(kept.frames()[0].clone());
    assert_eq!(shown.receipt.action_id, action_id);
    let result: SessionCloseResult = shown
        .result
        .0
        .expect("the result")
        .to_typed()
        .expect("a close");
    assert!(
        result
            .session
            .as_ref()
            .expect("a summary")
            .application
            .is_none(),
        "the paired receipt disclosed a program"
    );
    let mut expected = original;
    expected.session.as_mut().expect("a summary").application = None;
    assert_eq!(result, expected);
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_create_replay_cannot_keep_a_name_across_a_privacy_change() {
    use super::a_copy_from_a_services_record::{EVERY_RIGHT, mutation_of};
    use crate::service::a_read_that_meets_a_worker_on_its_way_out::{Scripted, reported_late};
    use kr_protocol::envelope::ControlFrame;
    use kr_protocol::session::SessionCreateResult;
    use kr_protocol::update::ReleaseName;

    for full_cycle in [false, true] {
        let script = Scripted::new();
        script.show_application("sample-script.py");
        let mut world = reported_late(&script).await;
        let controller = &world.controller;
        world.worker.release = Some(ReleaseName::new("0.1.0+aaaaaaaaaaaa").expect("older release"));
        controller
            .directory
            .lock()
            .await
            .insert(world.worker.clone(), None);
        let (connection, recording) =
            super::write_boundary::paired_connection(controller, 86, EVERY_RIGHT);
        let create =
            crate::service::a_create_that_launches_nothing::create_params(world.environment_id);
        let mutation = mutation_of(
            &world,
            &connection,
            Method::SessionCreate,
            91,
            ParamsValue::from_typed(&create).expect("params"),
        );
        // The fixture's worker reported under a local token. Make its reservation
        // the one this device would have made with the same create parameters.
        let actor = connection.device.principal();
        let digest = kr_protocol::digest::mutation_digest(&mutation, &actor).expect("digest");
        let db = rusqlite::Connection::open(world._temp.environment().registry_database())
            .expect("registry");
        assert_eq!(db.execute(
            "UPDATE reservations SET actor_id=?1, create_token=?2, payload_digest=?3 WHERE session_id=?4",
            rusqlite::params![actor.as_str(), mutation.action_id.get().as_bytes().as_slice(), digest.as_bytes().as_slice(), world.session_id.get().as_bytes().as_slice()],
        ).expect("paired reservation"), 1);
        drop(db);
        let held = connection
            .answer_now(ControlFrame::Mutation(Box::new(mutation)))
            .await
            .expect("create");
        assert!(
            held.asked
                .as_ref()
                .is_some_and(super::decision::Asked::is_kept)
        );
        let endpoint = world.worker.endpoint.as_text();
        let unfiltered: SessionCreateResult = answered(held.frame().clone());
        assert_eq!(unfiltered.endpoint.0.as_deref(), Some(endpoint.as_str()));
        privacy_mode_is_on_and_settled(controller, world.session_id).await;
        if full_cycle {
            privacy_mode_is_turned_off(controller).await;
        }
        assert!(connection.write_answer(connection.output(), held).await);
        let frames = recording.frames();
        assert_eq!(frames.len(), 1);
        let answer: SessionCreateResult = answered(frames[0].clone());
        assert!(answer.deduplicated && answer.presentation_error.0.is_none());
        assert_eq!(answer.session.session_id, world.session_id);
        let withheld = kr_protocol::hostinfo::export::withheld(
            kr_protocol::hostinfo::export::ContentClass::Path,
            &endpoint,
        );
        assert_eq!(answer.endpoint.0, Some(withheld));
        assert!(
            answer.session.application.is_none(),
            "the paired replay disclosed a program"
        );
        world.serving.abort();
    }
}
