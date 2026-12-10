//! What this host's own configuration comes out as.

use kr_protocol::desktop::CapabilityInvalidation;
use kr_protocol::hostinfo::configuration::{
    Change, ConfigurationCeilings, ConfigurationDocument, ConfiguredEnrolmentBudgets,
    ConfiguredLimits, DescriptionBudgets, DocumentState, EnrolmentBudgets, ValueEffect,
    ValueSource,
};
use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::scalars::Nullable;

use super::*;
use crate::service::net::platform_proxy::Reading;

/// One edit, applied the way the host applies it, with the lock released before the assertion.
fn edit_once(
    environment: &kr_ipc::paths::EnvironmentPaths,
    change: &Change,
) -> Result<WrittenEdit> {
    apply(environment, change, HardLimits::default())
}

/// One edit, and what the document it wrote owes beyond being written.
///
/// Read from the two documents rather than from the change, because that is what the daemon
/// does: a person editing the same file in a text editor owes the same effects.
fn edit_and_owed(
    environment: &kr_ipc::paths::EnvironmentPaths,
    change: &Change,
) -> Result<(WrittenEdit, configuration::Owed)> {
    let before = kr_worker::config::load(environment).document;
    let edit = edit_once(environment, change)?;
    let after = kr_worker::config::load(environment).document;
    let owed = configuration::owed(before.as_ref(), after.as_ref());
    Ok((edit, owed))
}

/// The report of a host acting on exactly what its document says.
fn reported(environment: &kr_ipc::paths::EnvironmentPaths) -> EffectiveConfiguration {
    effective(
        &Accepted::in_force(open(environment), HardLimits::default()),
        HardLimits::default(),
        WorkerProfile::HeadlessUser,
        ceilings::LimitWorkers::default(),
        &crate::service::net::platform_proxy::Followed::NotFollowed,
    )
}

/// KR-REQ-26.16: an edit is validated, then a revision is applied, then it is written.
#[test]
fn an_edit_applies_one_revision_and_a_refused_edit_applies_none() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();

    let (applied, owed) = edit_and_owed(
        &environment,
        &Change::SleepInhibition(SleepInhibitionSetting::MainsOnly),
    )
    .expect("the owner's choice");
    assert_eq!(applied.revision, 1);
    assert_eq!(applied.effect, ValueEffect::Immediately);
    assert!(!owed.fences_dispatch);
    assert!(owed.invalidated.is_empty());
    assert_eq!(
        sleep_inhibition(&environment),
        SleepInhibitionSetting::MainsOnly
    );
    drop(applied);

    let refused = edit_once(&environment, &Change::SessionLimit(Some(0)))
        .expect_err("a ceiling that admits nothing");
    assert!(
        format!("{refused}").contains("admit no session"),
        "{refused}"
    );
    assert_eq!(
        open(&environment).revision(),
        1,
        "a refused edit applies no revision"
    );
}

/// KR-REQ-26.16: a runtime profile change invalidates evidence and migrates no worker.
#[test]
fn a_profile_change_invalidates_the_evidence_taken_under_the_old_one() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let (applied, owed) = edit_and_owed(
        &environment,
        &Change::WorkerProfile(WorkerProfile::HeadlessUser),
    )
    .expect("the owner's choice");
    assert_eq!(applied.effect, ValueEffect::NewSessionsOnly);
    assert_eq!(
        owed.invalidated,
        vec![CapabilityInvalidation::WorkerProfile]
    );
    assert!(
        !owed.fences_dispatch,
        "a profile is not authority, so nothing is fenced"
    );
    drop(applied);

    // The same profile again is a new revision of the document and no movement at all, so it
    // invalidates nothing: what decides an effect is what changed, not what was asked for.
    let (_applied, owed) = edit_and_owed(
        &environment,
        &Change::WorkerProfile(WorkerProfile::HeadlessUser),
    )
    .expect("the owner's choice again");
    assert!(
        owed.invalidated.is_empty(),
        "a value that did not move invalidates nothing: {owed:?}"
    );
}

/// KR-REQ-26.16: a change that affects authority says so, so dispatch is fenced first.
#[test]
fn a_grant_ceiling_change_fences_dispatch_before_it_is_acknowledged() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let (applied, owed) = edit_and_owed(
        &environment,
        &Change::GrantRights(Some(vec!["session.view".to_owned()])),
    )
    .expect("a ceiling naming a right this build knows");
    assert!(owed.fences_dispatch);
    assert_eq!(applied.effect, ValueEffect::Immediately);
    drop(applied);

    let refused = edit_once(
        &environment,
        &Change::GrantRights(Some(vec!["not.a.right".to_owned()])),
    )
    .expect_err("a name that is not an action right");
    // The name is not repeated: a right a document invented is a name somebody wrote, and a
    // refusal travels into a diagnostic and a support bundle.
    let refused = format!("{refused}");
    assert!(!refused.contains("not.a.right"), "{refused}");
    assert!(
        refused.contains("a configured right ([name withheld, 11 bytes]) is not an action right"),
        "{refused}"
    );
}

/// KR-REQ-26.16: a second writer's revision is not overwritten.
#[test]
fn an_edit_built_on_a_revision_another_writer_moved_is_refused() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let loaded = kr_worker::config::load(&environment);
    let prepared = kr_protocol::hostinfo::configuration::edit(
        &loaded,
        &Change::SleepInhibition(SleepInhibitionSetting::MainsOnly),
    )
    .expect("a valid edit");

    // Another writer gets there first.
    edit_once(&environment, &Change::SessionLimit(Some(4))).expect("the other writer's edit");

    let refused = write(&environment, &prepared).expect_err("the revision moved underneath it");
    assert!(
        format!("{refused}").contains("absent at revision 0")
            && format!("{refused}").contains("loaded at revision 1"),
        "{refused}"
    );
    assert_eq!(
        sleep_inhibition(&environment),
        SleepInhibitionSetting::Off,
        "and the first writer's choice was not applied"
    );
}

/// KR-REQ-26.15: the configured number applies, and a resource limit narrows it when one exists.
///
/// Section 2 makes 128 the default admission and says the owner configures it, so a number above
/// 128 is the owner's choice rather than something to refuse. What narrows it is what this machine
/// can actually run, and this host establishes no such limit yet: with none established the
/// owner's number stands, and with one established a larger number is refused.
#[test]
fn the_configured_session_number_is_narrowed_only_by_a_resource_limit() {
    let unmeasured = HardLimits::default();
    assert_eq!(unmeasured.sessions_per_environment, None);

    let none_chosen = ConfigurationCeilings::default();
    let ceiling = ceilings::session_limit(&none_chosen, unmeasured);
    assert_eq!(ceiling.configured, None);
    assert_eq!(
        ceiling.value,
        kr_protocol::limits::DEFAULT_MAX_SESSIONS_PER_ENVIRONMENT as u64,
        "the product default is the bottom rung"
    );

    let raised = ConfigurationCeilings {
        session_limit: Nullable::some(512),
        ..ConfigurationCeilings::default()
    };
    let ceiling = ceilings::session_limit(&raised, unmeasured);
    assert_eq!(
        ceiling.value, 512,
        "the owner's own number, with nothing to narrow it"
    );
    assert!(!ceiling.refused);

    let measured = HardLimits {
        sessions_per_environment: Some(64),
        ..HardLimits::default()
    };
    let ceiling = ceilings::session_limit(&raised, measured);
    assert_eq!(ceiling.value, 64);
    assert!(
        ceiling.refused,
        "asking for more than the machine allows raises nothing"
    );
    assert!(ceiling.narrowed_by.is_some());

    let lowered = ConfigurationCeilings {
        session_limit: Nullable::some(8),
        ..ConfigurationCeilings::default()
    };
    assert_eq!(ceilings::session_limit(&lowered, measured).value, 8);
}

/// KR-REQ-26.15: an edit the intersection would refuse is refused before it is written.
#[test]
fn an_edit_the_intersection_would_refuse_leaves_the_document_alone() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    apply(
        &environment,
        &Change::SessionLimit(Some(3)),
        HardLimits::default(),
    )
    .expect("the owner's number");

    let measured = HardLimits {
        sessions_per_environment: Some(4),
        ..HardLimits::default()
    };
    let refused = apply(&environment, &Change::SessionLimit(Some(512)), measured)
        .expect_err("more than this machine allows");
    assert!(
        format!("{refused}").contains("more permissive"),
        "{refused}"
    );
    let resolver = open(&environment);
    assert_eq!(resolver.revision(), 1, "a refused edit applies no revision");
    assert_eq!(
        session_limit_in_force(&resolver, measured),
        Some(3),
        "and the number the owner accepted is still the one in force"
    );
}

const GIB: u64 = 1 << 30;

/// A machine with `physical` bytes of memory and nothing else established.
fn machine_with(physical: u64) -> HardLimits {
    HardLimits {
        physical_memory_bytes: Some(physical),
        ..HardLimits::default()
    }
}

/// The ceilings of a document that chose these two description budgets.
fn choosing(ceiling: Option<u64>, reserve: Option<u64>) -> ConfigurationCeilings {
    ConfigurationCeilings {
        description_budgets: Some(DescriptionBudgets {
            process_memory_bytes: Nullable(ceiling),
            reserve_bytes: Nullable(reserve),
        }),
        ..ConfigurationCeilings::default()
    }
}

/// KR-REQ-22.10: both description budgets are intersected like every ceiling. The owner's ceiling
/// applies when it is not above the 4 GiB section 22 fixes; the owner's reserve applies when it is
/// not below the larger of 1 GiB and a fifth of this machine's memory. A value the host cannot
/// honour is reported refused with what is in force, and is never the number in force.
#[test]
fn the_description_budgets_are_intersected_with_the_defaults_and_this_machines_floor() {
    let machine = machine_with(32 * GIB);
    let floor = 32 * GIB / 5;

    // Nothing chosen: the defaults section 22 fixes, and nothing configured.
    let unset = ceilings::description_budgets(&ConfigurationCeilings::default(), machine);
    assert_eq!(unset.process_memory.configured, None);
    assert_eq!(unset.process_memory.value, 4 * GIB);
    assert!(!unset.process_memory.refused);
    assert_eq!(unset.reserve.configured, None);
    assert_eq!(unset.reserve.value, floor);
    assert!(!unset.reserve.refused);

    // A stricter ceiling and a stricter reserve are the owner's, and nothing narrows them.
    let strict = ceilings::description_budgets(&choosing(Some(2 * GIB), Some(8 * GIB)), machine);
    assert_eq!(strict.process_memory.configured, Some(2 * GIB));
    assert_eq!(strict.process_memory.value, 2 * GIB);
    assert_eq!(strict.reserve.configured, Some(8 * GIB));
    assert_eq!(strict.reserve.value, 8 * GIB);
    assert!(!strict.process_memory.refused && !strict.reserve.refused);
    assert!(strict.process_memory.narrowed_by.is_none() && strict.reserve.narrowed_by.is_none());

    // A ceiling of 0 and one above 4 GiB are refused, and 4 GiB stays in force.
    for asked in [0, 4 * GIB + 1] {
        let refused = ceilings::description_budgets(&choosing(Some(asked), None), machine);
        assert_eq!(refused.process_memory.configured, Some(asked));
        assert_eq!(refused.process_memory.value, 4 * GIB, "{asked}");
        assert!(refused.process_memory.refused, "{asked}");
        assert_eq!(
            refused
                .process_memory
                .narrowed_by
                .expect("says why")
                .render(),
            "the description process's memory ceiling is more than 0 and at most 4 GiB"
        );
    }

    // A reserve between 1 GiB and this machine's floor is more permissive than the floor: refused,
    // with the floor in force, never the number the document wrote.
    let between = ceilings::description_budgets(&choosing(None, Some(2 * GIB)), machine);
    assert_eq!(between.reserve.configured, Some(2 * GIB));
    assert_eq!(between.reserve.value, floor);
    assert!(between.reserve.refused);
    let why = between.reserve.narrowed_by.expect("says why").render();
    assert!(why.contains(&floor.to_string()), "{why}");

    // A reserve below the fixed 1 GiB is refused with the sentence of the rule.
    let below = ceilings::description_budgets(&choosing(None, Some(GIB - 1)), machine);
    assert_eq!(below.reserve.value, floor);
    assert!(below.reserve.refused);
    assert_eq!(
        below.reserve.narrowed_by.expect("says why").render(),
        "the description reserve is at least 1 GiB"
    );

    // On a small machine the floor is the fixed 1 GiB, and 1 GiB is the owner's own number.
    let small = ceilings::description_budgets(&choosing(None, Some(GIB)), machine_with(2 * GIB));
    assert_eq!(small.reserve.value, GIB);
    assert!(!small.reserve.refused);

    // Where this host does not know its memory, the floor it can state is the fixed part.
    let unknown = ceilings::description_budgets(&choosing(None, Some(GIB)), HardLimits::default());
    assert_eq!(unknown.reserve.value, GIB);
    assert!(!unknown.reserve.refused);
}

