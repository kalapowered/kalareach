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
    let sibling = Caller::device(pair(&other, 42))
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
    assert!(owner.setup_pairing(&params, &sibling.actor_id).is_err());
    let plan = PluginSetupPlan {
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
    let display = ConfirmationDisplay::PluginSetup(Box::new(plan.clone()));
    let request = owner
        .challenge(Resolved {
            action,
            digest,
            destination: None,
            rights: CanonicalSet::new(),
            display: display.clone(),
            bootstrap: false,
        })
        .expect("challenge");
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
    let rights = CanonicalSet::new();
    let expectation = owner.expectation(action, digest, None, &rights);
    let spend = || owner.spend_answered(&expectation, &|shown| *shown == display, "catalogue");
    assert!(spend().is_err());
    assert!(answer(&sibling, &other, ConfirmationChannel::OwnerDevicePresence).is_err());
    assert!(answer(&caller, &first, ConfirmationChannel::PairedOwnerDevice).is_err());
    assert!(!pending(&caller, true)[0].answered);
    answer(&caller, &first, ConfirmationChannel::OwnerDevicePresence).expect("presence");
    assert!(pending(&caller, true)[0].answered);
    let confirmed = spend().expect("one recorded answer");
    assert!(spend().is_err());
    assert!(pending(&caller, true).is_empty());
    assert_eq!(
        owner
            .under_setup_owner(&plan, &confirmed, |in_force| {
                assert!(in_force());
                7
            })
            .expect("standing"),
        7
    );
    let mut changed = plan.clone();
    changed.pairing_digest = Digest256::from_bytes([0; 32]);
    assert!(
        owner
            .under_setup_owner(&changed, &confirmed, |_| ())
            .is_err()
    );
    controller
        .devices()
        .revoke(record.device_id, kr_ipc::now_ms())
        .expect("revoked");
    assert!(owner.under_setup_owner(&plan, &confirmed, |_| ()).is_err());
    assert!(owner.setup_pairing(&plan.params, &caller.actor_id).is_err());
}
