use super::*;
use kr_protocol::agent_programs::AgentSetupOffer;
use kr_protocol::catalogue::{
    PluginCapabilityGrant, PluginGrantRequirement as Requirement, PluginSummary,
};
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

#[test]
fn only_an_installed_enabled_agent_whose_program_is_not_found_is_named() {
    let facts = facts();
    let id = facts.packages[0].plugin_id.clone();
    assert!(not_found(&facts).is_empty(), "a found program is not named");
    let mut missing = facts.clone();
    missing.packages[0].program = ProgramLookup::NotFound;
    assert_eq!(not_found(&missing), vec![id]);
    let edits: &[fn(&mut HostAgentProgramsListResult)] = &[
        |f| f.packages[0].program = ProgramLookup::Unknown,
        |f| f.packages[0].installed = false,
        |f| f.packages[0].enabled = false,
        |f| f.packages.push(f.packages[0].clone()),
    ];
    for (index, edit) in edits.iter().enumerate() {
        let mut changed = missing.clone();
        edit(&mut changed);
        assert!(not_found(&changed).is_empty(), "guard {index}");
    }
}

fn attempt() -> Attempt {
    let host = paired();
    let found = offers(&facts(), &host, EnvironmentId::new(kr_ipc::new_uuid()));
    let mut record = Attempt::new(
        &host,
        &found[0],
        Stamp {
            boot: [9; 32],
            elapsed: 200,
            wall: 500,
        },
    )
    .expect("attempt");
    record.decisions = Some(
        hash(&[
            (
                "command_integration.launch",
                Requirement::ConfirmedInstallationGrant,
            ),
            ("terminal.input", Requirement::InstallationGrant),
        ])
        .expect("reviewed decisions"),
    );
    record.digest = Digest256::from_bytes([1; 32]);
    record
}

#[test]
fn a_restart_keeps_one_reservation_and_never_replays_a_spend() {
    let root = tempfile::tempdir().expect("private store");
    let record = attempt();
    let open = || {
        Book::load(
            AttemptStore::open(root.path()).expect("store"),
            record.environment,
        )
    };
    let mut before = open().expect("initial");
    let mut stale = open().expect("other page");
    assert_ne!(record.ask, record.spend);
    before.begin(&record).expect("first");
    assert!(stale.begin(&record).is_err());
    let mut kept = open().expect("restart");
    assert!(kept.begin(&record).is_err());
    let digest = Digest256::from_bytes([7; 32]);
    assert!(
        kept.change(record.ask, Phase::Pending, Phase::Unknown, digest)
            .is_err()
    );
    let spending = kept
        .change(record.spend, Phase::Pending, Phase::Unknown, digest)
        .expect("before write");
    assert_eq!(spending.digest, digest);
    let mut recovered = open().expect("lost reply");
    assert_eq!(recovered.journal.records[0].status, Phase::Unknown);
    assert!(
        recovered
            .change(record.spend, Phase::Pending, Phase::Unknown, digest)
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
        .change(record.spend, Phase::Unknown, Phase::Refused, digest)
        .expect("settled");
    let mut closed = open().expect("restart after refusal");
    let mut fresh = record.clone();
    fresh.ask = action();
    fresh.spend = action();
    closed.begin(&fresh).expect("new decision after refusal");
    assert_eq!(closed.journal.records.len(), 2);
    let earlier = open().expect("first window");
    let mut unrelated = fresh.clone();
    unrelated.ask = action();
    unrelated.spend = action();
    unrelated.host = DeviceId::new(kr_ipc::new_uuid());
    closed.begin(&unrelated).expect("other window");
    earlier
        .close(&fresh, Phase::Refused)
        .expect("close across an unrelated write");
    let closed = open().expect("two windows");
    assert_eq!(closed.journal.records[0].status, Phase::Refused);
    assert_eq!(closed.journal.records[1].status, Phase::Refused);
    assert!(closed.journal.records[2] == unrelated);
    let mut future = closed.journal;
    future.version = 2;
    future.checksum = hash(&(future.version, &future.records)).expect("checksum");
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
        |r| r.device = DeviceId::new(kr_ipc::new_uuid()),
        |r| r.endpoint = paired().host_endpoint_id,
        |r| r.environment = EnvironmentId::new(kr_ipc::new_uuid()),
    ] {
        let mut sibling = next.clone();
        edit(&mut sibling);
        assert!(!old.blocks(&sibling));
    }
    next.born.elapsed += 120_000;
    assert!(!old.blocks(&next));
    old.status = Phase::Unknown;
    assert!(!old.blocks(&next));
    old.status = Phase::Refused;
    next.born = old.born;
    assert!(!old.blocks(&next));
    old.status = Phase::Completed;
    assert!(old.blocks(&next));
    next.release[0] ^= 1;
    assert!(!old.blocks(&next));
    next.release = old.release;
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
        capabilities: [
            ("terminal.input", Requirement::InstallationGrant),
            (
                "command_integration.launch",
                Requirement::ConfirmedInstallationGrant,
            ),
        ]
        .into_iter()
        .map(|(name, requirement)| PluginCapabilityGrant {
            capability: kr_plugin_catalogue::evidence::capability_id(
                serde_json::from_value(serde_json::json!(name)).expect("SDK capability"),
            )
            .expect("capability ID"),
            requirement,
            permitted: true,
            reason: String::new(),
        })
        .collect(),
    }
}