/// KR-REQ-22.10: the report lists both budgets with what the document asked for, what is in force,
/// where it came from and what narrowed it; a hand-written reserve below the floor is shown
/// refused, with the floor in force.
#[test]
fn the_description_budgets_are_reported_with_their_source_and_what_narrowed_them() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let machine = machine_with(32 * GIB);
    let floor = 32 * GIB / 5;
    let row = |report: &EffectiveConfiguration, key: &str| {
        report
            .ceilings
            .iter()
            .find(|ceiling| ceiling.key == key)
            .unwrap_or_else(|| panic!("the report has a {key} ceiling"))
            .clone()
    };
    let report_on = |limits: HardLimits| {
        effective(
            &Accepted::in_force(open(&environment), limits),
            limits,
            WorkerProfile::HeadlessUser,
            ceilings::LimitWorkers::default(),
            &crate::service::net::platform_proxy::Followed::NotFollowed,
        )
    };

    // Nothing chosen: the defaults, from the product.
    let report = report_on(machine);
    let ceiling = row(&report, "description_budgets.process_memory_bytes");
    assert_eq!(ceiling.value.render(), (4 * GIB).to_string());
    assert!(!ceiling.configured.is_present());
    assert_eq!(ceiling.source, ValueSource::Default);
    assert!(!ceiling.refused);
    let reserve = row(&report, "description_budgets.reserve_bytes");
    assert_eq!(reserve.value.render(), floor.to_string());
    assert_eq!(reserve.source, ValueSource::Default);

    // Chosen through the edit: the owner's numbers, from the host configuration, in force at once.
    apply(
        &environment,
        &Change::DescriptionBudgets(Some(DescriptionBudgets {
            process_memory_bytes: Nullable::some(2 * GIB),
            reserve_bytes: Nullable::some(8 * GIB),
        })),
        machine,
    )
    .expect("the owner's choice");
    let report = report_on(machine);
    let ceiling = row(&report, "description_budgets.process_memory_bytes");
    assert_eq!(ceiling.value.render(), (2 * GIB).to_string());
    assert_eq!(
        ceiling
            .configured
            .as_ref()
            .map(|asked| asked.clone().render()),
        Some((2 * GIB).to_string())
    );
    assert_eq!(ceiling.source, ValueSource::HostConfiguration);
    assert_eq!(ceiling.effect, ValueEffect::Immediately);
    assert!(ceiling.origin.is_present(), "and it says which document");
    assert!(!ceiling.refused);
    let reserve = row(&report, "description_budgets.reserve_bytes");
    assert_eq!(reserve.value.render(), (8 * GIB).to_string());
    assert_eq!(reserve.source, ValueSource::HostConfiguration);

    // Written by hand below this machine's floor: refused, and the floor is what is in force.
    let by_hand = ConfigurationDocument {
        ceilings: choosing(None, Some(2 * GIB)),
        ..ConfigurationDocument::empty()
    };
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&environment),
        configuration::contents(&by_hand).as_bytes(),
    )
    .expect("writes the document");
    let report = report_on(machine);
    let reserve = row(&report, "description_budgets.reserve_bytes");
    assert_eq!(
        reserve
            .configured
            .as_ref()
            .map(|asked| asked.clone().render()),
        Some((2 * GIB).to_string())
    );
    assert_eq!(
        reserve.value.render(),
        floor.to_string(),
        "never shown as in force"
    );
    assert!(reserve.refused);
    assert!(reserve.narrowed_by.is_present());
    assert_eq!(reserve.source, ValueSource::HostConfiguration);
    let ceiling = row(&report, "description_budgets.process_memory_bytes");
    assert_eq!(
        ceiling.source,
        ValueSource::Default,
        "the ceiling was not chosen"
    );
}

/// KR-REQ-22.10: an edit that names a reserve below this machine's floor is refused before it is
/// written, as an edit above a machine's session limit is, and says what the floor is; one the
/// machine can honour is written.
#[test]
fn a_reserve_below_this_machines_floor_is_refused_at_the_edit() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let machine = machine_with(32 * GIB);
    let floor = 32 * GIB / 5;

    let refused = apply(
        &environment,
        &Change::DescriptionBudgets(Some(DescriptionBudgets {
            process_memory_bytes: Nullable::null(),
            reserve_bytes: Nullable::some(2 * GIB),
        })),
        machine,
    )
    .expect_err("less than this machine keeps free");
    let said = format!("{refused}");
    assert!(said.contains(&floor.to_string()), "{said}");
    assert!(said.contains("the description reserve"), "{said}");
    assert_eq!(
        open(&environment).revision(),
        0,
        "a refused edit applies no revision"
    );

    let applied = apply(
        &environment,
        &Change::DescriptionBudgets(Some(DescriptionBudgets {
            process_memory_bytes: Nullable::null(),
            reserve_bytes: Nullable::some(8 * GIB),
        })),
        machine,
    )
    .expect("a reserve this machine can honour");
    assert_eq!(applied.revision, 1);
}

/// KR-REQ-22.10: every ceiling the report names carries a key that prints as itself, as the push
/// row's key does: `kr doctor` and an export print a term that is not a known one as its class and
/// length, and the owner could not tell which setting a row is about. The two description rows
/// are among them.
#[test]
fn every_ceiling_key_of_the_report_prints_as_itself() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let machine = machine_with(32 * GIB);
    let report = effective(
        &Accepted::in_force(open(&environment), machine),
        machine,
        WorkerProfile::HeadlessUser,
        ceilings::LimitWorkers::default(),
        &crate::service::net::platform_proxy::Followed::NotFollowed,
    );
    for key in [
        "description_budgets.process_memory_bytes",
        "description_budgets.reserve_bytes",
    ] {
        assert!(
            report.ceilings.iter().any(|ceiling| ceiling.key == key),
            "the report has a {key} ceiling"
        );
    }
    for ceiling in &report.ceilings {
        assert!(
            kr_protocol::hostinfo::configuration::is_known_term(&ceiling.key),
            "the ceiling {} would print as its class and length",
            ceiling.key
        );
    }
}

/// KR-REQ-22.10: a reserve the document already holds that is below this machine's floor does not
/// block the owner's other edits: the budgets are refused only for an edit that changes them, and
/// the refusal names the reserve. The owner can turn descriptions off on a machine whose memory
/// came to make the reserve they wrote the lesser of the two.
#[test]
fn a_reserve_below_this_machines_floor_does_not_block_an_edit_of_another_setting() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let reserve = |bytes: u64| {
        Change::DescriptionBudgets(Some(DescriptionBudgets {
            process_memory_bytes: Nullable::null(),
            reserve_bytes: Nullable::some(bytes),
        }))
    };
    // Written where this reserve was honoured: the floor of an 8 GiB machine is a fifth of it.
    drop(apply(&environment, &reserve(2 * GIB), machine_with(8 * GIB)).expect("honoured here"));

    let bigger = machine_with(32 * GIB);
    let turned_off = match apply(
        &environment,
        &Change::Descriptions {
            enabled: Some(false),
            on_battery: None,
        },
        bigger,
    ) {
        Ok(written) => written,
        Err(refused) => {
            panic!("an edit that leaves the budgets as they are was refused: {refused}")
        }
    };
    assert_eq!(turned_off.revision, 2);
    drop(turned_off);
    let held = open(&environment).ceilings().description_budgets;
    assert_eq!(
        held.map(|budgets| budgets.reserve_bytes),
        Some(Nullable::some(2 * GIB)),
        "the reserve the owner wrote is still the one the document holds"
    );

    // The edit that changes the reserve is the one that is refused, and it says which budget.
    let refused = apply(&environment, &reserve(3 * GIB), bigger)
        .expect_err("a reserve below this machine's floor, newly asked for");
    let said = format!("{refused}");
    assert!(
        said.contains("the description reserve is less than the 6871947673 bytes"),
        "{said}"
    );
    assert_eq!(open(&environment).revision(), 2, "and nothing was written");
}

/// KR-REQ-26.15: a payload budget above the default without the explicit setting is refused.
#[test]
fn an_enrolment_budget_above_the_default_needs_the_explicit_setting() {
    let mut budgets = ConfiguredEnrolmentBudgets {
        cached_payload_bytes: Nullable::some(8 * 1024 * 1024 * 1024),
        ..ConfiguredEnrolmentBudgets::default()
    };
    let asked = ConfigurationCeilings {
        enrolment: Nullable::some(budgets),
        ..ConfigurationCeilings::default()
    };
    let ceiling = ceilings::enrolment(&asked);
    assert!(ceiling.refused);
    assert_eq!(
        ceiling.value.cached_payload_bytes,
        EnrolmentBudgets::default().cached_payload_bytes
    );
    assert_eq!(
        catalogue::budgets(&asked).cached_payload_bytes,
        EnrolmentBudgets::default().cached_payload_bytes,
        "and the catalogue reads what is in force, not what was asked for"
    );

    budgets.full_offline_mirror = Nullable::some(true);
    let chosen = ConfigurationCeilings {
        enrolment: Nullable::some(budgets),
        ..ConfigurationCeilings::default()
    };
    let ceiling = ceilings::enrolment(&chosen);
    assert!(!ceiling.refused);
    assert_eq!(ceiling.value.cached_payload_bytes, 8 * 1024 * 1024 * 1024);
}

/// KR-REQ-26.15: the rights ceiling narrows what the grant intersection already allowed.
#[test]
fn a_configured_right_the_grant_does_not_carry_adds_nothing() {
    use kr_protocol::rights::ActionRight;

    let ceilings = ConfigurationCeilings {
        grant_rights: Nullable::some(vec![
            ActionRight::SessionView.as_str().to_owned(),
            ActionRight::SessionCreate.as_str().to_owned(),
        ]),
        ..ConfigurationCeilings::default()
    };
    let configured = ceilings::configured_rights(&ceilings).expect("a configured ceiling");
    assert!(configured.contains(&ActionRight::SessionView));
    assert!(configured.contains(&ActionRight::SessionCreate));
    assert!(!configured.contains(&ActionRight::HostManage));

    let unknown = ConfigurationCeilings {
        grant_rights: Nullable::some(vec!["not.a.right".to_owned()]),
        ..ConfigurationCeilings::default()
    };
    let configured = ceilings::configured_rights(&unknown).expect("a ceiling naming nothing known");
    assert!(
        configured.is_empty(),
        "an unfamiliar name never widens a ceiling"
    );
}

/// KR-REQ-26.13 and 01.23: the report names each value, its source and where it came from.
#[test]
fn the_effective_report_names_every_value_its_source_and_its_effect() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    edit_once(
        &environment,
        &Change::SleepInhibition(SleepInhibitionSetting::BatteryToo),
    )
    .expect("the owner's choice");

    let report = reported(&environment);
    assert_eq!(report.schema_version.get(), configuration::VERSION);
    assert_eq!(report.revision.get(), 1);
    assert_eq!(report.status.state, DocumentState::Loaded);
    assert_eq!(report.precedence.len(), 4);
    assert_eq!(report.overrides.len(), 2);
    assert_eq!(
        report.values.len(),
        7 + configuration::SELECTIONS.len() + 2 + 1 + 2 + 1,
        "five preferences, two locations, every selection read at the next start, the two \
         settings for descriptions, the agents the document names an ownership for, the two \
         rows of the automation section and the push gateways"
    );
    for (row, selection) in report.values[7..].iter().zip(configuration::SELECTIONS) {
        assert_eq!(row.key, selection.key);
        assert_eq!(row.effect, ValueEffect::NextStart);
        assert_eq!(
            row.source,
            kr_protocol::hostinfo::configuration::ValueSource::Default,
            "{} is not in this document",
            row.key
        );
    }

    let power = report
        .values
        .iter()
        .find(|value| value.key == "sleep_inhibition")
        .expect("the sleep policy");
    assert_eq!(power.value(), "battery_too");
    assert_eq!(
        power.source,
        kr_protocol::hostinfo::configuration::ValueSource::HostConfiguration
    );
    assert_eq!(power.effect, ValueEffect::Immediately);
    assert!(power.origin.is_present(), "and it says which document");

    let profile = report
        .values
        .iter()
        .find(|value| value.key == "worker_profile")
        .expect("the execution context");
    assert_eq!(profile.effect, ValueEffect::NewSessionsOnly);

    assert_eq!(
        secret_line(&report).render(),
        "no secure-store references are configured"
    );
}

/// KR-REQ-26.13: the two settings an owner has for descriptions are in the effective report with
/// their source, and they apply as soon as they are written.
///
/// The daemon acts on them through the same resolver the report reads, so the rows and the
/// settings it uses cannot differ.
#[test]
fn the_descriptions_settings_are_reported_with_their_source_and_apply_at_once() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();

    let row = |report: &EffectiveConfiguration, key: &str| {
        report
            .values
            .iter()
            .find(|value| value.key == key)
            .unwrap_or_else(|| panic!("the report has a {key} row"))
            .clone()
    };

    // Nothing chosen: descriptions are on and inference on battery is off, as the product
    // default, and the report says it is the default.
    let report = reported(&environment);
    let enabled = row(&report, "descriptions.enabled");
    assert_eq!(enabled.value(), "true");
    assert_eq!(enabled.source, ValueSource::Default);
    assert_eq!(enabled.effect, ValueEffect::Immediately);
    let on_battery = row(&report, "descriptions.on_battery");
    assert_eq!(on_battery.value(), "false");
    assert_eq!(on_battery.source, ValueSource::Default);
    assert_eq!(on_battery.effect, ValueEffect::Immediately);
    let settings = open(&environment).description_settings();
    assert!(settings.enabled && !settings.on_battery);

    // The owner turns descriptions off and leaves the other setting alone.
    let (applied, _) = edit_and_owed(
        &environment,
        &Change::Descriptions {
            enabled: Some(false),
            on_battery: None,
        },
    )
    .expect("the owner's choice");
    assert_eq!(applied.effect, ValueEffect::Immediately);
    // An applied edit holds the writers' lock until it is dropped.
    drop(applied);
    let report = reported(&environment);
    let enabled = row(&report, "descriptions.enabled");
    assert_eq!(enabled.value(), "false");
    assert_eq!(enabled.source, ValueSource::HostConfiguration);
    assert!(enabled.origin.is_present(), "and it says which document");
    let on_battery = row(&report, "descriptions.on_battery");
    assert_eq!(on_battery.value(), "false");
    assert_eq!(
        on_battery.source,
        ValueSource::Default,
        "the setting the edit did not name is still the default"
    );
    let settings = open(&environment).description_settings();
    assert!(
        !settings.enabled,
        "and what the daemon acts on is what the report says"
    );

    // Choosing the default value is still a choice: the row names the document.
    edit_once(
        &environment,
        &Change::Descriptions {
            enabled: None,
            on_battery: Some(false),
        },
    )
    .expect("the owner's second choice");
    let on_battery = row(&reported(&environment), "descriptions.on_battery");
    assert_eq!(on_battery.value(), "false");
    assert_eq!(on_battery.source, ValueSource::HostConfiguration);
}

/// KR-REQ-26.13: a document the host cannot use turns descriptions off, and the report says what
/// the host is acting on.
#[test]
fn an_unusable_document_reports_descriptions_off_and_the_daemon_acts_on_that() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&environment),
        br#"{"version": 3, "revision": 1, "descriptions": {"enabled": "yes"}}"#,
    )
    .expect("writes a document that does not validate");

    let report = reported(&environment);
    assert_ne!(report.status.state, DocumentState::Loaded);
    for key in ["descriptions.enabled", "descriptions.on_battery"] {
        let row = report
            .values
            .iter()
            .find(|value| value.key == key)
            .unwrap_or_else(|| panic!("the report has a {key} row"));
        assert_eq!(
            row.value(),
            "false",
            "{key} is off while the host fails closed"
        );
        assert_eq!(row.source, ValueSource::Default, "{key}");
        assert_eq!(row.effect, ValueEffect::Immediately, "{key}");
    }
    let settings = open(&environment).description_settings();
    assert!(
        !settings.enabled && !settings.on_battery,
        "the daemon fails closed: on is wider than anything the owner could have chosen"
    );
}

