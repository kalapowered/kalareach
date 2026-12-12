use kr_crypto::keys::DeviceKeys;
use kr_protocol::catalogue::PluginSetupParams;
use kr_protocol::confirmation::{
    ConfirmationDisplay, OwnerConfirmationCompleteParams, PluginSetupPlan,
};
use kr_protocol::ids::{ActionId, PluginId};
use kr_protocol::pairing::{ConfirmationChannel, SensitiveAction};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Digest256, Nullable, U64};
use std::sync::atomic::AtomicBool;

use super::a_transfer_left_unanswered::daemon;
use super::an_owner_establishes_the_clock::paired;
use super::net::owner::{Caller, Resolved};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_initiating_live_owner_can_answer_and_spend_setup() {
    let (_home, controller) = tokio::time::timeout(std::time::Duration::from_secs(30), daemon())
        .await
        .expect("daemon");
    let owner = controller.owner_authority();
    let first = DeviceKeys::generate().expect("first");
    let other = DeviceKeys::generate().expect("other");
    let pair = |keys, byte| {
        paired(
            &controller,
            keys,
            byte,
            &[ActionRight::HostManage],
            kr_protocol::grant::GrantExpiry::Never,
        )
    };
    let record = pair(&first, 41);
    // Reading the stored grant anchors its history at the pairing time.
    let record = controller
        .devices()
        .record_for_device(record.device_id)
        .expect("directory")
        .expect("paired");
    let other_record = pair(&other, 42);
    let sibling = Caller::device(
        controller
            .devices()
            .record_for_device(other_record.device_id)
            .expect("directory")
            .expect("second pairing"),
    )
    .with_setup(true)
    .landed_for_ever();
    let caller = Caller::device(record.clone())
        .with_setup(true)
        .landed_for_ever();
    let params = PluginSetupParams {
        action_id: ActionId::new(kr_ipc::new_uuid()),
        device_id: record.device_id,
        grant_id: record.grant.grant_id,
        environment_id: controller.paths().environment_id(),
        catalogue_id: "official".to_owned(),
        plugin_id: PluginId::new("kalareach/example").expect("plugin"),
        version: "1.0.0".to_owned(),
        package_digest: "1".repeat(64),
        prior: kr_protocol::agent_programs::SetupPrior::UntouchedSeed,
        grant: vec!["terminal.input".to_owned()],
    };
    let required = kr_protocol::error::ErrorCode::OwnerConfirmationRequired;
    assert_eq!(
        owner
            .setup_pairing(&params, &sibling.actor_id)
            .err()
            .map(|e| e.to_protocol_error().code),
        Some(required)
    );
    let plan = PluginSetupPlan {
        selection_digest: Digest256::from_bytes([8; 32]),
        pairing_digest: owner
            .setup_pairing(&params, &caller.actor_id)
            .expect("owner"),
        params,
        actor_id: caller.actor_id.clone(),
        host_device_id: controller.sharing().host_device_id(),
        enrolment: "2".repeat(32),
        root_digest: "3".repeat(64),
        generation: U64::new(4),
        index_digest: "5".repeat(64),
        admission_revision: U64::new(6),
        publisher_id: "example".to_owned(),
        ceiling: vec![],
        requested: vec!["terminal.input".to_owned()],
        grant_statement: Nullable::null(),
        notices: vec![],
        enabled: true,
    };
    let action = SensitiveAction::GrantExecutableCapability;
    let digest = plan.action_digest().expect("digest");
    let resolved = |next: &PluginSetupPlan| Resolved {
        action,
        digest: next.action_digest().expect("setup digest"),
        destination: None,
        rights: CanonicalSet::new(),
        display: ConfirmationDisplay::PluginSetup(Box::new(next.clone())),
        bootstrap: false,
    };
    assert_eq!(
        owner
            .challenge(resolved(&plan))
            .err()
            .map(|e| e.to_protocol_error().code),
        Some(required)
    );
    let ask = |who: &Caller, next: &PluginSetupPlan| {
        owner.request(
            who,
            resolved(next),
            (
                ActionId::new(kr_ipc::new_uuid()),
                next.action_digest().expect("digest"),
            ),
            &AtomicBool::new(false),
        )
    };
    let request = ask(&caller, &plan).expect("challenge").request;
    let mut competing = plan.clone();
    let second = sibling.device.as_ref().expect("second owner");
    competing.actor_id = sibling.actor_id.clone();
    competing.params.action_id = ActionId::new(kr_ipc::new_uuid());
    competing.params.device_id = second.device_id;
    competing.params.grant_id = second.grant.grant_id;
    competing.pairing_digest = owner
        .setup_pairing(&competing.params, &competing.actor_id)
        .expect("second grant");
    let refusal = |who, next| ask(who, next).err().map(|e| e.to_protocol_error().code);
    assert_eq!(refusal(&sibling, &competing), Some(required));
    let pending =
        |who: &Caller, setup| owner.pending_for(who, setup).expect("pending").full.pending;
    assert!(pending(&caller, false).is_empty());
    assert!(pending(&caller.clone().with_setup(false), true).is_empty());
    assert!(pending(&sibling, true).is_empty());
    assert_eq!(pending(&caller, true).len(), 1);
    let answer = |who: &Caller, keys: &DeviceKeys, channel| {
        let proof = kr_pairing::confirm::sign_confirmation(&keys.authorisation, &request, channel)
            .expect("signed");
        owner.complete(
            who,
            &OwnerConfirmationCompleteParams {
                proof,
                bootstrap_signer: Nullable::null(),
            },
            (
                ActionId::new(kr_ipc::new_uuid()),
                Digest256::from_bytes([4; 32]),
            ),
            &AtomicBool::new(false),
        )
    };
    let spend = || owner.spend_setup(&plan, digest);
    assert!(crate::catalogue::require_setup_revision(&plan, 6).is_ok());
    assert_eq!(
        crate::catalogue::require_setup_revision(&plan, 7)
            .err()
            .map(|error| error.code),
        Some(kr_protocol::error::ErrorCode::PermissionDenied)
    );
    assert_eq!(
        spend().err().map(|e| e.to_protocol_error().code),
        Some(required)
    );
    assert_eq!(
        answer(&sibling, &other, ConfirmationChannel::OwnerDevicePresence)
            .err()
            .map(|e| e.to_protocol_error().code),
        Some(required)
    );
    assert_eq!(
        answer(&caller, &first, ConfirmationChannel::PairedOwnerDevice)
            .err()
            .map(|e| e.to_protocol_error().code),
        Some(required)
    );
    assert!(!pending(&caller, true)[0].answered);
    answer(&caller, &first, ConfirmationChannel::OwnerDevicePresence).expect("presence");
    assert!(pending(&caller, true)[0].answered);
    assert_eq!(refusal(&sibling, &competing), Some(required));
    let mut independent = competing.clone();
    independent.params.plugin_id = PluginId::new("kalareach/other").expect("plugin");
    independent.params.action_id = ActionId::new(kr_ipc::new_uuid());
    assert!(ask(&sibling, &independent).is_ok(), "other plugin");
    independent.params = competing.params.clone();
    independent.params.environment_id = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
    independent.params.action_id = ActionId::new(kr_ipc::new_uuid());
    assert!(ask(&sibling, &independent).is_ok(), "other environment");
    assert_eq!(pending(&sibling, true).len(), 2);
    let mut altered = plan.clone();
    altered.params.version.push('1');
    assert_eq!(
        owner
            .spend_setup(&altered, digest)
            .err()
            .map(|error| error.to_protocol_error().code),
        Some(required)
    );
    assert!(pending(&caller, true)[0].answered);
    let accepted = spend();
    assert!(accepted.is_ok(), "{accepted:?}");
    let confirmed = accepted.expect("checked");
    assert_eq!(
        spend().err().map(|e| e.to_protocol_error().code),
        Some(required)
    );
    assert!(pending(&caller, true).is_empty());
    assert_eq!(
        owner
            .under_setup_owner(&plan, &confirmed, || Ok(()), || 7)
            .expect("standing"),
        7
    );
    let mut wrong = confirmed;
    wrong.signer = other.authorisation.key_id();
    assert_eq!(
        owner
            .under_setup_owner(&plan, &wrong, || Ok(()), || ())
            .err()
            .map(|e| e.to_protocol_error().code),
        Some(required)
    );
    let mut changed = plan.clone();
    changed.pairing_digest = Digest256::from_bytes([0; 32]);
    assert_eq!(
        owner
            .under_setup_owner(&changed, &confirmed, || Ok(()), || ())
            .err()
            .map(|e| e.to_protocol_error().code),
        Some(required)
    );
    assert!(owner.covers(&confirmed, digest, "setup").is_ok());
    let mut delayed = plan.clone();
    delayed.params.action_id = ActionId::new(kr_ipc::new_uuid());
    let waiting = ask(&caller, &delayed).expect("later request");
    let proof = kr_pairing::confirm::sign_confirmation(
        &first.authorisation,
        &waiting.request,
        ConfirmationChannel::OwnerDevicePresence,
    )
    .expect("sign later request");
    owner
        .complete(
            &caller,
            &OwnerConfirmationCompleteParams {
                proof,
                bootstrap_signer: Nullable::null(),
            },
            (
                ActionId::new(kr_ipc::new_uuid()),
                Digest256::from_bytes([5; 32]),
            ),
            &AtomicBool::new(false),
        )
        .expect("answered before expiry");
    owner.pass(std::time::Duration::from_secs(121));
    assert!(pending(&sibling, true).is_empty());
    assert_eq!(refusal(&caller, &delayed), Some(required));
    owner.pass(std::time::Duration::from_secs(190));
    assert_eq!(refusal(&caller, &delayed), Some(required));
    let mut fresh = delayed.clone();
    fresh.params.action_id = ActionId::new(kr_ipc::new_uuid());
    let next = ask(&caller, &fresh);
    assert!(next.is_ok());
    let next = next.expect("checked").request;
    assert_ne!(next.confirmation_id, waiting.request.confirmation_id);
    let proof = kr_pairing::confirm::sign_confirmation(
        &first.authorisation,
        &next,
        ConfirmationChannel::OwnerDevicePresence,
    )
    .expect("fresh proof");
    let answered = owner.complete(
        &caller,
        &OwnerConfirmationCompleteParams {
            proof,
            bootstrap_signer: Nullable::null(),
        },
        (
            ActionId::new(kr_ipc::new_uuid()),
            Digest256::from_bytes([6; 32]),
        ),
        &AtomicBool::new(false),
    );
    assert!(answered.is_ok());
    assert_eq!(
        owner
            .spend_setup(&delayed, delayed.action_digest().expect("delayed digest"))
            .err()
            .map(|e| e.to_protocol_error().code),
        Some(required)
    );
    let fresh_digest = fresh.action_digest().expect("fresh digest");
    let spent = owner.spend_setup(&fresh, fresh_digest);
    assert!(spent.is_ok());
    let current = spent.expect("checked");
    assert!(owner.covers(&current, fresh_digest, "setup").is_ok());
    assert!(ask(&sibling, &competing).is_ok());
    assert_eq!(pending(&sibling, true).len(), 1);
    owner.pass_the_wall(std::time::Duration::from_secs(600));
    assert_eq!(
        owner
            .covers(&current, fresh_digest, "setup")
            .err()
            .map(|e| e.to_protocol_error().code),
        Some(kr_protocol::error::ErrorCode::PermissionDenied)
    );
    assert!(owner.covers(&confirmed, digest, "setup").is_err());
    controller
        .devices()
        .revoke(record.device_id, kr_ipc::now_ms())
        .expect("revoked");
    assert_eq!(
        owner
            .under_setup_owner(&plan, &confirmed, || Ok(()), || ())
            .err()
            .map(|e| e.to_protocol_error().code),
        Some(required)
    );
    assert_eq!(
        owner
            .setup_pairing(&plan.params, &caller.actor_id)
            .err()
            .map(|e| e.to_protocol_error().code),
        Some(required)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_admission_ends_with_the_original_authority_bounds() {
    use super::the_fence_at_every_effect::{admitted, carried};
    use crate::catalogue::DaemonAdmission;
    use crate::grants::policy::{BoundCell, BoundIdentity, HeldBound};
    use kr_plugin_catalogue::Authority;
    use std::sync::Arc;
    use std::time::Duration;
    let (_home, controller) = tokio::time::timeout(Duration::from_secs(30), daemon())
        .await
        .expect("daemon");
    let (connection, _) = tokio::time::timeout(Duration::from_secs(30), admitted(&controller))
        .await
        .expect("registered");
    let mut admission =
        DaemonAdmission::new(Arc::clone(&controller), carried(&controller, connection));
    let now = controller.continuous_now();
    let utc = controller.settled_utc_now();
    let id = BoundIdentity::Lease(Digest256::from_bytes([9; 32]));
    let end = now.checked_add(Duration::from_secs(30));
    let live = BoundCell::new(id, end, Some(utc + 30_000), false);
    let held = HeldBound::load(&live);
    admission.setup_bounds = vec![held.clone()];
    assert!(admission.check().is_ok());
    for expired in [
        BoundCell::new(id, Some(now), None, false),
        BoundCell::new(id, None, Some(utc), false),
        BoundCell::new(id, None, None, true),
    ] {
        admission.setup_bounds = vec![held.clone(), HeldBound::load(&expired)];
        assert_eq!(
            admission.check().err().map(|e| e.code()),
            Some(kr_protocol::error::ErrorCode::PermissionDenied)
        );
    }
    admission.setup_bounds = vec![held];
    live.publish(id, end, Some(utc + 60_000), false, false);
    assert_eq!(
        admission.check().err().map(|e| e.code()),
        Some(kr_protocol::error::ErrorCode::PermissionDenied)
    );
    admission.setup_bounds = vec![HeldBound::load(&live)];
    assert!(admission.check().is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_copies_the_bound_before_both_deadline_checks() {
    use super::the_fence_at_every_effect::{admitted, carried, daemon};
    use crate::catalogue::DaemonAdmission;
    use crate::grants::policy::{BoundCell, BoundIdentity, HeldBound, publishing};
    use kr_plugin_catalogue::Authority;
    use std::sync::Arc;
    use std::time::Duration;

    let (_home, controller, clock) = tokio::time::timeout(Duration::from_secs(30), daemon())
        .await
        .expect("daemon");
    let (connection, _) = tokio::time::timeout(Duration::from_secs(30), admitted(&controller))
        .await
        .expect("registration");
    // The accepted request lasts 60 seconds. Only one deadline expires in each refusal.
    for (lease, elapsed, allowed) in [(10, 1, true), (10, 11, false), (120, 61, false)] {
        let mut admission =
            DaemonAdmission::new(Arc::clone(&controller), carried(&controller, connection));
        let end = controller
            .continuous_now()
            .checked_add(Duration::from_secs(lease))
            .expect("lease deadline");
        let cell = BoundCell::new(
            BoundIdentity::Lease(Digest256::from_bytes([8; 32])),
            Some(end),
            None,
            false,
        );
        admission.setup_bounds = vec![HeldBound::load(&cell)];
        assert!(admission.check().is_ok());
        let moved = clock.clone();
        let copied = Arc::new(AtomicBool::new(false));
        let reached = Arc::clone(&copied);
        publishing::stop_after_a_copy(move || {
            moved.advance(Duration::from_secs(elapsed));
            reached.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let result = admission.check();
        assert!(copied.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            result.err().map(|error| error.code()),
            (!allowed).then_some(kr_protocol::error::ErrorCode::PermissionDenied),
            "lease {lease}, elapsed {elapsed}"
        );
    }
}
