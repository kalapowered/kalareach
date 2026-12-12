use super::*;
use kr_protocol::agent_programs::AgentSetupOffer;
use kr_protocol::catalogue::PluginSummary;
use kr_protocol::envelope::ParamsValue;
use kr_protocol::grant::{EnvironmentSelector, HistoryScope, SessionSelector};
use kr_protocol::hostinfo::CommandIntegrationState;
use kr_protocol::ids::{DeviceKeyRevision, GrantId};
use kr_protocol::pairing::{NetworkConfig, ProposedGrant};
use kr_protocol::receipt::Receipt;
use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs, U64};

fn paired() -> PairedHost {
    let keys = kr_crypto::keys::DeviceKeys::generate()
        .expect("keys")
        .public_keys();
    PairedHost {
        host_device_id: DeviceId::new(kr_ipc::new_uuid()),
        host_key_revision: DeviceKeyRevision::new(1),
        host_endpoint_id: keys.transport,
        host_keys: keys,
        network_config: NetworkConfig::empty(),
        device_id: DeviceId::new(kr_ipc::new_uuid()),
        grant_id: GrantId::new(kr_ipc::new_uuid()),
        proposed_grant: ProposedGrant {
            parent_grant_id: Nullable::null(),
            environment_selector: EnvironmentSelector::Any,
            session_selector: SessionSelector::Any,
            actions: [ActionRight::HostManage].into_iter().collect(),
            history: HistoryScope {
                lower_bound_ms: Nullable::null(),
                include_live_screen: true,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            expiry: GrantExpiry::Never,
            organisation: Nullable::null(),
        },
        name: None,
        paired_at_ms: 0,
        device_key_revision: DeviceKeyRevision::new(1),
    }
}

fn facts() -> HostAgentProgramsListResult {
    let plugin_id = PluginId::new("example/agent").expect("id");
    HostAgentProgramsListResult {
        trusts_a_signing_root: true,
        search_path: Nullable::null(),
        packages: vec![AgentProgram {
            plugin_id: plugin_id.clone(),
            label: "Example".into(),
            command: Nullable::some("example".into()),
            program: ProgramLookup::Found,
            installed: true,
            enabled: true,
            admission: Nullable::some(AgentAdmission::Admitted),
            integration_grant_held: false,
            integration: CommandIntegrationState::NotGranted,
            in_this_build: true,
            build_catalogue_id: Nullable::some("official".into()),
            build_version: Nullable::some("1.2.3".into()),
            build_package_digest: Nullable::some("a".repeat(64)),
        }],
        setup: vec![AgentSetupOffer {
            plugin_id,
            prior: SetupPrior::UntouchedSeed,
            grant: vec!["terminal.input".into(), "command_integration.launch".into()],
        }],
    }
}

#[test]
fn offers_need_the_exact_trusted_winner() {
    let host = paired();
    let env = EnvironmentId::new(kr_ipc::new_uuid());
    let facts = facts();
    let found = offers(&facts, &host, env);
    assert_eq!(found.len(), 1);
    let one = &found[0];
    assert_eq!(one.label, "Example");
    assert_eq!(one.command, "example");
    let params = &one.params;
    assert_eq!(params.plugin_id, facts.setup[0].plugin_id);
    assert_eq!(params.device_id, host.device_id);
    assert_eq!(params.environment_id, env);
    assert_eq!(params.grant_id, host.grant_id);
    assert_eq!(params.version, "1.2.3");
    assert_eq!(params.catalogue_id, "official");
    assert_eq!(params.package_digest, "a".repeat(64));
    assert_eq!(params.prior, SetupPrior::UntouchedSeed);
    assert_eq!(params.grant, facts.setup[0].grant);
    let edits: &[fn(&mut HostAgentProgramsListResult)] = &[
        |f| f.trusts_a_signing_root = false,
        |f| f.setup.clear(),
        |f| f.setup.push(f.setup[0].clone()),
        |f| f.packages.push(f.packages[0].clone()),
        |f| f.setup[0].plugin_id = PluginId::new("other").expect("other"),
        |f| f.packages[0].installed = false,
        |f| f.packages[0].enabled = false,
        |f| f.packages[0].admission = Nullable::null(),
        |f| f.packages[0].in_this_build = false,
        |f| f.packages[0].program = ProgramLookup::Unknown,
        |f| f.packages[0].program = ProgramLookup::NotFound,
        |f| f.packages[0].command = Nullable::null(),
        |f| f.packages[0].command = Nullable::some(" ".into()),
        |f| f.packages[0].label = "Bad\nlabel".into(),
        |f| f.packages[0].build_catalogue_id = Nullable::null(),
        |f| f.packages[0].build_version = Nullable::null(),
        |f| f.packages[0].build_package_digest = Nullable::null(),
        |f| f.setup[0].grant.clear(),
        |f| f.setup[0].grant.push("terminal.input".into()),
        |f| f.setup[0].grant.push("native_bridge.install".into()),
        |f| f.setup[0].prior = SetupPrior::NeverInstalled,
    ];
    for (index, edit) in edits.iter().enumerate() {
        let mut changed = facts.clone();
        edit(&mut changed);
        assert!(offers(&changed, &host, env).is_empty(), "guard {index}");
    }
    let mut new = facts;
    new.setup[0].prior = SetupPrior::NeverInstalled;
    new.packages[0].installed = false;
    assert!(offers(&new, &host, env).is_empty());
    new.packages[0].enabled = false;
    new.packages[0].admission = Nullable::null();
    assert_eq!(
        offers(&new, &host, env)[0].params.prior,
        SetupPrior::NeverInstalled
    );
    new.packages[0].installed = true;
    assert!(offers(&new, &host, env).is_empty());
}

fn attempt() -> Attempt {
    let host = paired();
    let found = offers(&facts(), &host, EnvironmentId::new(kr_ipc::new_uuid()));
    Attempt::new(&host, &found[0]).expect("attempt")
}

#[test]
fn a_restart_keeps_one_reservation_and_never_replays_a_spend() {
    let root = tempfile::tempdir().expect("private store");
    let open = || Book::load(AttemptStore::open(root.path()).expect("store"));
    let mut before = open().expect("initial");
    let mut stale = open().expect("other page");
    let record = attempt();
    assert_ne!(record.ask, record.spend);
    before.begin(&record).expect("first");
    assert!(stale.begin(&record).is_err());
    let mut kept = open().expect("restart");
    assert!(kept.begin(&record).is_err());
    let digest = Digest256::from_bytes([7; 32]);
    assert!(
        kept.change(record.ask, Status::Pending, Status::Unknown, digest)
            .is_err()
    );
    let spending = kept
        .change(record.spend, Status::Pending, Status::Unknown, digest)
        .expect("before write");
    assert_eq!(spending.digest, digest);
    let mut recovered = open().expect("lost reply");
    assert_eq!(recovered.journal.records[0].status, Status::Unknown);
    assert!(
        recovered
            .change(record.spend, Status::Pending, Status::Unknown, digest)
            .is_err()
    );
    assert!(recovered.begin(&record).is_err());
    let raw = &recovered.bytes;
    assert!(
        !raw.windows(b"terminal.input".len())
            .any(|bytes| bytes == b"terminal.input")
    );
    assert!(
        !raw.windows(b"official".len())
            .any(|bytes| bytes == b"official")
    );
    let mut different = record.clone();
    different.release[0] ^= 1;
    assert!(recovered.begin(&different).is_err());
    recovered
        .change(record.spend, Status::Unknown, Status::Refused, digest)
        .expect("settled");
    let mut closed = open().expect("restart after refusal");
    assert!(closed.begin(&record).is_err());
    closed.begin(&different).expect("changed release");
    assert_eq!(closed.journal.records.len(), 1);
    let mut future = closed.journal;
    future.version = 2;
    let bytes = kr_cbor::to_canonical_vec(&future).expect("future");
    closed
        .store
        .setup_journal(Some((&closed.bytes, &bytes)))
        .expect("future version");
    assert!(open().is_err());
}

#[test]
fn only_the_same_host_environment_and_plugin_conflict() {
    let mut old = attempt();
    let mut next = old.clone();
    assert!(old.blocks(&next));
    for edit in [
        (|r: &mut Attempt| r.plugin = PluginId::new("other").expect("plugin")) as fn(&mut Attempt),
        |r| r.host = DeviceId::new(kr_ipc::new_uuid()),
        |r| r.environment = EnvironmentId::new(kr_ipc::new_uuid()),
    ] {
        let mut sibling = next.clone();
        edit(&mut sibling);
        assert!(!old.blocks(&sibling));
    }
    old.until = 0;
    assert!(!old.blocks(&next));
    old.status = Status::Unknown;
    assert!(old.blocks(&next));
    old.status = Status::Refused;
    next.offer[0] ^= 1;
    assert!(!old.blocks(&next));
}

fn result(record: &Attempt) -> PluginInstallResult {
    PluginInstallResult {
        plugin: PluginSummary {
            plugin_id: record.plugin.clone(),
            catalogue_id: "official".into(),
            version: "1.2.3".into(),
            package_digest: "a".repeat(64),
            environment_id: record.environment,
            enabled: true,
            pinned: false,
            revoked: false,
            live_bindings: Nullable::null(),
            admission: Nullable::null(),
        },
        capabilities: vec![],
    }
}

#[test]
fn only_the_exact_applied_receipt_resolves_a_lost_setup() {
    let mut record = attempt();
    record.status = Status::Unknown;
    let method = Method::PluginSetup;
    let result = result(&record);
    let edits: &[fn(&mut PluginSummary)] = &[
        |p| p.plugin_id = PluginId::new("other").expect("other"),
        |p| p.environment_id = EnvironmentId::new(kr_ipc::new_uuid()),
        |p| p.catalogue_id.push('x'),
        |p| p.version.push('x'),
        |p| p.package_digest.push('x'),
        |p| p.enabled = false,
        |p| p.revoked = true,
    ];
    for edit in edits {
        let mut wrong = result.clone();
        edit(&mut wrong.plugin);
        assert!(record.result(&wrong).is_err());
    }
    let mut answer = ActionReadResult {
        receipt: Receipt {
            action_id: record.spend,
            actor_id: kr_transport::listener::device_principal(&record.device),
            method: method.into(),
            method_version: method.entry().version,
            revision: U64::new(2),
            state: ReceiptState::Applied,
            reason: Nullable::null(),
            payload_digest: record.digest,
            accepted_deadline_ms: Nullable::null(),
            error: Nullable::null(),
            error_withheld: false,
            updated_at_ms: TimestampMs::new(now()),
        },
        result: Nullable::some(ParamsValue::from_typed(&result).expect("result")),
    };
    let edits: &[fn(&mut ActionReadResult)] = &[
        |a| a.receipt.action_id = action(),
        |a| a.receipt.method = Method::PluginInstall.into(),
        |a| a.receipt.method_version = kr_protocol::method::MethodVersion(9),
        |a| {
            a.receipt.actor_id =
                kr_transport::listener::device_principal(&DeviceId::new(kr_ipc::new_uuid()))
        },
        |a| a.receipt.payload_digest = Digest256::from_bytes([4; 32]),
        |a| a.receipt.state = ReceiptState::Unknown,
        |a| a.receipt.state = ReceiptState::Dispatching,
        |a| a.result = Nullable::null(),
    ];
    for edit in edits {
        let mut wrong = answer.clone();
        edit(&mut wrong);
        record.apply(&wrong, record.spend, method);
        assert_eq!(record.status, Status::Unknown);
    }
    record.apply(&answer, record.spend, method);
    assert_eq!(record.status, Status::Completed);
    record.status = Status::Unknown;
    answer.receipt.state = ReceiptState::Rejected;
    record.apply(&answer, record.spend, method);
    assert_eq!(record.status, Status::Refused);
}

#[test]
fn management_is_current_only_for_one_live_negotiated_pairing() {
    let mut host = paired();
    let rights = [ActionRight::HostManage];
    let device = host.device_id;
    let current = std::slice::from_ref(&host);
    assert!(authorised(&host, device, &rights, true, true, current));
    assert!(!authorised(
        &host,
        host.host_device_id,
        &rights,
        true,
        true,
        current
    ));
    assert!(!authorised(
        &host,
        device,
        &[ActionRight::SessionView],
        true,
        true,
        current
    ));
    assert!(!authorised(&host, device, &rights, false, true, current));
    assert!(!authorised(&host, device, &rights, true, false, current));
    assert!(!authorised(&host, device, &rights, true, true, &[]));
    let mut new = host.clone();
    new.grant_id = GrantId::new(kr_ipc::new_uuid());
    assert!(!authorised(&host, device, &rights, true, true, &[new]));
    host.proposed_grant.expiry = GrantExpiry::At {
        expires_at_ms: TimestampMs::new(now() + 60_000),
    };
    assert!(authorised(
        &host,
        device,
        &rights,
        true,
        true,
        std::slice::from_ref(&host)
    ));
    host.proposed_grant.expiry = GrantExpiry::At {
        expires_at_ms: TimestampMs::new(0),
    };
    assert!(!authorised(
        &host,
        device,
        &rights,
        true,
        true,
        std::slice::from_ref(&host)
    ));
}

#[test]
fn a_current_answer_matches_the_original_request_and_offer() {
    use kr_protocol::confirmation::{
        ConfirmationDisplay, PendingConfirmation, PluginSetupPlan, install_notices,
    };
    use kr_protocol::ids::ConfirmationId;
    use kr_protocol::pairing::SensitiveAction;
    use kr_protocol::scalars::Nonce256;
    let host = paired();
    let found = offers(&facts(), &host, EnvironmentId::new(kr_ipc::new_uuid()));
    let offer = &found[0];
    let mut requested = offer.params.grant.clone();
    requested.sort();
    let plan = PluginSetupPlan {
        params: offer.params.clone(),
        host_device_id: host.host_device_id,
        actor_id: kr_transport::listener::device_principal(&host.device_id),
        pairing_digest: Digest256::from_bytes([1; 32]),
        enrolment: "2".repeat(32),
        root_digest: "3".repeat(64),
        generation: U64::new(4),
        index_digest: "5".repeat(64),
        admission_revision: U64::new(6),
        publisher_id: "example".into(),
        ceiling: vec![],
        requested,
        grant_statement: Nullable::null(),
        notices: install_notices(&offer.params.grant)
            .into_iter()
            .map(str::to_owned)
            .collect(),
        enabled: true,
    };
    let request = OwnerConfirmationRequest {
        confirmation_id: ConfirmationId::new(kr_ipc::new_uuid()),
        action: SensitiveAction::GrantExecutableCapability,
        action_digest: plan.action_digest().expect("digest"),
        destination_keys: Nullable::null(),
        destination_rights: CanonicalSet::new(),
        host_device_id: host.host_device_id,
        host_endpoint_id: host.host_endpoint_id,
        nonce: Nonce256::from_bytes([6; 32]),
        expires_at_ms: TimestampMs::new(now() + 60_000),
    };
    let mut response = OwnerConfirmationPendingResult {
        pending: vec![PendingConfirmation {
            request: request.clone(),
            answered: false,
            display: ConfirmationDisplay::PluginSetup(Box::new(plan)),
        }],
    };
    let check =
        |response: &OwnerConfirmationPendingResult,
         offer: &Offer,
         request: &OwnerConfirmationRequest,
         answered| exact_pending(response, &host, offer, request, answered, true);
    assert!(
        !check(&response, offer, &request, false)
            .expect("fresh")
            .answered
    );
    assert!(check(&response, offer, &request, true).is_err());
    response.pending[0].answered = true;
    assert!(
        check(&response, offer, &request, true)
            .expect("answered")
            .answered
    );
    assert!(check(&response, offer, &request, false).is_err());
    let mut other = offer.clone();
    other.params.action_id = action();
    assert!(check(&response, &other, &request, true).is_err());
    let mut changed = request.clone();
    changed.nonce = Nonce256::from_bytes([7; 32]);
    assert!(check(&response, offer, &changed, true).is_err());
    let mut duplicate = response.clone();
    duplicate.pending.push(response.pending[0].clone());
    assert!(check(&duplicate, offer, &request, true).is_err());
    response.pending[0].request.expires_at_ms = TimestampMs::new(0);
    assert!(check(&response, offer, &response.pending[0].request, true).is_err());
    response.pending.clear();
    assert!(check(&response, offer, &request, true).is_err());
}