/// KR-REQ-26.13: the shell mode a session is created in resolves in section 26's order, with no
/// profile rung while no profile carries one: the request, then the per-user host configuration,
/// then the product default, which is the managed shell. The report names the mode in force with
/// the rung it came from, for sessions created afterwards.
#[test]
fn the_shell_mode_in_force_is_the_requests_then_the_hosts_choice_then_the_managed_shell() {
    use kr_protocol::session::ShellMode;

    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let row = |report: &EffectiveConfiguration| {
        report
            .values
            .iter()
            .find(|value| value.key == "shell.mode")
            .expect("the report has a shell.mode row")
            .clone()
    };

    // Nothing chosen: the product default, and a request still outranks it.
    let resolver = open(&environment);
    let in_force = resolver.shell_mode(None);
    assert_eq!(in_force.value, ShellMode::Managed);
    assert_eq!(in_force.source, ValueSource::Default);
    let asked = resolver.shell_mode(Some(ShellMode::NativeCompat));
    assert_eq!(asked.value, ShellMode::NativeCompat);
    assert_eq!(asked.source, ValueSource::Request);
    let report = row(&reported(&environment));
    assert_eq!(report.value(), "managed");
    assert_eq!(report.source, ValueSource::Default);
    assert_eq!(report.effect, ValueEffect::NewSessionsOnly);

    // The owner chooses a stock shell for the sessions that name no mode.
    let (applied, _) = edit_and_owed(
        &environment,
        &Change::ShellMode(Some(ShellMode::NativeCompat)),
    )
    .expect("the owner's choice");
    assert_eq!(applied.effect, ValueEffect::NewSessionsOnly);
    drop(applied);
    let resolver = open(&environment);
    let in_force = resolver.shell_mode(None);
    assert_eq!(in_force.value, ShellMode::NativeCompat);
    assert_eq!(in_force.source, ValueSource::HostConfiguration);
    assert_eq!(
        in_force.origin.as_deref(),
        Some(
            kr_worker::config::document_path(&environment)
                .display()
                .to_string()
                .as_str()
        ),
        "and it says which document"
    );
    let report = row(&reported(&environment));
    assert_eq!(report.value(), "native_compat");
    assert_eq!(report.source, ValueSource::HostConfiguration);
    // A request for the managed shell outranks the host's choice, as the other way round.
    let asked = resolver.shell_mode(Some(ShellMode::Managed));
    assert_eq!(asked.value, ShellMode::Managed);
    assert_eq!(asked.source, ValueSource::Request);
}

/// KR-REQ-01.23: the configuration's diagnostics report the document, the order and the ceilings.
#[test]
fn the_diagnostics_report_the_document_the_order_the_overrides_and_the_ceilings() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let report = reported(&environment);
    let produced = checks(&report);
    let ids: Vec<&str> = produced.iter().map(|check| check.id()).collect();
    assert_eq!(
        ids,
        vec![
            "configuration-document",
            "configuration-in-force",
            "configuration-precedence",
            "configuration-overrides",
            "configuration-ceilings",
        ]
    );
    for check in &produced {
        assert!(!check.evidence().is_empty(), "{} has evidence", check.id());
    }
    let by_id = |id: &str| {
        produced
            .iter()
            .find(|check| check.id() == id)
            .unwrap_or_else(|| panic!("the {id} check"))
    };
    let precedence = by_id("configuration-precedence");
    assert!(
        precedence.detail().contains("explicit request"),
        "{precedence:?}"
    );
    assert!(
        precedence.detail().contains("product default"),
        "{precedence:?}"
    );
    let overrides = by_id("configuration-overrides");
    assert!(overrides.detail().contains("KR_STATE_DIR"), "{overrides:?}");
    assert!(
        overrides
            .detail()
            .contains("No other inherited variable takes part in the precedence"),
        "{overrides:?}"
    );
    assert!(
        overrides.detail().contains("This build also reads"),
        "and it says what this build reads outside the precedence: {overrides:?}"
    );
    // KR-REQ-26.14: the certificate store variables other programs read are named whether or not
    // they are set, with where an authority given only through them has to go.
    for variable in configuration::CERTIFICATE_STORE_VARIABLES {
        assert!(overrides.detail().contains(variable), "{overrides:?}");
    }
    assert!(
        overrides
            .detail()
            .contains("until it is installed in the system store"),
        "{overrides:?}"
    );
    // The endpoint's relays and discovery servers are verified against other anchors, and the
    // sentence says which rather than claiming the system store for them.
    assert!(
        overrides.detail().contains("network.relay_trust_anchors"),
        "{overrides:?}"
    );
}

/// KR-REQ-26.13: a stale `power.json` is reported in one line and never read.
#[test]
fn a_stale_power_document_is_reported_by_the_document_check() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    kr_ipc::paths::write_owner_only_file(
        &environment
            .state_dir()
            .join(configuration::SUPERSEDED_FILE_NAME),
        br#"{"version": 1, "sleep_inhibition": "battery_too"}"#,
    )
    .expect("writes the superseded document");

    let report = reported(&environment);
    assert_eq!(report.stale_documents.len(), 1);
    let document = &checks(&report)[0];
    assert!(
        document.detail().contains("no longer reads"),
        "{document:?}"
    );
    assert_eq!(
        sleep_inhibition(&environment),
        SleepInhibitionSetting::Off,
        "and the choice it carried has no effect"
    );
}

/// KR-REQ-11.05 seam: the catalogue check answers NotApplicable while nothing populates it.
#[test]
fn the_catalogue_check_is_not_applicable_until_a_catalogue_registers_evidence() {
    let check = catalogue::check(None, EnrolmentBudgets::default());
    assert_eq!(check.id(), catalogue::CHECK_ID);
    assert_eq!(check.status, DoctorStatus::NotApplicable);
    assert_eq!(check.detail(), catalogue::NOT_SYNCHRONISED);
    assert!(catalogue::capabilities(None).is_empty());

    #[derive(Debug)]
    struct Synchronised;
    impl catalogue::CatalogueEvidence for Synchronised {
        fn repositories(&self) -> Vec<catalogue::RepositoryEvidence> {
            vec![catalogue::RepositoryEvidence {
                name: "official".to_owned(),
                generation: 7,
                metadata_bytes: 1024,
                metadata_entries: 12,
                cached_payload_bytes: 2048,
                capabilities: Vec::new(),
                detail: "activated".to_owned(),
                degraded: false,
                tester_not_trusted: false,
                index_unread: false,
                tester: false,
                seed_updates: false,
            }]
        }
    }
    let check = catalogue::check(Some(&Synchronised), EnrolmentBudgets::default());
    assert_eq!(check.status, DoctorStatus::Ok);
    assert!(
        check
            .detail()
            .contains("[name withheld, 8 bytes] generation 7"),
        "a repository's own name comes from the catalogue: {check:?}"
    );
    assert!(
        check
            .detail()
            .contains(&EnrolmentBudgets::default().metadata_bytes.to_string()),
        "the budgets in force are what it reports against: {check:?}"
    );
}

/// What the workers said they would not read or bind is named in the catalogue check as a
/// warning, its words withheld as the workers' own, whatever the repositories say.
#[test]
fn the_catalogue_check_names_what_the_workers_refused_as_a_warning() {
    #[derive(Debug)]
    struct Refused;
    impl catalogue::CatalogueEvidence for Refused {
        fn repositories(&self) -> Vec<catalogue::RepositoryEvidence> {
            vec![catalogue::RepositoryEvidence {
                name: "official".to_owned(),
                generation: 7,
                metadata_bytes: 1024,
                metadata_entries: 12,
                cached_payload_bytes: 2048,
                capabilities: Vec::new(),
                detail: "activated".to_owned(),
                degraded: false,
                tester_not_trusted: false,
                index_unread: false,
                tester: false,
                seed_updates: false,
            }]
        }

        fn warnings(&self) -> Vec<String> {
            vec!["session 1: a package does not pass the package check".to_owned()]
        }
    }
    let check = catalogue::check(Some(&Refused), EnrolmentBudgets::default());
    assert_eq!(check.status, DoctorStatus::Warning);
    assert!(
        check.detail().contains("generation 7") && check.detail().contains("withheld"),
        "{check:?}"
    );
    assert!(
        !check.detail().contains("package check"),
        "the workers' words are withheld: {check:?}"
    );
}

/// The catalogue check advises no repair that cannot work for the catalogue it speaks of while an
/// index cannot be read: an install reads the index, so it is not advised; a repository sync that
/// writes the index document again is, for a catalogue that allows one; and for the tester
/// catalogue, whose sync is refused, the advice says that this build cannot repair it and that an
/// update of the host to a newer build does, where the seed manages the catalogue and nothing pins
/// it. For one the owner enrolled with a root that names a tester key, and for a pinned one, an
/// update repairs nothing, and the advice does not say that it does.
#[test]
fn the_catalogue_check_advises_only_a_repair_that_can_work_for_an_index_that_cannot_be_read() {
    #[derive(Debug)]
    struct Unread {
        tester: bool,
        seed_updates: bool,
    }
    impl catalogue::CatalogueEvidence for Unread {
        fn repositories(&self) -> Vec<catalogue::RepositoryEvidence> {
            vec![catalogue::RepositoryEvidence {
                name: "official".to_owned(),
                generation: 7,
                metadata_bytes: 1024,
                metadata_entries: 12,
                cached_payload_bytes: 2048,
                capabilities: Vec::new(),
                detail: "activated".to_owned(),
                degraded: false,
                tester_not_trusted: false,
                index_unread: true,
                tester: self.tester,
                seed_updates: self.seed_updates,
            }]
        }

        fn warnings(&self) -> Vec<String> {
            vec!["a catalogue whose index cannot be read".to_owned()]
        }
    }
    let advised = |tester, seed_updates| {
        let check = catalogue::check(
            Some(&Unread {
                tester,
                seed_updates,
            }),
            EnrolmentBudgets::default(),
        );
        assert_eq!(check.status, DoctorStatus::Warning);
        check.remedy().expect("a degraded check advises").to_owned()
    };

    let advice = advised(false, false);
    assert!(
        advice.contains("`kr plugin repo sync <catalogue>`")
            && !advice.contains("install the package again"),
        "{advice}"
    );
    let advice = advised(true, true);
    assert!(
        advice.contains("this build cannot repair it")
            && advice.contains("an update of this host to a newer build")
            && !advice.contains("sync")
            && !advice.contains("Synchronise")
            && !advice.contains("install the package again"),
        "{advice}"
    );
    // The owner's own enrolment whose root names a tester key, and a pinned one: the seed leaves
    // each as it is, so no update is promised.
    let advice = advised(true, false);
    assert!(
        advice.contains("neither this build nor an update of this host repairs it")
            && !advice.contains("an update of this host to a newer build")
            && !advice.contains("sync")
            && !advice.contains("install the package again"),
        "{advice}"
    );
}

/// The enrolment budgets in force follow the rule the session number follows: a document this
/// host loaded decides them; one that is absent, of a version this build does not know, or invalid
/// decides nothing, so no budget from a document the daemon did not accept is ever in force.
#[test]
fn only_a_loaded_document_puts_enrolment_budgets_in_force() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    assert_eq!(
        catalogue::budgets_in_force(&open(&environment)),
        None,
        "no document decides nothing"
    );

    let lowered = ConfiguredEnrolmentBudgets {
        metadata_bytes: Nullable::some(1024 * 1024),
        ..ConfiguredEnrolmentBudgets::default()
    };
    edit_once(&environment, &Change::Enrolment(lowered)).expect("the owner's budget");
    let loaded = catalogue::budgets_in_force(&open(&environment)).expect("a loaded document");
    assert_eq!(loaded.metadata_bytes, 1024 * 1024);

    let path = kr_worker::config::document_path(&environment);
    let mut invalid: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("the document")).expect("json");
    invalid["not_a_member"] = serde_json::json!(1);
    std::fs::write(&path, serde_json::to_vec(&invalid).expect("json")).expect("written");
    assert_eq!(
        catalogue::budgets_in_force(&open(&environment)),
        None,
        "an invalid document decides nothing"
    );

    std::fs::write(&path, br#"{"version": 8, "preferences": {}}"#).expect("written");
    assert_eq!(
        catalogue::budgets_in_force(&open(&environment)),
        None,
        "a version this build does not know decides nothing"
    );
}

/// KR-REQ-26.13: a document this build cannot use is never rewritten by an edit.
#[test]
fn an_edit_refuses_a_document_at_a_version_this_build_does_not_know() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let path = kr_worker::config::document_path(&environment);
    let written = br#"{"version": 8, "preferences": {}}"#;
    kr_ipc::paths::write_owner_only_file(&path, written).expect("writes the document");

    let refused = edit_once(
        &environment,
        &Change::SleepInhibition(SleepInhibitionSetting::MainsOnly),
    )
    .expect_err("a document this build must not rewrite");
    assert!(format!("{refused}").contains("version 8"), "{refused}");
    assert_eq!(
        std::fs::read(&path).expect("still there"),
        written,
        "byte for byte as the owner left it"
    );
    let _ = ConfigurationDocument::empty();
}

/// KR-REQ-26.16: one writer at a time, so two cannot each publish the revision after the same one.
#[test]
fn a_second_writer_is_refused_while_the_first_holds_the_lock() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();

    let held = kr_worker::config::lock(&environment).expect("the first writer takes it");
    let refused = edit_once(
        &environment,
        &Change::SleepInhibition(SleepInhibitionSetting::MainsOnly),
    )
    .expect_err("the second writer waits rather than racing");
    assert!(format!("{refused}").contains("another writer"), "{refused}");
    drop(held);

    // Released with the first writer, whichever way it ended.
    edit_once(
        &environment,
        &Change::SleepInhibition(SleepInhibitionSetting::MainsOnly),
    )
    .expect("the lock is free again");
    assert!(
        environment
            .state_dir()
            .join(kr_protocol::hostinfo::configuration::LOCK_NAME)
            .exists(),
        "the lock file remains in place and is free to acquire"
    );
}

/// KR-REQ-26.15: a ceiling that removes a right refuses the method that needs it.
#[test]
fn a_right_the_ceiling_removed_is_refused_rather_than_emptied() {
    use kr_protocol::rights::ActionRight;

    let ceilings = ConfigurationCeilings {
        grant_rights: Nullable::some(vec![ActionRight::SessionView.as_str().to_owned()]),
        ..ConfigurationCeilings::default()
    };
    let configured = ceilings::configured_rights(&ceilings).expect("a ceiling");
    assert!(configured.contains(&ActionRight::SessionView));
    assert!(
        !configured.contains(&ActionRight::SessionCreate),
        "what the ceiling does not name is not available on this host"
    );

    // The ordering the intersection depends on: the ceiling narrows the grant before the method's
    // required rights are checked, so a method the ceiling has removed a right for is refused
    // rather than permitted with an empty right set.
    let narrowed: Vec<ActionRight> = [ActionRight::SessionView, ActionRight::SessionCreate]
        .into_iter()
        .filter(|right| configured.contains(right))
        .collect();
    assert_eq!(narrowed, vec![ActionRight::SessionView]);
}