#[test]
fn setup_requires_the_host_capability_namespace_and_version() {
    let record = attempt();
    let mut answer = result(&record);
    assert_eq!(
        record.result(&answer).expect("host grants"),
        Phase::Completed
    );
    answer.capabilities.reverse();
    assert_eq!(
        record.result(&answer).expect("sorted grants"),
        Phase::Completed
    );
    for id in [
        "terminal.input",
        "terminal.input/1",
        "other.terminal.input/1",
        "plugin.terminal.input",
        "plugin.terminal.input/2",
    ] {
        answer.capabilities[1].capability =
            kr_protocol::ids::CapabilityId::new(id).expect("capability ID");
        assert!(record.result(&answer).is_err(), "{id}");
    }
}

#[test]
fn only_the_exact_applied_receipt_resolves_a_lost_setup() {
    let mut record = attempt();
    record.status = Phase::Unknown;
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
    let changes: &[fn(&mut Vec<PluginCapabilityGrant>)] = &[
        Vec::clear,
        |caps| {
            caps.pop();
        },
        |caps| caps.push(caps[0].clone()),
        |caps| caps[1] = caps[0].clone(),
        |caps| caps[0].permitted = false,
        |caps| caps[1].requirement = Requirement::WithinCeiling,
        |caps| {
            caps[0].capability =
                kr_protocol::ids::CapabilityId::new("plugin.terminal.stream/1").expect("capability")
        },
    ];
    for change in changes {
        let mut wrong = result.clone();
        change(&mut wrong.capabilities);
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
        record.apply(&wrong);
        assert_eq!(record.status, Phase::Unknown);
    }
    record.apply(&answer);
    assert_eq!(record.status, Phase::Completed);
    record.status = Phase::Unknown;
    answer.receipt.state = ReceiptState::Rejected;
    record.apply(&answer);
    assert_eq!(record.status, Phase::Refused);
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
    new.device_key_revision = DeviceKeyRevision::new(2);
    assert!(authorised(
        &host,
        device,
        &rights,
        true,
        true,
        std::slice::from_ref(&new)
    ));
    let mut other = new.clone();
    other.host_endpoint_id = paired().host_endpoint_id;
    assert!(!authorised(&host, device, &rights, true, true, &[other]));
    let mut changed = new.clone();
    changed.proposed_grant.expiry = GrantExpiry::At {
        expires_at_ms: TimestampMs::new(now() + 60_000),
    };
    assert!(!authorised(&host, device, &rights, true, true, &[changed]));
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
        selection_digest: Digest256::from_bytes([7; 32]),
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
    let listed = check(&response, offer, &request, false).expect("initial");
    assert!(same_review(&listed, &listed));
    let mut changed = listed.clone();
    changed.host_states_placement_reading = false;
    assert!(!same_review(&changed, &listed));
    let mut changed = listed.clone();
    let Ok(Subject::PluginSetup(plan)) = &mut changed.subject else {
        panic!("setup");
    };
    plan.publisher_id.push('x');
    assert!(!same_review(&changed, &listed));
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

#[test]
fn pending_expires_on_suspend_rollback_of_elapsed_time_or_a_new_boot() {
    let old = attempt();
    let mut next = old.clone();
    next.born.wall = 1;
    next.born.elapsed += 119_999;
    assert!(old.blocks(&next));
    next.born.elapsed += 1;
    assert!(!old.blocks(&next));
    next.born.elapsed = 1;
    assert!(!old.blocks(&next));
    next.born = old.born;
    next.born.boot[0] ^= 1;
    assert!(!old.blocks(&next));
    next.born = old.born;
    next.born.wall += 120_000;
    assert!(!old.blocks(&next));
}

#[test]
fn a_journal_rejects_corruption_crossed_identities_and_invalid_transitions() {
    let root = tempfile::tempdir().expect("store");
    let record = attempt();
    let open = || {
        Book::load(
            AttemptStore::open(root.path()).expect("store"),
            record.environment,
        )
    };
    let mut book = open().expect("first");
    book.begin(&record).expect("pending");
    assert!(
        book.change(
            record.spend,
            Phase::Pending,
            Phase::Completed,
            record.digest
        )
        .is_err()
    );
    let mut crossed = record.clone();
    crossed.ask = action();
    crossed.spend = action();
    book.journal.records.push(crossed);
    assert!(book.save().is_err());
    let second = &mut book.journal.records[1];
    second.host = DeviceId::new(kr_ipc::new_uuid());
    second.spend = record.ask;
    assert!(book.save().is_err());
    book.journal.records.pop();
    book.journal.records[0].ask = record.spend;
    assert!(book.save().is_err());
    book.journal.records[0] = record.clone();
    book.journal.records[0].release = [0; 32];
    assert!(book.save().is_err());
    book.journal.records[0] = record.clone();
    book.journal.records[0].offer = [0; 32];
    assert!(book.save().is_err());
    book.journal.records[0] = record.clone();
    book.journal.records[0].digest = Digest256::from_bytes([0; 32]);
    assert!(book.save().is_err());
    book.journal.records[0] = record.clone();
    book.save().expect("valid");
    assert!(
        Book::load(
            AttemptStore::open(root.path()).expect("store"),
            EnvironmentId::new(kr_ipc::new_uuid())
        )
        .is_err()
    );
    book.journal.records[0].status = Phase::Completed;
    let corrupt = kr_cbor::to_canonical_vec(&book.journal).expect("canonical");
    book.store
        .setup_journal(Some((&book.bytes, &corrupt)))
        .expect("changed bytes");
    assert!(open().is_err());
}

#[test]
fn capacity_never_evicts_an_uncertain_spend() {
    let root = tempfile::tempdir().expect("store");
    let next = attempt();
    let open = || {
        Book::load(
            AttemptStore::open(root.path()).expect("store"),
            next.environment,
        )
    };
    let mut book = open().expect("first");
    for _ in 0..128 {
        let mut old = next.clone();
        old.host = DeviceId::new(kr_ipc::new_uuid());
        old.ask = action();
        old.spend = action();
        old.status = Phase::Unknown;
        book.journal.records.push(old);
    }
    book.save().expect("128 fit");
    book.begin(&next).expect("independent reservation");
    let mut full = open().expect("restart");
    assert_eq!(full.journal.records.len(), LIMIT + 1);
    let mut other = next.clone();
    other.host = DeviceId::new(kr_ipc::new_uuid());
    other.ask = action();
    other.spend = action();
    for _ in LIMIT + 1..=JOURNAL_LIMIT {
        let mut old = next.clone();
        old.ask = action();
        old.spend = action();
        old.status = Phase::Unknown;
        full.journal.records.push(old);
    }
    full.journal.records.remove(LIMIT);
    full.save().expect("full history");
    assert!(full.begin(&other).is_err());
    other.born.wall += RETENTION_MS - 1;
    assert!(full.begin(&other).is_err());
    other.born.wall += 1;
    assert!(full.begin(&other).is_err());
    other.born.elapsed += RETENTION_MS - 1;
    assert!(full.begin(&other).is_err());
    other.born.elapsed += 1;
    let current = other.born;
    other.born.boot[0] ^= 1;
    other.born.elapsed = 1;
    assert!(full.begin(&other).is_err());
    other.born = current;
    full.begin(&other).expect("outside the retention period");
    let kept = open().expect("restart");
    assert_eq!(kept.journal.records.len(), JOURNAL_LIMIT);
    assert_eq!(
        kept.journal
            .records
            .iter()
            .filter(|r| r.status == Phase::Unknown)
            .count(),
        JOURNAL_LIMIT - 1
    );
    assert_eq!(kept.journal.records.last().expect("new").ask, other.ask);
}

#[tokio::test]
async fn a_full_history_progresses_past_stalled_receipts() {
    let desk = Desk::default();
    let mut records = vec![attempt(); JOURNAL_LIMIT];
    for record in &mut records {
        record.status = Phase::Unknown;
        record.ask = action();
        record.spend = action();
    }
    let first = records[0].spend;
    let mut seen = std::collections::BTreeSet::new();
    tokio::time::pause();
    for _ in 0..64 {
        let before = seen.len();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            desk.reconcile(records.iter_mut().collect(), |spend| {
                seen.insert(spend);
                Ok(async move {
                    if spend == first {
                        std::future::pending::<()>().await;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    None
                })
            }),
        )
        .await;
        assert!(matches!(result, Ok(Ok(false))));
        assert_eq!(seen.len(), before + 4);
    }
    assert_eq!(seen.len(), JOURNAL_LIMIT);
    assert!(records.iter().all(|record| record.status == Phase::Unknown));
}

#[tokio::test]
async fn a_replaced_owner_connection_worker_or_visit_is_not_current() {
    let clock = Arc::new(kr_pairing::platform::TestClock::new());
    let env = EnvironmentId::new(kr_ipc::new_uuid());
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let worker = crate::standing::tests::setup_worker(env, session_id, None);
    let scope = Scope {
        request: Request {
            session_id,
            opening: token(),
        },
        worker: Arc::downgrade(&worker),
        host: paired(),
        environment: env,
        link: 4,
        generation: 8,
    };
    let held = &scope.worker;
    assert!(scope.matches(&scope.host, env, 4, 8, held));
    assert!(!scope.matches(&paired(), env, 4, 8, held));
    assert!(!scope.matches(
        &scope.host,
        EnvironmentId::new(kr_ipc::new_uuid()),
        4,
        8,
        held
    ));
    assert!(!scope.matches(&scope.host, env, 5, 8, held));
    assert!(!scope.matches(&scope.host, env, 4, 9, held));
    assert!(!scope.matches(&scope.host, env, 4, 8, &std::sync::Weak::new()));
    let desk = Desk::default();
    let id = token();
    let born = Stamp::read(&*clock);
    *desk.lock() = Some(Visit {
        id: id.clone(),
        scope,
        available: Vec::new(),
        waiting: None,
        born,
        clock: clock.clone(),
        deadline: tokio::time::Instant::now() + LIFE,
        expiry: tokio::spawn(async {}).abort_handle(),
    });
    assert!(desk.current("old").is_err());
    assert!(!desk.permits("old", None));
    desk.cancel(Cancel { visit: token() });
    assert!(desk.permits(&id, Some(born.wall + 10_000)));
    clock.advance(10_000);
    clock.skew_wall_clock(-10_000);
    assert!(!desk.permits(&id, Some(born.wall + 10_000)));
    assert!(desk.current(&id).is_ok());
    clock.advance(110_000);
    assert!(desk.current(&id).is_err());
    assert!(desk.lock().is_none());
}

#[test]
fn a_new_boot_identity_starts_a_persistent_retention_interval() {
    let root = tempfile::tempdir().expect("store");
    let mut old = attempt();
    old.born.elapsed = RETENTION_MS * 2;
    old.status = Phase::Unknown;
    let open = || {
        Book::load(
            AttemptStore::open(root.path()).expect("store"),
            old.environment,
        )
        .expect("journal")
    };
    let mut book = open();
    book.journal.records.push(old.clone());
    book.save().expect("saved unknown");
    let mut now = old.born;
    now.boot[0] ^= 1;
    now.wall += RETENTION_MS * 2;
    now.elapsed += 5;
    assert!(!old.born.retained_for_month(now));
    open().resume_retention(now).expect("relaunch");
    now.elapsed += RETENTION_MS - 1;
    now.wall += RETENTION_MS;
    let mut resumed = open();
    resumed.resume_retention(now).expect("same boot");
    let record = &resumed.journal.records[0];
    assert_eq!(record.status, Phase::Unknown);
    assert_eq!(record.spend, old.spend);
    assert!(!record.born.retained_for_month(now));
    now.elapsed += 1;
    now.wall -= 1;
    assert!(!record.born.retained_for_month(now));
    now.wall += 1;
    assert!(record.born.retained_for_month(now));
    assert!(!old.born.retained_for_month(now));
}