/// KR-REQ-26.15: the configured session number is what admission enforces, and a document this
/// host cannot use never lifts a restriction the owner accepted.
#[test]
fn the_configured_session_number_reaches_the_limit_admission_reads() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let mut registry =
        crate::registry::Registry::open(environment.registry_database(), temp.environment_id())
            .expect("opens the registry");
    let limits = HardLimits::default();
    assert_eq!(
        registry.session_limit().expect("the limit"),
        kr_protocol::limits::DEFAULT_MAX_SESSIONS_PER_ENVIRONMENT as u64
    );

    assert_eq!(
        session_limit_in_force(&open(&environment), limits),
        None,
        "a document that says nothing about it changes nothing"
    );

    edit_once(&environment, &Change::SessionLimit(Some(3))).expect("the owner's number");
    let limit = session_limit_in_force(&open(&environment), limits).expect("a configured number");
    registry
        .set_session_limit(limit)
        .expect("the number reaches the registry");
    assert_eq!(registry.session_limit().expect("the limit"), 3);

    // A document this build cannot use says nothing, so the number the owner accepted stands.
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&environment),
        br#"{"version": 4096}"#,
    )
    .expect("a document from a later build");
    assert_eq!(
        session_limit_in_force(&open(&environment), limits),
        None,
        "and a restriction is never lifted because a file could not be read"
    );
}

/// KR-REQ-26.15: the configured ceiling narrows the grant before the method's rights are checked.
///
/// This calls the intersection itself rather than reproducing it: a ceiling that removes a right
/// the method needs has to come back as a refusal, not as a permission with nothing in it.
#[test]
fn the_ceiling_narrows_the_grant_the_decision_is_taken_against() {
    use kr_protocol::actor::ActorIngress;
    use kr_protocol::grant::{
        EnvironmentSelector, Grant, GrantExpiry, HistoryScope, SessionSelector,
    };
    use kr_protocol::ids::{AuthorityRevision, DeviceId, EnvironmentId, GrantId, SessionId};
    use kr_protocol::method::Method;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{CanonicalSet, Uuid};

    let environment_id = EnvironmentId::new(Uuid::from_bytes([0xe0; 16]));
    let session_id = SessionId::new(Uuid::from_bytes([0xa0; 16]));
    let grant = Grant {
        grant_id: GrantId::new(Uuid::from_bytes([1; 16])),
        parent_grant_id: Nullable::null(),
        issuer_device_id: DeviceId::new(Uuid::from_bytes([0xf0; 16])),
        recipient_device_id: DeviceId::new(Uuid::from_bytes([0xf1; 16])),
        authority_revision: AuthorityRevision::new(1),
        environment_selector: EnvironmentSelector::These {
            environment_ids: [environment_id].into_iter().collect(),
        },
        session_selector: SessionSelector::These {
            session_ids: [session_id].into_iter().collect(),
        },
        actions: [ActionRight::SessionView, ActionRight::TerminalInput]
            .into_iter()
            .collect(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: false,
            named_questions: CanonicalSet::from_iter([]),
            named_approvals: CanonicalSet::from_iter([]),
        },
        expiry: GrantExpiry::Never,
        organisation: Nullable::null(),
    };
    let record = crate::grants::GrantRecord {
        session_id: Some(session_id),
        grant: grant.clone(),
        issued_at_ms: 1_000,
        activated_at_ms: Some(1_000),
        revoked_at_ms: None,
        revoked_by_parent: None,
    };
    let mut policy = crate::grants::HostPolicy::personal(AuthorityRevision::new(1));
    let request = |method| crate::grants::AccessRequest {
        method,
        ingress: ActorIngress::PairedDevice,
        environment_id,
        session_id: Some(session_id),
        claims_geometry: false,
        own_subject: None,
        now_ms: 1_000,
        continuous_now: kr_transport::clock::ContinuousClock::now(
            &kr_transport::clock::ManualClock::new(),
        ),
    };

    // No ceiling: the grant decides on its own, and the input right is in the decision.
    let open_host = ConfigurationCeilings::default();
    let decided = ceilings::decide_with_ceiling(
        ceilings::configured_rights(&open_host).as_ref(),
        &grant,
        &record,
        &mut policy,
        request(Method::SessionRead),
    )
    .expect("the grant decides");
    assert!(
        decided
            .permitted
            .rights
            .contains(&ActionRight::TerminalInput)
    );
    assert!(decided.removed.is_empty());

    // A ceiling that keeps only the view right takes the input right out of the decision, and
    // takes it out before the decision rather than after it.
    let narrowed = ConfigurationCeilings {
        grant_rights: Nullable::some(vec![ActionRight::SessionView.as_str().to_owned()]),
        ..ConfigurationCeilings::default()
    };
    let decided = ceilings::decide_with_ceiling(
        ceilings::configured_rights(&narrowed).as_ref(),
        &grant,
        &record,
        &mut policy,
        request(Method::SessionRead),
    )
    .expect("a method the remaining right answers for");
    assert!(decided.permitted.rights.contains(&ActionRight::SessionView));
    assert!(
        !decided
            .permitted
            .rights
            .contains(&ActionRight::TerminalInput),
        "what the ceiling removed is gone from the decision"
    );
    assert!(decided.removed.contains(&ActionRight::TerminalInput));
    assert!(
        decided.refused_rights.is_empty(),
        "the ceiling named nothing the grant does not carry"
    );

    // A ceiling naming a right the grant never carried adds nothing and is reported.
    let wider = ConfigurationCeilings {
        grant_rights: Nullable::some(vec![
            ActionRight::SessionView.as_str().to_owned(),
            ActionRight::HostManage.as_str().to_owned(),
        ]),
        ..ConfigurationCeilings::default()
    };
    let decided = ceilings::decide_with_ceiling(
        ceilings::configured_rights(&wider).as_ref(),
        &grant,
        &record,
        &mut policy,
        request(Method::SessionRead),
    )
    .expect("the grant still decides");
    assert!(!decided.permitted.rights.contains(&ActionRight::HostManage));
    assert!(decided.refused_rights.contains(&ActionRight::HostManage));

    // A method that needs a right the ceiling removed is refused by that right's name, and the
    // refusal says the configuration removed it rather than that the grant lacks it.
    let refused = ceilings::decide_with_ceiling(
        ceilings::configured_rights(&narrowed).as_ref(),
        &grant,
        &record,
        &mut policy,
        request(Method::InputWrite),
    )
    .expect_err("the input right is gone from this host");
    assert_eq!(
        refused,
        ceilings::CeilingRefusal::RemovedByConfiguration {
            right: ActionRight::TerminalInput
        }
    );
    assert!(
        refused.detail().contains("terminal.input") && refused.detail().contains("configuration"),
        "{}",
        refused.detail()
    );

    // And a method that needs a right the grant never carried is the grant's refusal, whatever
    // the ceiling names.
    let refused = ceilings::decide_with_ceiling(
        ceilings::configured_rights(&wider).as_ref(),
        &grant,
        &record,
        &mut policy,
        request(Method::DeviceList),
    )
    .expect_err("the grant carries no host.manage");
    assert_eq!(
        refused,
        ceilings::CeilingRefusal::Refused(crate::grants::Refusal::MissingRight {
            right: ActionRight::HostManage
        })
    );

    // What the ceiling in force removes from every grant, named from the vocabulary.
    let removed = ceilings::removed_by(
        &ceilings::configured_rights(&narrowed).expect("a configured ceiling"),
    );
    assert_eq!(removed.len(), ActionRight::ALL.len() - 1);
    assert!(!removed.contains(&ActionRight::SessionView));
}

/// A decision says when time alone ends it: the grant's expiry, or for a caller away from this
/// machine the end of the bounded offline validity, whichever comes first, and nothing when neither
/// can be represented.
#[test]
fn a_decision_lapses_at_its_grants_expiry_or_the_end_of_the_offline_bound() {
    use kr_protocol::actor::ActorIngress;
    use kr_protocol::grant::{
        EnvironmentSelector, Grant, GrantExpiry, HistoryScope, SessionSelector,
    };
    use kr_protocol::ids::{AuthorityRevision, DeviceId, EnvironmentId, GrantId};
    use kr_protocol::method::Method;
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{CanonicalSet, DurationMs, TimestampMs, Uuid};
    use kr_protocol::sharing::OfflineValidityPolicy;

    let environment_id = EnvironmentId::new(Uuid::from_bytes([0xe1; 16]));
    let grant = |expiry| Grant {
        grant_id: GrantId::new(Uuid::from_bytes([2; 16])),
        parent_grant_id: Nullable::null(),
        issuer_device_id: DeviceId::new(Uuid::from_bytes([0xf2; 16])),
        recipient_device_id: DeviceId::new(Uuid::from_bytes([0xf3; 16])),
        authority_revision: AuthorityRevision::new(1),
        environment_selector: EnvironmentSelector::Any,
        session_selector: SessionSelector::Any,
        actions: [ActionRight::SessionView].into_iter().collect(),
        history: HistoryScope {
            lower_bound_ms: Nullable::null(),
            include_live_screen: false,
            named_questions: CanonicalSet::new(),
            named_approvals: CanonicalSet::new(),
        },
        expiry,
        organisation: Nullable::null(),
    };
    let lapses = |expiry, offline: Option<OfflineValidityPolicy>, ingress| {
        let grant = grant(expiry);
        let record = crate::grants::GrantRecord {
            session_id: None,
            grant: grant.clone(),
            issued_at_ms: 1_000,
            activated_at_ms: Some(1_000),
            revoked_at_ms: None,
            revoked_by_parent: None,
        };
        let mut policy = crate::grants::HostPolicy::personal(AuthorityRevision::new(1));
        policy.set_offline_validity(offline);
        policy.publish_unanchored(&policy.clone());
        ceilings::decide_with_ceiling(
            None,
            &grant,
            &record,
            &mut policy,
            crate::grants::AccessRequest {
                method: Method::SessionList,
                ingress,
                environment_id,
                session_id: None,
                claims_geometry: false,
                own_subject: None,
                now_ms: 1_000,
                continuous_now: kr_transport::clock::ContinuousClock::now(
                    &kr_transport::clock::ManualClock::new(),
                ),
            },
        )
        .expect("the grant decides")
        .lapses_at_ms
    };
    let expiring = GrantExpiry::At {
        expires_at_ms: TimestampMs::new(9_000),
    };
    let bounded = OfflineValidityPolicy {
        maximum_offline_ms: DurationMs::new(1_000),
        last_synchronised_at_ms: Nullable::some(TimestampMs::new(500)),
    };
    let remote = ActorIngress::PairedDevice;

    assert_eq!(lapses(GrantExpiry::Never, None, remote), None);
    assert_eq!(lapses(expiring, None, remote), Some(9_000));
    assert_eq!(
        lapses(GrantExpiry::Never, Some(bounded), remote),
        Some(1_501),
        "the bound holds through its last millisecond"
    );
    assert_eq!(lapses(expiring, Some(bounded), remote), Some(1_501));
    assert_eq!(
        lapses(GrantExpiry::Never, Some(bounded), ActorIngress::LocalIpc),
        None,
        "a person at this machine is not held to the offline bound"
    );
    let unbounded = OfflineValidityPolicy {
        maximum_offline_ms: DurationMs::new(u64::MAX),
        last_synchronised_at_ms: Nullable::some(TimestampMs::new(1)),
    };
    assert_eq!(
        lapses(GrantExpiry::Never, Some(unbounded), remote),
        None,
        "a bound that ends beyond every representable moment ends at none of them"
    );
    assert_eq!(lapses(expiring, Some(unbounded), remote), Some(9_000));
}

/// KR-REQ-26.15: the report names the rights ceiling in force and what it removes, and keeps a
/// ceiling this host accepted when the document in front of it decides nothing.
#[test]
fn the_report_names_what_the_rights_ceiling_removes() {
    use kr_protocol::rights::ActionRight;

    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    edit_once(
        &environment,
        &Change::GrantRights(Some(vec![
            ActionRight::SessionView.as_str().to_owned(),
            ActionRight::TerminalInput.as_str().to_owned(),
        ])),
    )
    .expect("a ceiling");
    let report = reported(&environment);
    let rights = report
        .ceilings
        .iter()
        .find(|ceiling| ceiling.key == "grant_rights")
        .expect("the rights ceiling");
    assert_eq!(rights.value.as_str(), "session.view, terminal.input");
    let removed = rights
        .narrowed_by
        .as_ref()
        .expect("what it removes")
        .as_str();
    assert!(
        removed.starts_with("this ceiling removes terminal.geometry, "),
        "{removed}"
    );
    assert!(
        removed.contains("host.manage, voice.use from every grant on this host"),
        "{removed}"
    );
    assert!(!removed.contains("session.view,"), "{removed}");

    // The document becomes unreadable; the ceiling this host accepted is what it still enforces.
    let resolver = open(&environment);
    let accepted = Accepted {
        rights: EnforcedRights {
            ceiling: ceilings::configured_rights(&resolver.ceilings()),
            from_document: false,
        },
        ..Accepted::in_force(
            Resolver::from_loaded(
                kr_protocol::hostinfo::configuration::unreadable(
                    Sentence::new().stated("this file must not be a symbolic link"),
                ),
                &environment,
            ),
            HardLimits::default(),
        )
    };
    let report = effective(
        &accepted,
        HardLimits::default(),
        WorkerProfile::HeadlessUser,
        ceilings::LimitWorkers::default(),
        &crate::service::net::platform_proxy::Followed::NotFollowed,
    );
    let rights = report
        .ceilings
        .iter()
        .find(|ceiling| ceiling.key == "grant_rights")
        .expect("the rights ceiling");
    assert_eq!(rights.value.as_str(), "session.view, terminal.input");
    assert!(
        !rights.configured.is_present(),
        "the document asks for nothing"
    );
    assert!(
        rights
            .narrowed_by
            .as_ref()
            .expect("why")
            .as_str()
            .starts_with("this host is still enforcing the ceiling it last accepted"),
        "{:?}",
        rights.narrowed_by
    );
}

/// KR-REQ-01.23, KR-REQ-26.16: effects that failed leave the report describing what is enforced,
/// and say plainly that the document is not in force.
#[test]
fn a_document_whose_effects_failed_is_reported_as_not_in_force() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    edit_once(&environment, &Change::SessionLimit(Some(9))).expect("the owner's ceiling");

    // What the daemon hands the report when the number a document asks for could not be recorded:
    // the number still in force, and the sentence saying why it is not the one written down.
    let accepted = Accepted {
        sessions: Enforced {
            value: 4,
            from_document: false,
        },
        not_in_force: Some(Sentence::new().stated("this host still admits 4 sessions")),
        ..Accepted::in_force(open(&environment), HardLimits::default())
    };
    let report = effective(
        &accepted,
        HardLimits::default(),
        WorkerProfile::HeadlessUser,
        ceilings::LimitWorkers::default(),
        &crate::service::net::platform_proxy::Followed::NotFollowed,
    );
    let ceiling = report
        .ceilings
        .iter()
        .find(|ceiling| ceiling.key == "session_limit")
        .expect("the session ceiling");
    assert_eq!(
        ceiling.configured.as_ref().map(Sentence::as_str),
        Some("9"),
        "the report says what the document asks for"
    );
    assert_eq!(
        ceiling.value.as_str(),
        "4",
        "and prints the number admission is enforcing, not the one it asked for"
    );
    let produced = checks(&report);
    let in_force = produced
        .iter()
        .find(|check| check.id() == "configuration-in-force")
        .expect("the in-force check");
    assert_eq!(in_force.status, DoctorStatus::Failed);
    assert!(
        in_force.detail().contains("still admits 4 sessions"),
        "{in_force:?}"
    );
    assert!(
        in_force.remedy().is_some(),
        "and it says what to do: {in_force:?}"
    );

    // A host that applied the document and could not record that it had acts on every value the
    // document asks for, so its remedy does not say that the values are not what the document asks
    // for. It says what is always true of them: they are what the host acts on.
    for accepted in [
        accepted,
        Accepted {
            not_in_force: Some(
                Sentence::new().stated("this host applied the document and could not record it"),
            ),
            ..Accepted::in_force(open(&environment), HardLimits::default())
        },
    ] {
        let report = effective(
            &accepted,
            HardLimits::default(),
            WorkerProfile::HeadlessUser,
            ceilings::LimitWorkers::default(),
            &crate::service::net::platform_proxy::Followed::NotFollowed,
        );
        let produced = checks(&report);
        let remedy = produced
            .iter()
            .find(|check| check.id() == "configuration-in-force")
            .and_then(|check| check.remedy())
            .expect("the remedy of the in-force check");
        assert!(
            remedy.contains("acting on") && !remedy.contains("not what the document asks"),
            "{remedy}"
        );
    }
}

/// KR-REQ-26.14: an option a document leaves out and the default the section gives it are one
/// selection, so a host that started over a document without `network.enabled` is not told that an
/// edit saying `false` selects anything else; a real change is.
#[test]
fn a_document_that_spells_out_a_default_it_left_unsaid_selects_nothing_new() {
    let read = |document: &ConfigurationDocument| {
        configuration::load(Some(configuration::contents(document).as_bytes()))
    };
    let document = ConfigurationDocument::empty();
    let started = Started::of(&read(&document), &Reading::NotRead);
    let running = Running {
        network: None,
        names_a_broker: false,
        proxy: ProxyReading::default(),
    };

    // The same choices, said out loud: off, no relay, no anchor, no discovery.
    let mut spelled = document.clone();
    spelled.network.enabled = Nullable::some(false);
    spelled.network.relay_only = Nullable::some(false);
    spelled.network.local_discovery = Nullable::some(false);
    spelled.network.mainline_dht = Nullable::some(false);
    spelled.network.platform_proxy = Nullable::some(false);
    spelled.network.relay_urls = Nullable::some(Vec::new());
    spelled.network.relay_trust_anchors = Nullable::some(Vec::new());
    let check = network_check(&started, &read(&spelled), running);
    assert_eq!(check.status, DoctorStatus::Ok, "{check:?}");
    assert!(check.remedy().is_none(), "{check:?}");

    // A different choice is one.
    let mut proxied = spelled.clone();
    proxied.network.proxy_url = Nullable::some("http://127.0.0.1:3128".to_owned());
    let check = network_check(&started, &read(&proxied), running);
    assert_eq!(check.status, DoctorStatus::Warning, "{check:?}");

    // So is following the platform's proxy: turning the key on changes what the next start does.
    let mut following = spelled.clone();
    following.network.platform_proxy = Nullable::some(true);
    let check = network_check(&started, &read(&following), running);
    assert_eq!(check.status, DoctorStatus::Warning, "{check:?}");
}

/// KR-REQ-01.23: an enrolment section that names one budget is one budget the owner configured,
/// not ten.
#[test]
fn each_enrolment_budget_keeps_whether_it_was_configured_or_defaulted() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();

    let report = reported(&environment);
    let enrolment = report
        .ceilings
        .iter()
        .find(|ceiling| ceiling.key == "enrolment")
        .expect("the enrolment ceiling");
    assert_eq!(
        enrolment.source,
        configuration::ValueSource::Default,
        "a host that configured nothing reports the defaults as defaults"
    );
    assert!(
        enrolment.origin.0.is_none(),
        "and names no document as their origin: {:?}",
        enrolment.origin
    );

    // One budget raised, the other nine left out of the document entirely.
    let raised = ConfiguredEnrolmentBudgets {
        retained_generations: Nullable::some(5),
        ..ConfiguredEnrolmentBudgets::default()
    };
    edit_once(&environment, &Change::Enrolment(raised)).expect("the owner's budget");

    let report = reported(&environment);
    let enrolment = report
        .ceilings
        .iter()
        .find(|ceiling| ceiling.key == "enrolment")
        .expect("the enrolment ceiling");
    assert_eq!(
        enrolment.source,
        configuration::ValueSource::HostConfiguration,
        "the section the owner wrote is the host's configuration"
    );
    assert!(
        enrolment
            .value
            .as_str()
            .contains("configured here: retained_generations"),
        "and the report names the one budget they chose: {}",
        enrolment.value
    );
    assert_eq!(
        raised.supplied(),
        vec!["retained_generations"],
        "the rest are the schema's own numbers"
    );

    // A budget written with the number the schema already uses. Equality would call it a default;
    // presence calls it what it is, which is a number this host's owner wrote down.
    let spelled_out = ConfiguredEnrolmentBudgets {
        metadata_bytes: Nullable::some(EnrolmentBudgets::default().metadata_bytes),
        ..ConfiguredEnrolmentBudgets::default()
    };
    edit_once(&environment, &Change::Enrolment(spelled_out)).expect("the owner's budget");
    let report = reported(&environment);
    let enrolment = report
        .ceilings
        .iter()
        .find(|ceiling| ceiling.key == "enrolment")
        .expect("the enrolment ceiling");
    assert_eq!(
        enrolment.source,
        configuration::ValueSource::HostConfiguration,
        "a budget spelled out is a budget somebody chose"
    );
    assert!(
        enrolment.origin.is_present(),
        "and the document they wrote it in is named: {:?}",
        enrolment.origin
    );
    assert!(
        enrolment
            .value
            .as_str()
            .contains("configured here: metadata_bytes"),
        "{}",
        enrolment.value
    );
}

/// KR-REQ-26.14: the network and the voice broker in force are what the running services report,
/// and a document that now selects something other than what this host started with is reported as
/// applying at the next start.
#[test]
fn the_network_check_says_what_is_in_force_and_what_waits_for_the_next_start() {
    let mut document = ConfigurationDocument::empty();
    document.network.enabled = Nullable::some(true);
    document.network.relay_urls = Nullable::some(vec!["https://relay.example.com".to_owned()]);
    document.network.dns_origin = Nullable::some("discovery.example.com".to_owned());
    let read = |document: &ConfigurationDocument| {
        configuration::load(Some(configuration::contents(document).as_bytes()))
    };
    let started = Started::of(&read(&document), &Reading::NotRead);
    let endpoint =
        crate::service::net::config::NetworkSettings::from_selection(&document.network, None)
            .expect("a usable selection")
            .expect("this host joins")
            .endpoint;
    let running = Running {
        network: Some(RunningNetwork::of(&endpoint, 2)),
        names_a_broker: false,
        proxy: ProxyReading::default(),
    };

    let check = network_check(&started, &read(&document), running);
    assert_eq!(check.id(), "configuration-network");
    assert_eq!(check.status, DoctorStatus::Ok, "{check:?}");
    assert_eq!(
        check.detail(),
        "this host is on the network: its endpoint holds 2 sockets, with 1 relays and 1 \
         discovery services selected; its voice service names no managed broker"
    );

    // The owner turns the network off and names a broker while the host runs.
    let mut edited = document.clone();
    edited.network.enabled = Nullable::some(false);
    edited.voice.broker_origin = Nullable::some("https://voice.example.com".to_owned());
    let check = network_check(&started, &read(&edited), running);
    assert_eq!(check.status, DoctorStatus::Warning);
    assert!(
        check.detail().ends_with("which applies at the next start"),
        "{check:?}"
    );
    assert!(
        check
            .remedy()
            .is_some_and(|remedy| remedy.contains("Restart"))
    );

    // A document that cannot be used selects nothing and closes the route through a proxy: the
    // next start does that, and the check says so and does not tell the owner to restart. Which
    // way it cannot be used is not a selection.
    let unusable = |text: &str| configuration::load(Some(text.as_bytes()));
    let check = network_check(&started, &unusable(r#"{"version": 99}"#), running);
    assert_eq!(check.status, DoctorStatus::Warning);
    assert!(
        check.detail().contains("the next start closes"),
        "{check:?}"
    );
    assert!(
        check
            .remedy()
            .is_some_and(|remedy| remedy.contains("Put the configuration document right")),
        "{check:?}"
    );
    let closed = Started::of(&unusable(r#"{"version": 99}"#), &Reading::NotRead);
    let check = network_check(&closed, &unusable(r#"{"version": 98}"#), Running::default());
    assert_eq!(
        check.status,
        DoctorStatus::Ok,
        "a daemon that started over a document it could not use, and still cannot: nothing moved"
    );
    assert!(
        check
            .detail()
            .contains("started over a configuration document it could not use"),
        "{check:?}"
    );
    let check = network_check(&closed, &read(&document), Running::default());
    assert_eq!(
        check.status,
        DoctorStatus::Warning,
        "the document can be used now, and the routes open at the next start"
    );

    // A host on no network says so.
    let quiet = network_check(
        &Started::default(),
        &configuration::load(None),
        Running::default(),
    );
    assert_eq!(quiet.status, DoctorStatus::Ok);
    assert_eq!(
        quiet.detail(),
        "this host is not on the network, and serves its local endpoint alone; its voice \
         service names no managed broker"
    );
}

/// KR-REQ-12.07, KR-REQ-26.13: the command integrations a new session applies are in force once
/// the document is accepted, and the report names them with their source and their effect, as
/// names an export withholds; with none on, the report says so.
#[test]
fn the_command_integrations_in_force_are_reported_with_their_source() {
    use kr_protocol::hostinfo::export::ContentClass;

    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let change = |plugin: &str, enabled: bool| Change::CommandIntegration {
        plugin_id: plugin.to_owned(),
        enabled,
    };
    edit_once(&environment, &change("kalareach/claude-code", true)).expect("the owner's choice");
    edit_once(&environment, &change("kalareach/gemini-cli", true)).expect("the owner's choice");
    assert_eq!(
        InForce::of(&open(&environment)).command_integrations,
        ["kalareach/claude-code", "kalareach/gemini-cli"]
    );
    let report = reported(&environment);
    let row = report
        .values
        .iter()
        .find(|value| value.key == "command_integrations")
        .expect("the command integrations");
    assert_eq!(row.value(), "kalareach/claude-code, kalareach/gemini-cli");
    assert_eq!(row.class(), ContentClass::Name);
    assert_eq!(
        row.source,
        kr_protocol::hostinfo::configuration::ValueSource::HostConfiguration
    );
    assert_eq!(row.effect, ValueEffect::NewSessionsOnly);

    edit_once(&environment, &change("kalareach/claude-code", false)).expect("the owner's choice");
    edit_once(&environment, &change("kalareach/gemini-cli", false)).expect("the owner's choice");
    assert!(
        InForce::of(&open(&environment))
            .command_integrations
            .is_empty()
    );
    let report = reported(&environment);
    let row = report
        .values
        .iter()
        .find(|value| value.key == "command_integrations")
        .expect("the command integrations");
    assert_eq!(row.value(), "none");
}

/// KR-REQ-07.25, KR-REQ-26.13: the variables added to a session started with the host's
/// environment are in force once the document is accepted, and the report names them, with their
/// source and their effect, and never a value: not in the owner's own report, not in a debug
/// print of it, and not in what an export carries.
#[test]
fn the_environment_additions_in_force_are_reported_by_name_and_never_by_value() {
    use kr_protocol::hostinfo::export::{ContentClass, ForExport as _};

    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    assert!(
        InForce::of(&open(&environment))
            .environment_additions
            .is_empty()
    );
    let row_of = |report: &EffectiveConfiguration| {
        report
            .values
            .iter()
            .find(|value| value.key == "environment_additions")
            .cloned()
            .expect("the environment additions")
    };
    assert_eq!(row_of(&reported(&environment)).value(), "none");

    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.preferences.environment_additions = Nullable::some(
        [
            ("EDITOR", "vim-planted-value-1"),
            ("GOPATH", "/home/someone/go-planted-2"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect(),
    );
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&environment),
        kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
    )
    .expect("writes the document");

    let resolver = open(&environment);
    let whole = InForce::of(&resolver);
    // A debug print is a log line away from a person's screen: every value the configuration
    // holds that is a variable's value stays out of each of the things that carry the document,
    // and the names, which the doctor shows anyway, stay in.
    let accepted = Accepted::in_force(open(&environment), HardLimits::default());
    for printed in [
        format!("{whole:?}"),
        format!("{resolver:?}"),
        format!("{accepted:?}"),
        format!("{document:?}"),
        format!("{:?}", document.preferences),
    ] {
        assert!(!printed.contains("planted"), "{printed}");
        assert!(!printed.contains("/home/someone"), "{printed}");
        assert!(printed.contains("EDITOR"), "the names stay: {printed}");
    }
    let in_force = whole.environment_additions;
    assert_eq!(in_force.len(), 2);
    assert_eq!(
        in_force.get("EDITOR").map(String::as_str),
        Some("vim-planted-value-1"),
        "the values are what a new session is given"
    );
    let report = reported(&environment);
    let row = row_of(&report);
    assert_eq!(row.value(), "EDITOR, GOPATH");
    assert_eq!(row.class(), ContentClass::Name);
    assert_eq!(
        row.source,
        kr_protocol::hostinfo::configuration::ValueSource::HostConfiguration
    );
    assert_eq!(row.effect, ValueEffect::NewSessionsOnly);
    let printed = format!("{report:?}");
    assert!(!printed.contains("planted"), "{printed}");
    let owners = serde_json::to_string(&report).expect("the report serialises");
    assert!(!owners.contains("planted"), "{owners}");
    let exported = serde_json::to_string(
        &kr_protocol::hostinfo::HostDoctorResult::new(Vec::new(), report.clone())
            .for_export()
            .get(),
    )
    .expect("the export serialises");
    for private in ["planted", "EDITOR", "GOPATH", "/home/someone"] {
        assert!(!exported.contains(private), "{private} left in: {exported}");
    }
}

/// KR-REQ-07.64: an agent the document names reduced ownership for is in the report as a name, and
/// the report says that nothing acts on it; a host with no such entry reports none.
#[test]
fn an_agent_named_for_reduced_ownership_is_in_the_report_as_a_value_nothing_acts_on() {
    use kr_protocol::broker::AgentOwnership;
    use kr_protocol::hostinfo::configuration::{AgentChoice, ValueSource};

    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let row = |report: &EffectiveConfiguration| {
        report
            .values
            .iter()
            .find(|row| row.key == "agents.ownership")
            .cloned()
            .expect("the agents row is always reported")
    };
    let none = reported(&environment);
    assert_eq!(row(&none).value(), "none");
    assert_eq!(row(&none).source, ValueSource::Default);

    let mut document = ConfigurationDocument::empty();
    document.agents.insert(
        "kalareach/codex".to_owned(),
        AgentChoice {
            ownership: AgentOwnership::Reduced,
        },
    );
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&environment),
        configuration::contents(&document).as_bytes(),
    )
    .expect("writes the document");
    let chosen = reported(&environment);
    assert_eq!(row(&chosen).value(), "kalareach/codex=reduced");
    assert_eq!(row(&chosen).source, ValueSource::HostConfiguration);
    assert_eq!(row(&chosen).effect, ValueEffect::NoEffect);
}

/// KR-REQ-24.26: the directories this daemon makes for the configuration document, which on a
/// Linux install lies outside its state directory, are owner-only whatever the mask of the
/// process, and so is the document: it decides how this host behaves, and its directories are not
/// for other accounts.
#[cfg(unix)]
#[test]
fn the_directories_the_daemon_makes_for_its_configuration_document_are_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;

    let _login = kr_ipc::testing::LoginUmask::hold();
    let root = tempfile::tempdir().expect("a temporary directory");
    let home = root.path().join("config").join("kalareach");
    let own = home.join("environments").join("1a2b3c4d");
    let document = own.join("config.json");

    write_document(&document, b"{}").expect("the document is written");

    for made in [
        root.path().join("config"),
        home.clone(),
        home.join("environments"),
        own,
    ] {
        let mode = std::fs::metadata(&made).expect("made").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{}", made.display());
    }
    let mode = std::fs::metadata(&document)
        .expect("the document")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "the document");
}

/// What the network row says when `reading` is what the running host reads of its proxy, for a
/// document that selects `network` and a host that holds a login or none.
fn proxy_row(
    network: kr_protocol::hostinfo::configuration::NetworkSelection,
    holds_a_login: bool,
    reading: ProxyReading,
) -> DoctorCheck {
    let mut document = ConfigurationDocument::empty();
    document.network = network;
    let loaded = configuration::load(Some(configuration::contents(&document).as_bytes()));
    let mut started = Started::of(&loaded, &Reading::NotRead);
    started.proxy_login = holds_a_login.then(|| {
        kr_transport::proxy::ProxyCredential::new(
            kr_crypto::secret::SecretVec::new(b"user".to_vec()),
            kr_crypto::secret::SecretVec::new(b"password".to_vec()),
        )
        .expect("a login")
    });
    network_check(
        &started,
        &loaded,
        Running {
            network: None,
            names_a_broker: false,
            proxy: reading,
        },
    )
}

fn through(proxy: &str) -> kr_protocol::hostinfo::configuration::NetworkSelection {
    kr_protocol::hostinfo::configuration::NetworkSelection {
        enabled: Nullable::some(true),
        proxy_url: Nullable::some(proxy.to_owned()),
        ..Default::default()
    }
}

/// KR-REQ-10.02: the network row says, in the approved words, what the proxy's login did, for each
/// state and where the endpoint stands, and every state that stops a request warns with the
/// remedy that ranks first.
#[test]
fn the_network_row_says_what_the_proxy_login_did_in_each_state_and_phase() {
    const REFUSED: &str = "the proxy refused the login this host holds, so this host starts no new \
                           request through the proxy";
    const BASIC: &str = "the proxy asks for a sign-in method this host does not support; this \
                         host can send only a user name and password (Basic)";
    let reading = |start, stopped, phase: ProxyPhase| ProxyReading {
        start,
        stopped,
        skipped: phase == ProxyPhase::Skipped,
        registered: matches!(phase, ProxyPhase::Closing | ProxyPhase::Closed),
        closed: phase == ProxyPhase::Closed,
        ..ProxyReading::default()
    };
    let table = [
        (
            reading(ProxyStart::Unchecked, false, ProxyPhase::NoNetwork),
            "the start check could not tell whether the proxy asks for a login".to_owned(),
            false,
        ),
        (
            reading(ProxyStart::NeedsLogin, false, ProxyPhase::NoNetwork),
            "the proxy requires a sign-in, and this host holds no login for it".to_owned(),
            true,
        ),
        (
            reading(ProxyStart::NeedsLogin, false, ProxyPhase::Skipped),
            "the proxy requires a sign-in, and this host holds no login for it, so this host \
             did not start its network"
                .to_owned(),
            true,
        ),
        (
            reading(ProxyStart::Open, true, ProxyPhase::NoNetwork),
            REFUSED.to_owned(),
            true,
        ),
        (
            reading(ProxyStart::Open, true, ProxyPhase::Closing),
            format!("{REFUSED}; it is closing its network endpoint"),
            true,
        ),
        (
            reading(ProxyStart::Open, true, ProxyPhase::Closed),
            format!(
                "{REFUSED}; it closed its network endpoint: its relay and direct connections \
                 ended, and the local socket still serves"
            ),
            true,
        ),
        (
            reading(ProxyStart::LoginRefused, true, ProxyPhase::Skipped),
            format!("{REFUSED}; it did not start its network"),
            true,
        ),
        (
            reading(ProxyStart::SchemeUnsupported, false, ProxyPhase::NoNetwork),
            BASIC.to_owned(),
            true,
        ),
        (
            reading(ProxyStart::SchemeUnsupported, false, ProxyPhase::Skipped),
            format!("{BASIC}, and it did not start its network"),
            true,
        ),
        (
            reading(ProxyStart::SchemeUnsupported, false, ProxyPhase::Closing),
            format!("{BASIC}, and it is closing its network endpoint"),
            true,
        ),
        (
            reading(ProxyStart::SchemeUnsupported, false, ProxyPhase::Closed),
            format!(
                "{BASIC}, and it closed its network endpoint: its relay and direct connections \
                 ended, and the local socket still serves"
            ),
            true,
        ),
    ];
    for (reading, sentence, warns) in table {
        let check = proxy_row(through("https://proxy.example.com"), true, reading);
        assert!(
            check.detail().ends_with(&format!("; {sentence}")),
            "{reading:?}: {check:?}"
        );
        assert_eq!(
            check.status,
            if warns {
                DoctorStatus::Warning
            } else {
                DoctorStatus::Ok
            },
            "{reading:?}"
        );
    }
    // A login held for an `http` proxy is said to go in clear, while nothing has stopped it.
    let clear = proxy_row(
        through("http://proxy.example.com:3128"),
        true,
        ProxyReading {
            start: ProxyStart::Open,
            ..ProxyReading::default()
        },
    );
    assert!(
        clear.detail().ends_with(
            "; the login is sent in clear to the proxy, because the proxy's address is an http one"
        ),
        "{clear:?}"
    );
    // A scheme the host does not send outranks a refusal, as the state and as the remedy.
    let both = ProxyReading {
        stopped: true,
        unsupported: true,
        ..ProxyReading::default()
    };
    assert_eq!(both.state(), ProxyState::SchemeUnsupported);
    let check = proxy_row(through("http://proxy.example.com:3128"), true, both);
    assert!(
        check
            .remedy()
            .is_some_and(|remedy| remedy.starts_with("Use a proxy that signs in by Basic")),
        "{check:?}"
    );
}

/// KR-REQ-10.02: the remedies rank R2, then the changed mark's, then R1, and each is whole.
#[test]
fn the_proxy_remedies_rank_and_say_how_to_apply_a_login() {
    let proxy = through("https://proxy.example.com");
    let stopped = ProxyReading {
        stopped: true,
        registered: true,
        ..ProxyReading::default()
    };
    let check = proxy_row(proxy.clone(), true, stopped);
    assert_eq!(
        check.remedy(),
        Some(
            "Store a login the proxy accepts with `kr host network --proxy-login \
             --proxy-credential-file <file>`, then run `kr host stop`; the daemon uses the login \
             from its next start."
        )
    );
    // A login stored since the start outranks R1: it is the one step left.
    let stored = ProxyReading {
        changed: ProxyChange::Stored,
        ..stopped
    };
    let check = proxy_row(proxy.clone(), true, stored);
    assert_eq!(
        check.remedy(),
        Some("Run `kr host stop`; the daemon uses the stored login from its next start.")
    );
    assert!(
        check
            .detail()
            .ends_with("the proxy login stored on this host changed since this host started, and the change applies when the host restarts"),
        "{check:?}"
    );
    // R2 outranks both.
    let unsupported = ProxyReading {
        unsupported: true,
        ..stored
    };
    let check = proxy_row(proxy, true, unsupported);
    assert_eq!(
        check.remedy(),
        Some(
            "Use a proxy that signs in by Basic, or run a local proxy that signs in for this host \
             and name it in `network.proxy_url`, then run `kr host stop`; the daemon uses that \
             proxy from its next start."
        )
    );
}

/// KR-REQ-10.02: while a login is held, a selected `http` relay is said to get no latency probe and
/// to be passed over as home relay, with a warning and the remedy to use an `https` relay; with no
/// login held, or with `https` relays alone, the row is absent.
#[test]
fn an_http_relay_is_warned_about_only_while_a_login_is_held() {
    let relay = |urls: &[&str]| kr_protocol::hostinfo::configuration::NetworkSelection {
        relay_urls: Nullable::some(urls.iter().map(|url| (*url).to_owned()).collect()),
        ..through("https://proxy.example.com")
    };
    let said = "while this host holds a login for the proxy, an http relay gets no latency probe; \
                where no QUIC address probe answers, which is always so for a relay-only host, \
                this host does not choose it as home relay and does not connect to it";
    let check = proxy_row(
        relay(&["http://relay.example.com"]),
        true,
        ProxyReading::default(),
    );
    assert!(check.detail().ends_with(&format!("; {said}")), "{check:?}");
    assert_eq!(check.status, DoctorStatus::Warning);
    assert_eq!(check.remedy(), Some("Use an https relay."));
    for (network, held) in [
        (relay(&["http://relay.example.com"]), false),
        (relay(&["https://relay.example.com"]), true),
    ] {
        let check = proxy_row(network, held, ProxyReading::default());
        assert!(!check.detail().contains("latency probe"), "{check:?}");
        assert_eq!(check.status, DoctorStatus::Ok);
    }
}

/// One edit that sets only the limits the closure names.
fn limits_change(set: impl FnOnce(&mut ConfiguredLimits)) -> Change {
    let mut limits = ConfiguredLimits::default();
    set(&mut limits);
    Change::Limits(Some(limits))
}

/// The report's row for one limit.
fn limit_row(report: &EffectiveConfiguration, key: &str) -> kr_protocol::hostinfo::CeilingValue {
    report
        .ceilings
        .iter()
        .find(|ceiling| ceiling.key == key)
        .unwrap_or_else(|| panic!("the report has a {key} ceiling"))
        .clone()
}

/// A document written by hand, as an editor would leave it.
fn write_by_hand(environment: &kr_ipc::paths::EnvironmentPaths, limits: ConfiguredLimits) {
    let document = ConfigurationDocument {
        ceilings: ConfigurationCeilings {
            limits: Some(limits),
            ..ConfigurationCeilings::default()
        },
        ..ConfigurationDocument::empty()
    };
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(environment),
        configuration::contents(&document).as_bytes(),
    )
    .expect("writes the document");
}

/// KR-REQ-09.22: each limit's floor and maximum are accepted; the value below the floor and the
/// value above the maximum are refused before anything is written, with the words for that side
/// of the range; clearing a limit returns its default.
#[test]
fn each_limit_is_refused_outside_its_range_and_accepted_at_its_ends() {
    // (key, setter, floor, maximum, refusal below the floor, refusal above the maximum)
    type Set = fn(&mut ConfiguredLimits, u64);
    let cases: [(&str, Set, u64, u64, String, String); 4] = [
        (
            "limits.control_frame_bytes",
            |limits, value| limits.control_frame_bytes = Nullable::some(value),
            262_144,
            1_048_576,
            "limits.control_frame_bytes is 262143 bytes; the lowest this host accepts is 262144, \
             so that a sealed recovery bundle and a request with 65536 bytes of input still fit"
                .to_owned(),
            "limits.control_frame_bytes is 1048577 bytes; the most the protocol carries is \
             1048576, and this setting only narrows"
                .to_owned(),
        ),
        (
            "limits.input_frame_bytes",
            |limits, value| limits.input_frame_bytes = Nullable::some(value),
            1_024,
            65_536,
            "limits.input_frame_bytes is 1023 bytes; the lowest this host accepts is 1024, which \
             holds a frame's envelope and a few keystrokes"
                .to_owned(),
            "limits.input_frame_bytes is 65537 bytes; the most the protocol carries is \
             65536, and this setting only narrows"
                .to_owned(),
        ),
        (
            "limits.outstanding_mutations",
            |limits, value| limits.outstanding_mutations = Nullable::some(value),
            1,
            8,
            "limits.outstanding_mutations is 0; it must be from 1 to 8, so that a client can \
             always send one change"
                .to_owned(),
            "limits.outstanding_mutations is 9; it must be from 1 to 8, so that a client can \
             always send one change"
                .to_owned(),
        ),
        (
            "limits.send_queue_bytes",
            |limits, value| limits.send_queue_bytes = Nullable::some(value),
            2_101_248,
            8_388_608,
            "limits.send_queue_bytes is 2101247 bytes; the lowest this host accepts is 2101248, \
             the room one attachment frame and the control reserve need"
                .to_owned(),
            "limits.send_queue_bytes is 8388609 bytes; the most the protocol carries is \
             8388608, and this setting only narrows"
                .to_owned(),
        ),
    ];
    for (key, set, floor, maximum, below, above) in cases {
        let temp = kr_ipc::testing::TempHost::create();
        let environment = temp.environment();
        let refuse = |value: u64| {
            let refused = edit_once(&environment, &limits_change(|limits| set(limits, value)))
                .expect_err("a value outside the range");
            assert_eq!(
                open(&environment).revision(),
                0,
                "a refused edit applies no revision"
            );
            format!("{refused}")
        };
        let said = refuse(floor - 1);
        assert!(said.contains(&below), "{key}: {said}");
        let said = refuse(maximum + 1);
        assert!(said.contains(&above), "{key}: {said}");

        for value in [floor, maximum] {
            drop(
                edit_once(&environment, &limits_change(|limits| set(limits, value)))
                    .unwrap_or_else(|error| panic!("{key} at {value}: {error}")),
            );
            let report = reported(&environment);
            let row = limit_row(&report, key);
            assert_eq!(row.value.render(), value.to_string(), "{key}");
            assert_eq!(row.source, ValueSource::HostConfiguration);
            assert!(row.origin.is_present());
            assert!(!row.refused);
        }

        drop(edit_once(&environment, &Change::Limits(None)).expect("clearing the limits"));
        let row = limit_row(&reported(&environment), key);
        assert_eq!(row.value.render(), maximum.to_string(), "{key}");
        assert!(!row.configured.is_present());
        assert_eq!(row.source, ValueSource::Default);
    }
}

/// KR-REQ-09.22: the range of `limits.attachments_per_host` is tested apart from its temporary
/// refusal: with the host-wide count built, 0 and 33 are refused with the range's words and 1 and
/// 32 are accepted.
#[test]
fn the_attachment_count_range_is_checked_apart_from_its_temporary_refusal() {
    let asking = |value: u64| ConfigurationCeilings {
        limits: Some(ConfiguredLimits {
            attachments_per_host: Nullable::some(value),
            ..ConfiguredLimits::default()
        }),
        ..ConfigurationCeilings::default()
    };
    for value in [0, 33] {
        let refused = ceilings::limits(&asking(value), true).attachments_per_host;
        assert!(refused.refused);
        assert_eq!(
            refused.narrowed_by.expect("the words").render(),
            format!("limits.attachments_per_host is {value}; it must be from 1 to 32")
        );
        assert_eq!(refused.value, 32, "never the value that was refused");
    }
    for value in [1, 32] {
        let accepted = ceilings::limits(&asking(value), true).attachments_per_host;
        assert!(!accepted.refused, "{value}");
        assert_eq!(accepted.value, value);
    }
}

/// KR-REQ-09.22: until the host counts attachments across its sessions, every value of
/// `limits.attachments_per_host` is refused at the edit with the words that say it cannot be set.
#[test]
fn the_attachment_count_is_refused_at_the_edit_until_the_host_counts_them() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    for value in [0, 1, 16, 32, 33] {
        let refused = edit_once(
            &environment,
            &limits_change(|limits| limits.attachments_per_host = Nullable::some(value)),
        )
        .expect_err("this release does not count attachments for the host");
        assert!(
            format!("{refused}").contains(
                "limits.attachments_per_host cannot be set yet: this release limits attachments \
                 for each session, not for the whole host"
            ),
            "{value}: {refused}"
        );
    }
    assert_eq!(open(&environment).revision(), 0);
}

/// KR-REQ-09.22: with nothing chosen the five rows are the compiled maxima from the product; a
/// document written by hand with a value outside a range, or with the attachment count, shows that
/// row refused with its words and the compiled maximum in force, and the other rows as written.
#[test]
fn the_limit_rows_show_the_maxima_and_a_value_written_by_hand_refused() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let report = reported(&environment);
    for (key, maximum) in [
        ("limits.control_frame_bytes", 1_048_576_u64),
        ("limits.input_frame_bytes", 65_536),
        ("limits.outstanding_mutations", 8),
        ("limits.attachments_per_host", 32),
        ("limits.send_queue_bytes", 8_388_608),
    ] {
        let row = limit_row(&report, key);
        assert_eq!(row.value.render(), maximum.to_string(), "{key}");
        assert!(!row.configured.is_present(), "{key}");
        assert_eq!(row.source, ValueSource::Default, "{key}");
        assert_eq!(row.effect, ValueEffect::Immediately, "{key}");
        assert!(!row.refused && !row.narrowed_by.is_present(), "{key}");
    }

    write_by_hand(
        &environment,
        ConfiguredLimits {
            control_frame_bytes: Nullable::some(1_000),
            input_frame_bytes: Nullable::some(4_096),
            attachments_per_host: Nullable::some(16),
            ..ConfiguredLimits::default()
        },
    );
    let report = reported(&environment);
    let frame = limit_row(&report, "limits.control_frame_bytes");
    assert!(frame.refused);
    assert_eq!(
        frame
            .configured
            .as_ref()
            .map(|asked| asked.clone().render()),
        Some("1000".to_owned())
    );
    assert_eq!(frame.value.render(), "1048576", "never shown as in force");
    assert!(
        frame
            .narrowed_by
            .as_ref()
            .expect("the words")
            .clone()
            .render()
            .starts_with("limits.control_frame_bytes is 1000 bytes; the lowest this host accepts"),
    );
    let count = limit_row(&report, "limits.attachments_per_host");
    assert!(count.refused);
    assert_eq!(count.value.render(), "32");
    assert!(
        count
            .narrowed_by
            .as_ref()
            .expect("the words")
            .clone()
            .render()
            .starts_with("limits.attachments_per_host cannot be set yet"),
    );
    let input = limit_row(&report, "limits.input_frame_bytes");
    assert!(!input.refused);
    assert_eq!(input.value.render(), "4096");
    assert_eq!(input.source, ValueSource::HostConfiguration);
}

/// KR-REQ-09.22: a limit the document already holds outside its range, written by hand, does not
/// stop the owner changing another setting, as a description reserve below this machine's floor
/// does not; an edit that changes the limit itself is refused.
#[test]
fn a_limit_held_outside_its_range_does_not_block_an_edit_of_another_setting() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    write_by_hand(
        &environment,
        ConfiguredLimits {
            input_frame_bytes: Nullable::some(100),
            ..ConfiguredLimits::default()
        },
    );
    drop(
        edit_once(
            &environment,
            &Change::SleepInhibition(SleepInhibitionSetting::MainsOnly),
        )
        .expect("another setting"),
    );
    assert_eq!(
        sleep_inhibition(&environment),
        SleepInhibitionSetting::MainsOnly
    );
    let refused = edit_once(
        &environment,
        &limits_change(|limits| limits.input_frame_bytes = Nullable::some(200)),
    )
    .expect_err("the limit itself is changed to another value outside its range");
    assert!(format!("{refused}").contains("limits.input_frame_bytes is 200 bytes"));
}

/// The words of the frame row as a report builds them, for limits `held` that the reading did or
/// did not decide and the running sessions `workers` counts.
fn limit_words(
    key: &str,
    held: AcceptedLimits,
    from_document: bool,
    workers: ceilings::LimitWorkers,
) -> Option<String> {
    limit_words_narrowed(key, held, from_document, LimitsNarrowed::of(held), workers)
}

/// The same, for limits that were lower at some time since the daemon started, as `narrowed` says.
fn limit_words_narrowed(
    key: &str,
    held: AcceptedLimits,
    from_document: bool,
    narrowed: LimitsNarrowed,
    workers: ceilings::LimitWorkers,
) -> Option<String> {
    let enforced = EnforcedLimits {
        value: held,
        from_document,
        narrowed,
    };
    let checked = ceilings::limits(&ConfigurationCeilings::default(), false);
    ceilings::enforced_limits(checked, enforced, workers)
        .keyed()
        .into_iter()
        .find(|(name, _)| *name == key)
        .and_then(|(_, limit)| limit.narrowed_by.clone())
        .map(Sentence::render)
}

/// KR-REQ-09.22: a row's words are the parts that apply, joined with a semicolon in one order: the
/// sessions that keep an earlier maximum, those that have not confirmed the value, the number this
/// host is still enforcing, and what open connections keep. A row at its maximum has words only
/// for the sessions it is owed by.
#[test]
fn a_rows_words_are_composed_from_the_parts_that_apply_in_one_order() {
    let earlier = "2 running sessions started under an earlier release keep that release's \
                   maximum at their own endpoint until they end";
    let unconfirmed = "3 running sessions have not yet confirmed this value, so their endpoints may \
                       still hold an earlier one";
    let still = "this host is still enforcing the number it last accepted, because this document \
                 did not decide it";
    let open = "connections already open keep the frame size, input size and send queue they \
                negotiated until they reconnect";
    let maximum = AcceptedLimits::default();
    let narrowed = AcceptedLimits {
        input_frame_bytes: 4_096,
        ..maximum
    };
    let input = "limits.input_frame_bytes";

    for unsupported in [0, 2] {
        for not_confirmed in [0, 3] {
            let workers = ceilings::LimitWorkers {
                unsupported,
                unconfirmed: not_confirmed,
                ..ceilings::LimitWorkers::default()
            };
            let mut counted = Vec::new();
            if unsupported > 0 {
                counted.push(earlier);
            }
            if not_confirmed > 0 {
                counted.push(unconfirmed);
            }
            // A row at its maximum: only the sessions it is owed by, or nothing.
            assert_eq!(
                limit_words(input, maximum, true, workers),
                (!counted.is_empty()).then(|| counted.join("; ")),
                "at the maximum, {workers:?}"
            );
            // A row below it, decided by the document: the open connections' words close it.
            let mut decided = counted.clone();
            decided.push(open);
            assert_eq!(
                limit_words(input, narrowed, true, workers),
                Some(decided.join("; ")),
                "decided, {workers:?}"
            );
            // And one the document did not decide: the number still enforced comes before them.
            let mut retained = counted;
            retained.extend([still, open]);
            assert_eq!(
                limit_words(input, narrowed, false, workers),
                Some(retained.join("; ")),
                "retained, {workers:?}"
            );
        }
    }
}

/// KR-REQ-09.22: the frame row's words about sessions that keep an earlier maximum end with the
/// clause about a paired device that takes smaller frames, and together with the number still
/// enforced and the open connections' words they read as one composed sentence; the
/// other rows' words do not carry the clause, and a single session reads in the singular.
#[test]
fn the_frame_rows_words_about_earlier_sessions_carry_the_paired_device_clause() {
    let held = AcceptedLimits {
        control_frame_bytes: 524_288,
        ..AcceptedLimits::default()
    };
    let frame = "limits.control_frame_bytes";
    let two = ceilings::LimitWorkers {
        unsupported: 2,
        unconfirmed: 0,
        ..ceilings::LimitWorkers::default()
    };
    assert_eq!(
        limit_words(frame, held, false, two).as_deref(),
        Some(
            "2 running sessions started under an earlier release keep that release's maximum at \
             their own endpoint until they end, and a paired device whose connection takes frames \
             of less than 1048576 bytes cannot open them; this host is still enforcing the number \
             it last accepted, because this document did not decide it; connections already open \
             keep the frame size, input size and send queue they negotiated until they reconnect"
        )
    );
    let one = ceilings::LimitWorkers {
        unsupported: 1,
        unconfirmed: 1,
        ..ceilings::LimitWorkers::default()
    };
    assert_eq!(
        limit_words(frame, AcceptedLimits::default(), true, one).as_deref(),
        Some(
            "1 running session started under an earlier release keeps that release's maximum at \
             its own endpoint until it ends, and a paired device whose connection takes frames of \
             less than 1048576 bytes cannot open it; 1 running session has not yet confirmed this \
             value, so its endpoint may still hold an earlier one"
        )
    );
    let input = "limits.input_frame_bytes";
    assert_eq!(
        limit_words(input, AcceptedLimits::default(), true, two).as_deref(),
        Some(
            "2 running sessions started under an earlier release keep that release's maximum at \
             their own endpoint until they end"
        ),
        "no clause on a row that is not the frame row"
    );
}

/// KR-REQ-09.22: the mutation limit's row ends with its own words about what a lower and a higher
/// value reach, and the attachment count's row has no words beyond a refusal.
#[test]
fn the_mutation_row_has_its_own_closing_words_and_the_attachment_row_has_none() {
    let held = AcceptedLimits {
        outstanding_mutations: 4,
        attachments_per_host: 16,
        ..AcceptedLimits::default()
    };
    let mutations = "limits.outstanding_mutations";
    assert_eq!(
        limit_words(mutations, held, true, ceilings::LimitWorkers::default()).as_deref(),
        Some(
            "a running session applies a lower value to each change it begins to admit after it \
             confirms the value; one change already in admission can complete under the earlier \
             value; a client or a paired device that is already connected holds itself to the \
             value it was told, so a higher value reaches it up to that value at once and beyond \
             it only when it reconnects"
        )
    );
    let count = "limits.attachments_per_host";
    let workers = ceilings::LimitWorkers {
        unsupported: 2,
        unconfirmed: 3,
        ..ceilings::LimitWorkers::default()
    };
    assert_eq!(limit_words(count, held, false, workers), None);
}

/// KR-REQ-09.22: a limit a reading refuses keeps the number last accepted, shows that number as in
/// force and keeps its refusal first among its words; the limits it can use take the document's
/// numbers.
#[test]
fn a_refused_limit_keeps_the_number_last_accepted_and_its_refusal_comes_first() {
    let held = AcceptedLimits {
        input_frame_bytes: 4_096,
        ..AcceptedLimits::default()
    };
    let by_hand = ConfigurationCeilings {
        limits: Some(ConfiguredLimits {
            input_frame_bytes: Nullable::some(100),
            outstanding_mutations: Nullable::some(2),
            ..ConfiguredLimits::default()
        }),
        ..ConfigurationCeilings::default()
    };
    let checked = ceilings::limits(&by_hand, false);
    let decided = AcceptedLimits::decided(&checked, held);
    assert_eq!(decided.input_frame_bytes, 4_096, "the refused limit stays");
    assert_eq!(decided.outstanding_mutations, 2, "the usable one is taken");
    assert_eq!(decided.control_frame_bytes, 1_048_576);

    let report = ceilings::enforced_limits(
        checked,
        EnforcedLimits {
            value: decided,
            from_document: true,
            narrowed: LimitsNarrowed::of(decided),
        },
        ceilings::LimitWorkers {
            unsupported: 0,
            unconfirmed: 1,
            ..ceilings::LimitWorkers::default()
        },
    );
    let input = report.input_frame_bytes;
    assert!(input.refused);
    assert_eq!(input.value, 4_096);
    let words = input.narrowed_by.expect("the words").render();
    assert!(
        words.starts_with("limits.input_frame_bytes is 100 bytes; the lowest this host accepts"),
        "{words}"
    );
    assert!(
        words.contains(
            "; 1 running session has not yet confirmed this value, so its endpoint may still hold \
             an earlier one; this host is still enforcing the number it last accepted, because \
             this document did not decide it; connections already open keep"
        ),
        "a limit the reading refused is not one it decided: {words}"
    );
}

/// KR-REQ-09.22: a refused limit whose number in force is the compiled maximum has its refusal and
/// nothing about a number still enforced, as every row at its maximum has none.
#[test]
fn a_refused_limit_held_at_its_maximum_says_nothing_of_a_number_still_enforced() {
    let by_hand = ConfigurationCeilings {
        limits: Some(ConfiguredLimits {
            send_queue_bytes: Nullable::some(5),
            ..ConfiguredLimits::default()
        }),
        ..ConfigurationCeilings::default()
    };
    let checked = ceilings::limits(&by_hand, false);
    let held = AcceptedLimits::decided(&checked, AcceptedLimits::default());
    let report = ceilings::enforced_limits(
        checked,
        EnforcedLimits {
            value: held,
            from_document: true,
            narrowed: LimitsNarrowed::of(held),
        },
        ceilings::LimitWorkers::default(),
    );
    let words = report
        .send_queue_bytes
        .narrowed_by
        .expect("the refusal")
        .render();
    assert!(
        words.starts_with("limits.send_queue_bytes is 5 bytes; the lowest this host accepts"),
        "{words}"
    );
    assert!(!words.contains("still enforcing"), "{words}");
}

/// KR-REQ-09.22: a limit that was lower at some time since the daemon started keeps the words about
/// connections that are already open when it is at its maximum again, each limit by itself; one
/// that was never lower has none; the sessions' words come before them.
#[test]
fn a_limit_that_was_lower_keeps_the_words_about_open_connections_at_its_maximum() {
    let open = "connections already open keep the frame size, input size and send queue they \
                negotiated until they reconnect";
    let mutations = "a running session applies a lower value to each change it begins to admit \
                     after it confirms the value; one change already in admission can complete \
                     under the earlier value; a client or a paired device that is already \
                     connected holds itself to the value it was told, so a higher value reaches it \
                     up to that value at once and beyond it only when it reconnects";
    let maximum = AcceptedLimits::default();
    let was_lower = LimitsNarrowed {
        input_frame_bytes: true,
        outstanding_mutations: true,
        ..LimitsNarrowed::default()
    };
    let none = ceilings::LimitWorkers::default();
    let words = |key: &str, narrowed: LimitsNarrowed, workers| {
        limit_words_narrowed(key, maximum, true, narrowed, workers)
    };

    assert_eq!(
        words("limits.input_frame_bytes", was_lower, none).as_deref(),
        Some(open)
    );
    assert_eq!(
        words("limits.outstanding_mutations", was_lower, none).as_deref(),
        Some(mutations),
        "the mutation limit has its own closing words"
    );
    for never_lower in ["limits.control_frame_bytes", "limits.send_queue_bytes"] {
        assert_eq!(words(never_lower, was_lower, none), None, "{never_lower}");
    }
    assert_eq!(
        words("limits.input_frame_bytes", LimitsNarrowed::default(), none),
        None,
        "a daemon that never held a lower number has nothing to say"
    );
    let two_unconfirmed = ceilings::LimitWorkers {
        unconfirmed: 2,
        ..none
    };
    assert_eq!(
        words("limits.input_frame_bytes", was_lower, two_unconfirmed).as_deref(),
        Some(
            format!(
                "2 running sessions have not yet confirmed this value, so their endpoints may \
                 still hold an earlier one; {open}"
            )
            .as_str()
        )
    );
    assert_eq!(
        limit_words_narrowed("limits.input_frame_bytes", maximum, false, was_lower, none)
            .as_deref(),
        Some(open),
        "a number at its maximum is not a number still enforced"
    );
}

/// KR-REQ-09.22: a number below its maximum sets the limit's flag, and raising the numbers keeps
/// every flag that was set, so that a daemon forgets a lower number only by starting again.
#[test]
fn a_flag_set_by_a_lower_number_is_kept_when_the_numbers_are_raised() {
    let maximum = AcceptedLimits::default();
    let lower = AcceptedLimits {
        control_frame_bytes: maximum.control_frame_bytes - 1,
        input_frame_bytes: maximum.input_frame_bytes - 1,
        outstanding_mutations: maximum.outstanding_mutations - 1,
        send_queue_bytes: maximum.send_queue_bytes - 1,
        ..maximum
    };
    let every_flag = LimitsNarrowed {
        control_frame_bytes: true,
        input_frame_bytes: true,
        outstanding_mutations: true,
        send_queue_bytes: true,
    };
    assert_eq!(LimitsNarrowed::of(lower), every_flag);
    assert_eq!(LimitsNarrowed::of(maximum), LimitsNarrowed::default());
    assert_eq!(
        LimitsNarrowed::default().with(lower),
        every_flag,
        "a lower number sets its flag"
    );
    assert_eq!(
        every_flag.with(maximum),
        every_flag,
        "a raise to the maximum clears none"
    );
}

/// KR-REQ-09.22: a running session that an earlier run of the daemon started may hold a connection
/// accepted under a lower number, so each of the four rows says what connections that are already
/// open keep while one is open, though every number is its maximum and no lower number was in force
/// since this run started; the words claim no more than the rows' flags do, and come after the
/// sessions' own.
#[test]
fn a_session_of_an_earlier_run_brings_the_words_about_open_connections_to_a_row_at_its_maximum() {
    let open = "connections already open keep the frame size, input size and send queue they \
                negotiated until they reconnect";
    let mutations = "a running session applies a lower value to each change it begins to admit \
                     after it confirms the value; one change already in admission can complete \
                     under the earlier value; a client or a paired device that is already \
                     connected holds itself to the value it was told, so a higher value reaches it \
                     up to that value at once and beyond it only when it reconnects";
    let maximum = AcceptedLimits::default();
    let one_earlier = ceilings::LimitWorkers {
        earlier_run: 1,
        ..ceilings::LimitWorkers::default()
    };
    for (key, words) in [
        ("limits.control_frame_bytes", open),
        ("limits.input_frame_bytes", open),
        ("limits.outstanding_mutations", mutations),
        ("limits.send_queue_bytes", open),
    ] {
        assert_eq!(
            limit_words(key, maximum, true, one_earlier).as_deref(),
            Some(words),
            "{key}"
        );
        assert_eq!(
            limit_words(key, maximum, true, ceilings::LimitWorkers::default()),
            None,
            "{key}: with no session of an earlier run there is nothing to say"
        );
    }
    assert_eq!(
        limit_words("limits.attachments_per_host", maximum, true, one_earlier),
        None,
        "the attachment row carries no such words"
    );
    let with_unconfirmed = ceilings::LimitWorkers {
        unconfirmed: 1,
        earlier_run: 1,
        ..ceilings::LimitWorkers::default()
    };
    assert_eq!(
        limit_words("limits.input_frame_bytes", maximum, true, with_unconfirmed).as_deref(),
        Some(
            format!(
                "1 running session has not yet confirmed this value, so its endpoint may still \
                 hold an earlier one; {open}"
            )
            .as_str()
        ),
        "the sessions' words come first"
    );
}

/// KR-REQ-09.22: a count of the running sessions that could not be taken is said to be unknown on
/// the four rows that carry words, and is not read as none; it replaces the two counts, and the
/// number still enforced and the open connections' words follow it.
#[test]
fn workers_that_could_not_be_counted_are_said_to_be_unknown() {
    let unknown = "the number of running sessions that hold an earlier maximum or have not yet \
                   confirmed this value could not be read, so any running session may still hold \
                   an earlier one; run `kr doctor` again";
    let maximum = AcceptedLimits::default();
    for key in [
        "limits.control_frame_bytes",
        "limits.input_frame_bytes",
        "limits.outstanding_mutations",
        "limits.send_queue_bytes",
    ] {
        assert_eq!(
            limit_words(key, maximum, true, ceilings::LimitWorkers::unread()).as_deref(),
            Some(unknown),
            "{key}"
        );
    }
    assert_eq!(
        limit_words(
            "limits.attachments_per_host",
            maximum,
            true,
            ceilings::LimitWorkers::unread()
        ),
        None
    );
    let narrowed = AcceptedLimits {
        input_frame_bytes: 4_096,
        ..maximum
    };
    let counted_too = ceilings::LimitWorkers {
        unsupported: 2,
        unconfirmed: 3,
        earlier_run: 0,
        unread: true,
    };
    assert_eq!(
        limit_words("limits.input_frame_bytes", narrowed, false, counted_too).as_deref(),
        Some(
            format!(
                "{unknown}; this host is still enforcing the number it last accepted, because \
                 this document did not decide it; connections already open keep the frame size, \
                 input size and send queue they negotiated until they reconnect"
            )
            .as_str()
        ),
        "no count is told beside one that could not be taken"
    );
}

/// A document whose `ceilings.limits` holds `limits`, as a person writing the file leaves it.
fn document_with_limits(limits: ConfiguredLimits) -> ConfigurationDocument {
    ConfigurationDocument {
        ceilings: ConfigurationCeilings {
            limits: Some(limits),
            ..ConfigurationCeilings::default()
        },
        ..ConfigurationDocument::empty()
    }
}

/// KR-REQ-09.22: the document this host keeps as accepted holds the number in force for each limit
/// the reading refused, whatever the reason, and is the document as written everywhere else.
#[test]
fn the_accepted_copy_holds_the_number_in_force_for_each_limit_the_reading_refused() {
    let held = AcceptedLimits {
        input_frame_bytes: 4_096,
        outstanding_mutations: 3,
        ..AcceptedLimits::default()
    };
    let by_hand = document_with_limits(ConfiguredLimits {
        control_frame_bytes: Nullable::some(300_000),
        input_frame_bytes: Nullable::some(100),
        outstanding_mutations: Nullable::some(9),
        attachments_per_host: Nullable::some(4),
        send_queue_bytes: Nullable::null(),
    });
    let kept = held_in(&by_hand, held);
    let limits = kept.ceilings.limits.expect("the members stay");
    assert_eq!(
        limits.control_frame_bytes,
        Nullable::some(300_000),
        "a number inside its range is kept as written"
    );
    assert_eq!(
        limits.input_frame_bytes,
        Nullable::some(4_096),
        "a number below its range is the number in force"
    );
    assert_eq!(
        limits.outstanding_mutations,
        Nullable::some(3),
        "and one above it"
    );
    assert_eq!(
        limits.attachments_per_host,
        Nullable::some(held.attachments_per_host),
        "and the count that is refused whatever its value"
    );
    assert_eq!(
        limits.send_queue_bytes,
        Nullable::null(),
        "a member written as null is not refused"
    );
    let mut as_written = held_in(&by_hand, held);
    as_written.ceilings.limits = by_hand.ceilings.limits;
    assert_eq!(as_written, by_hand, "nothing but the limits is touched");
    let no_limits = ConfigurationDocument::empty();
    assert_eq!(held_in(&no_limits, held), no_limits);
}

/// KR-REQ-09.22: a document that differs from the accepted copy only in a limit the reading refuses
/// is not new, so a refused number left in the file does not make it new at each start.
#[test]
fn a_refused_number_alone_does_not_make_a_document_unaccepted() {
    let held = AcceptedLimits {
        input_frame_bytes: 4_096,
        ..AcceptedLimits::default()
    };
    let accepted = document_with_limits(ConfiguredLimits {
        input_frame_bytes: Nullable::some(4_096),
        ..ConfiguredLimits::default()
    });
    let on_disk = document_with_limits(ConfiguredLimits {
        input_frame_bytes: Nullable::some(100),
        ..ConfiguredLimits::default()
    });
    assert!(!unaccepted(Some(&accepted), Some(&on_disk), held));
}

/// KR-REQ-09.22: any other difference, beside a refused number or without one, leaves the document
/// unaccepted: another ceiling, a limit the reading accepts, the document's own revision, a
/// document the copy lacks and a copy the file lacks.
#[test]
fn a_real_change_beside_a_refused_number_leaves_a_document_unaccepted() {
    let held = AcceptedLimits {
        input_frame_bytes: 4_096,
        ..AcceptedLimits::default()
    };
    let accepted = document_with_limits(ConfiguredLimits {
        input_frame_bytes: Nullable::some(4_096),
        ..ConfiguredLimits::default()
    });
    let refused = ConfiguredLimits {
        input_frame_bytes: Nullable::some(100),
        ..ConfiguredLimits::default()
    };

    let mut other_ceiling = document_with_limits(refused);
    other_ceiling.ceilings.session_limit = Nullable::some(9);
    assert!(
        unaccepted(Some(&accepted), Some(&other_ceiling), held),
        "another ceiling"
    );

    let accepted_limit = document_with_limits(ConfiguredLimits {
        control_frame_bytes: Nullable::some(300_000),
        ..refused
    });
    assert!(
        unaccepted(Some(&accepted), Some(&accepted_limit), held),
        "a limit the reading accepts"
    );

    let mut revised = document_with_limits(refused);
    revised.revision = 7;
    assert!(
        unaccepted(Some(&accepted), Some(&revised), held),
        "the revision"
    );

    let other_number = document_with_limits(ConfiguredLimits {
        input_frame_bytes: Nullable::some(8_192),
        ..ConfiguredLimits::default()
    });
    assert!(
        unaccepted(Some(&accepted), Some(&other_number), held),
        "an accepted number other than the one in force"
    );
    assert!(unaccepted(None, Some(&accepted), held), "no copy");
    assert!(unaccepted(Some(&accepted), None, held), "no file");
    assert!(!unaccepted(None, None, held), "nothing on either side");
}
