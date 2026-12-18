//! Every store the host keeps, as the code declares it, and every other name the host keeps under
//! the state root.
//!
//! A version is the constant its crate writes, never a number typed here. What a store keeps is
//! declared by hand, next to the crate that writes it: a type the protocol generates a schema for
//! by that schema, and a type private to a crate by its definition in the source.

use kr_protocol::update::{Recording, ReleaseStore, StoreScope};

use super::{
    Claim, Kept, Known, KnownIs, Levels, Named, Store, Writers, known_protocol, protocol,
    protocol_at_base,
};

fn version(number: i64) -> u32 {
    u32::try_from(number).expect("a version is a small number")
}

fn sqlite_table(table: &str) -> Recording {
    Recording::SqliteTable {
        table: table.to_owned(),
    }
}

fn member(name: &str, absent: u32) -> Recording {
    Recording::JsonMember {
        member: name.to_owned(),
        absent,
    }
}

fn cbor_member(name: &str, absent: u32) -> Recording {
    Recording::CborMember {
        member: name.to_owned(),
        absent,
    }
}

fn entry(
    store: &str,
    scope: StoreScope,
    path: &str,
    recording: Recording,
    version: u32,
    migrates_from: u32,
) -> ReleaseStore {
    ReleaseStore {
        store: store.to_owned(),
        scope,
        path: path.to_owned(),
        recording,
        version,
        migrates_from,
        reads_through: None,
    }
}

/// `entry`, for a release that reads the store `through` without writing it.
fn reading_through(entry: ReleaseStore, through: u32) -> ReleaseStore {
    ReleaseStore {
        reads_through: Some(through),
        ..entry
    }
}

/// The types a store keeps that the table does not declare yet, each with the store that keeps it and a
/// digest of what it is today. Each store declares its own at its next raise, and deletes its lines.
#[must_use]
pub fn known() -> Vec<Known> {
    use kr_protocol::{account, attention, changeset, identity, sharing, skill};

    let source = |store, name, file, pinned| Known {
        store,
        name,
        is: KnownIs::Source(file),
        pinned,
    };

    // Words the code matches stored text against, and the enums that name them where there are
    // some: the digest holds each enum's definition, so a variant added to one moves it.
    let words_of = |store, name, words: Vec<String>, anchor, enums, pinned| Known {
        store,
        name,
        is: KnownIs::Words(words, anchor, enums),
        pinned,
    };
    // A set whose words are taken from the code itself (an `ALL` and `as_str`) has nothing to anchor
    // and no enum to hold beside it: the words are the enum's. Every set typed in the table says
    // which file writes its words and which enum it stands for, with `&[]` where it has none.
    let words = |store, name, words: Vec<String>, anchor: Option<&'static str>, pinned| {
        assert!(
            anchor.is_none(),
            "{name}: a set with an anchor names its enum: use words_of"
        );
        words_of(store, name, words, anchor, &[], pinned)
    };
    let literal = |words: &[&str]| {
        words
            .iter()
            .map(|word| (*word).to_owned())
            .collect::<Vec<_>>()
    };
    vec![
        // The update record: the release names, and the update channel's root metadata, which the
        // `tough` crate defines and its locked version stands for.
        source(
            "install-record",
            "ReleaseName",
            "crates/kr-protocol/src/update.rs",
            "91bbc30b10d91732394bbfe480fef5bbf3139f8cb0d927090a3f5a374904fe08",
        ),
        Known {
            store: "install-record",
            name: "Root",
            is: KnownIs::Crate("tough"),
            pinned: "f5b947cf662ef8fdff16acb09d75cac6c569657f033d5d3f0327621e8daa8c14",
        },
        Known {
            store: "install-record",
            name: "Signed",
            is: KnownIs::Crate("tough"),
            pinned: "f5b947cf662ef8fdff16acb09d75cac6c569657f033d5d3f0327621e8daa8c14",
        },
        // The installed agent tools record.
        known_protocol::<skill::ChangeOperation>(
            "agent-tools",
            "ChangeOperation",
            "985268b0d22fb13c1fc2ad1decd42d7fed267550734783dc22a1018fc236166a",
        ),
        // What the policy mirror keeps of the policy inside it.
        known_protocol::<account::PolicyAuthorityLink>(
            "policy-mirror",
            "PolicyAuthorityLink",
            "d9aab1ca1f34156f2a5541e55f6bbef63516ea7073ac3ca2f44cc250a20fdc19",
        ),
        known_protocol::<sharing::OfflineValidityPolicy>(
            "policy-mirror",
            "OfflineValidityPolicy",
            "2de9e423e33e137cf44fce90d9474ebeff021e6fcb25eb1c85f55ed13a581c04",
        ),
        // What the restored-policy record keeps of the policy it names.
        known_protocol::<account::PolicyAuthorityLink>(
            "restored-policy",
            "PolicyAuthorityLink",
            "d9aab1ca1f34156f2a5541e55f6bbef63516ea7073ac3ca2f44cc250a20fdc19",
        ),
        known_protocol::<sharing::OfflineValidityPolicy>(
            "restored-policy",
            "OfflineValidityPolicy",
            "2de9e423e33e137cf44fce90d9474ebeff021e6fcb25eb1c85f55ed13a581c04",
        ),
        // The attention store: the words it matches stored text against.
        words_of(
            "attention",
            "process start sources",
            literal(&[
                "linux_proc_stat",
                "macos_proc_bsd_info",
                "windows_process_creation_time",
                "windows_process_start_seconds",
            ]),
            Some("crates/kr-attention/src/store.rs"),
            &[("crates/kr-protocol/src/identity.rs", "ProcessStartSource")],
            "efd94e47ea16145263aeb3fb022c89efda99adbf99f17495bc06cb3dab7e0138",
        ),
        words_of(
            "attention",
            "review subject kinds",
            literal(&["turn", "change_set"]),
            Some("crates/kr-attention/src/store.rs"),
            &[("crates/kr-protocol/src/attention.rs", "ReviewSubject")],
            "caadb9f56cfaf54422e1e9b605c0a25be659299f99c01eb892864eb51e477297",
        ),
        words_of(
            "attention",
            "text kinds",
            literal(&["host", "record"]),
            Some("crates/kr-attention/src/store.rs"),
            &[("crates/kr-attention/src/engine.rs", "Text")],
            "dfc35cf97fb6509566f2c0684824f8cd2a51698f272a510457848a25fbf8ac29",
        ),
        words_of(
            "attention",
            "automation subject kinds",
            literal(&["workflow", "chain"]),
            Some("crates/kr-attention/src/store.rs"),
            &[(
                "crates/kr-protocol/src/attention.rs",
                "AttentionAutomationSubject",
            )],
            "50677eeec032dc58f7ab6e46310dac288493220e0e449c4e3b7f128a9d45a624",
        ),
        words(
            "attention",
            "levels",
            attention::AttentionLevel::ALL
                .iter()
                .map(|word| word.as_str().to_owned())
                .collect(),
            None,
            "a94a1c95f39f0a6395f5eaf7256efe68c942f806129f494c7d0b6bb3c87c03fd",
        ),
        words(
            "attention",
            "routings",
            attention::AttentionRouting::ALL
                .iter()
                .map(|word| word.as_str().to_owned())
                .collect(),
            None,
            "b48e4399501817c47f5b4c88c6b07705a7dd39c94f91be5bf0b193e495514bef",
        ),
        words(
            "attention",
            "notification states",
            attention::NotificationState::ALL
                .iter()
                .map(|word| word.as_str().to_owned())
                .collect(),
            None,
            "09ebe720c0e2dd869bf8de29a9da7d3baf6c8e6cdf1bb4949a77808cdfc95855",
        ),
        words(
            "attention",
            "semantic change kinds",
            attention::SemanticChangeKind::ALL
                .iter()
                .map(|word| word.as_str().to_owned())
                .collect(),
            None,
            "61c6654c47ba6b0a774eb233be4c99d8aeec089608bc720e6deb1fd33a17eb9c",
        ),
        words_of(
            "attention",
            "origin words",
            literal(&["environment"]),
            Some("crates/kr-attention/src/store.rs"),
            &[("crates/kr-attention/src/event.rs", "Origin")],
            "e799e9f01ab42d78a4fd7dcc2d4611e41cfbd1900a5e2c0b620ae7490bfb955c",
        ),
        // The answers the changesets store keeps as the bytes a method answered. Nothing the store
        // declares holds them yet.
        known_protocol::<changeset::ChangesetCaptureResult>(
            "changesets",
            "ChangesetCaptureResult",
            "4829cddce683d8b76ad0c6b373fb0a6b68574c1ac0a128de0c7ffda3bbf640f0",
        ),
        known_protocol::<changeset::ChangesetMaterializeResult>(
            "changesets",
            "ChangesetMaterializeResult",
            "4b6d8e3b2e0004978b8272ad1619231bf297d1bd2af2a1c820bbfc720a5c595d",
        ),
        known_protocol::<changeset::DiffApplyResult>(
            "changesets",
            "DiffApplyResult",
            "abc53b830959780d6135382f1285f66ca4884f25549b1f3394f08e4cccce4087",
        ),
        // The environment's presence record.
        known_protocol::<identity::EnvironmentPresence>(
            "environments",
            "EnvironmentPresence",
            "a07b031cd0381ebcd6a05d6bd312db6de6af43e1bfc92cbb9f85562523a7a3fa",
        ),
        // The startup files an install wrote an entry to.
        source(
            "shell-entries",
            "ShellKind",
            "crates/kr-shell-integration/src/contract/qualification.rs",
            "f26c63cc6c6c50b9cc71b44e302a694c66a91fd6159d7b18e45b518a1409b4bd",
        ),
    ]
}

/// The known types that no source item holds, by the store that keeps each and the type's name: a
/// type a store keeps in a column of words, the document that is the root of a stored value, and
/// the answers a store keeps for a retried call. A known line for one is not stale for want of a
/// holder. A line is exempt for its own store only, so a type kept by two stores is not exempt for
/// the one that stopped keeping it.
#[must_use]
pub fn kept_without_a_holder() -> Vec<(&'static str, &'static str)> {
    vec![
        // The answers a stored action result holds, which `actions.result` keeps as the bytes the
        // method answered.
        ("changesets", "ChangesetCaptureResult"),
        ("changesets", "ChangesetMaterializeResult"),
        ("changesets", "DiffApplyResult"),
    ]
}

/// Every known type that no source item holds, with the store that keeps it: the answers the
/// registry keeps for the methods that keep one, and [`kept_without_a_holder`].
#[must_use]
pub fn stored_elsewhere() -> Vec<(&'static str, &'static str)> {
    retained_answers()
        .iter()
        .map(|(_, answer)| ("registry", *answer))
        .chain(kept_without_a_holder())
        .collect()
}

/// The type of the answer the registry keeps for each method that has it kept, by the type's name:
/// the method's answer, as `kr_controller::service::RETAINED_AUTHORITY_ANSWERS` and
/// `RETAINED_MACHINE_ANSWERS` name the methods.
#[must_use]
pub fn retained_answers() -> Vec<(kr_protocol::method::Method, &'static str)> {
    use kr_protocol::method::Method;

    vec![
        (Method::GrantCreate, "GrantCreateResult"),
        (Method::GrantRedeem, "GrantRedeemResult"),
        (Method::GrantRevoke, "RevocationResult"),
        (Method::GrantTransfer, "GrantTransferResult"),
        (Method::DeviceRevoke, "RevocationResult"),
        (
            Method::DevicePreviewKeyUpdate,
            "DevicePreviewKeyUpdateResult",
        ),
        (
            Method::DeliveryDestinationConfigure,
            "DeliveryDestinationConfigureResult",
        ),
        (
            Method::DeliveryDestinationRemove,
            "DeliveryDestinationRemoveResult",
        ),
        (
            Method::DeliveryDestinationSecretSet,
            "DeliveryDestinationSecretSetResult",
        ),
        (Method::VoiceCredentialSet, "VoiceCredentialSetResult"),
        (Method::VoiceCredentialRemove, "VoiceCredentialRemoveResult"),
        (
            Method::VoiceCredentialForgetCalls,
            "VoiceCredentialForgetCallsResult",
        ),
        (Method::DevicePushRegister, "DevicePushRegisterResult"),
        (Method::OrganisationEnrol, "OrganisationEnrolResult"),
        (
            Method::OrganisationExclusiveSet,
            "OrganisationExclusiveSetResult",
        ),
        (Method::OrganisationWithdraw, "RevocationResult"),
        (Method::PrivacySet, "PrivacyReport"),
        (Method::AccountSignIn, "AccountSignInStarted"),
        (Method::AccountSignOut, "AccountSignedOut"),
        (Method::AccountStorageSignIn, "AccountSignInStarted"),
        (Method::AccountStorageSignOut, "AccountSignedOut"),
        (Method::SessionRename, "SessionRenameResult"),
        (Method::DescriptionConfigure, "DescriptionSetup"),
        (Method::DescriptionDownload, "DescriptionSetup"),
        (Method::EnvironmentEnrol, "EnvironmentEnrolResult"),
        (Method::EnvironmentForget, "EnvironmentForgetResult"),
        (Method::EnvironmentRefresh, "EnvironmentRefreshResult"),
        (Method::HostUpdateHandover, "HostUpdateHandoverResult"),
        (Method::MachineJoin, "MachineStepResult"),
        (Method::MachineMerge, "MachineStepResult"),
        (Method::MachineSplit, "MachineStepResult"),
    ]
}

/// Every store, in the order of their names.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn table() -> Vec<Store> {
    use kr_controller::registry::LaunchPhase;
    use kr_protocol::{
        account, action, archive, attention, automation, catalogue, changeset, delivery, describe,
        desktop, error, grant, host_account, hostinfo, identity, invitation, machine, mailbox,
        organisation, pairing, privacy, project, push, session, sharing, skill, test_report,
        transfer, voice, voice_credential, voice_host,
    };

    let mut stores = vec![
        // The store of releases itself.
        Store {
            levels: None,
            writers: Writers::Update,
            entry: entry(
                "install-record",
                StoreScope::Install,
                "install.json",
                member("format", 0),
                kr_cli::update::RECORD_FORMAT,
                kr_cli::update::OLDEST_RECORD_FORMAT,
            ),
            owned: Vec::new(),
            kept: vec![
                Kept::Source(
                    "crates/kr-cli/src/update/mod.rs",
                    &[
                        "Record",
                        "Transaction",
                        "Abandoned",
                        "TransactionState",
                        "Restart",
                        "Start",
                    ],
                ),
                protocol::<kr_protocol::update::PathVariable>("PathVariable"),
            ],
        },
        // The startup files an install wrote an entry to, which a removal works from.
        Store {
            levels: None,
            writers: Writers::Barred(&kr_shell_integration::host::startup::ENTRY_WRITTEN),
            entry: entry(
                kr_shell_integration::host::startup::ENTRY_WRITTEN.store,
                StoreScope::StateRoot,
                "shell-entries.json",
                member("version", 0),
                kr_shell_integration::host::startup::ENTRY_WRITTEN.version,
                0,
            ),
            owned: Vec::new(),
            kept: vec![Kept::Source(
                "crates/kr-shell-integration/src/host/startup.rs",
                &["Recorded", "RecordedEntry"],
            )],
        },
        // The terminal profiles an install wrote, which a removal works from.
        Store {
            levels: None,
            writers: Writers::Barred(
                &kr_shell_integration::host::terminal_profile::record::PROFILE_WRITTEN,
            ),
            entry: entry(
                kr_shell_integration::host::terminal_profile::record::PROFILE_WRITTEN.store,
                StoreScope::StateRoot,
                "terminal-profiles.json",
                member("version", 0),
                kr_shell_integration::host::terminal_profile::record::PROFILE_WRITTEN.version,
                kr_shell_integration::host::terminal_profile::record::OLDEST_PROFILE_RECORD_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![
                Kept::Source(
                    "crates/kr-shell-integration/src/host/terminal_profile/record.rs",
                    &[
                        "Recorded",
                        "RecordedProfile",
                        "Pending",
                        "EarlierDefault",
                        "DefaultPlace",
                        "DefaultWrite",
                        "Wrote",
                        "FileWrote",
                        "SettingsWrote",
                        "RecordedKey",
                        "RecordedList",
                        "PreferencesWrote",
                    ],
                ),
                Kept::Source(
                    "crates/kr-shell-integration/src/host/terminal_profile/mod.rs",
                    &["ProfileTerminal"],
                ),
            ],
        },
        // The environment's own state directory.
        Store {
            levels: None,
            writers: Writers::Daemon,
            // This release reads the schema after its own as it finds it, which is the registry
            // the release after this one leaves.
            entry: reading_through(
                entry(
                    "registry",
                    StoreScope::Environment,
                    "registry.sqlite",
                    sqlite_table("schema_version"),
                    version(kr_controller::registry::SCHEMA_VERSION),
                    version(kr_controller::registry::OLDEST_SCHEMA_VERSION),
                ),
                version(kr_controller::registry::READS_THROUGH_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<session::SessionCreateParams>("SessionCreateParams"),
                protocol::<session::ClosureRecord>("ClosureRecord"),
                protocol_at_base::<hostinfo::configuration::ConfigurationDocument>(
                    "ConfigurationDocument",
                    hostinfo::configuration::LEVELLED,
                ),
                protocol::<grant::Grant>("Grant"),
                protocol::<sharing::InvitationPreview>("InvitationPreview"),
                protocol::<sharing::GrantCreateResult>("GrantCreateResult"),
                protocol::<sharing::RevocationResult>("RevocationResult"),
                protocol::<sharing::GrantRedeemResult>("GrantRedeemResult"),
                protocol::<sharing::GrantTransferResult>("GrantTransferResult"),
                protocol::<sharing::DeviceKeysCompleteResult>("DeviceKeysCompleteResult"),
                protocol::<sharing::DevicePreviewKeyUpdateResult>("DevicePreviewKeyUpdateResult"),
                protocol::<machine::MachineStepResult>("MachineStepResult"),
                protocol::<voice::VoiceGrantResult>("VoiceGrantResult"),
                protocol::<voice::VoiceDelegateResult>("VoiceDelegateResult"),
                protocol::<voice::VoiceStartResult>("VoiceStartResult"),
                protocol::<voice::VoiceStopResult>("VoiceStopResult"),
                protocol::<voice_host::VoiceControlResult>("VoiceControlResult"),
                protocol::<voice_host::VoiceContextSendResult>("VoiceContextSendResult"),
                // What the registry keeps for an action it claimed, beside the claim. Each is the
                // answer a repeat of that action is given.
                protocol::<organisation::OrganisationEnrolResult>("OrganisationEnrolResult"),
                protocol::<organisation::OrganisationExclusiveSetResult>(
                    "OrganisationExclusiveSetResult",
                ),
                protocol::<organisation::OrganisationChangeMarker>("OrganisationChangeMarker"),
                protocol::<describe::SessionRenameResult>("SessionRenameResult"),
                protocol::<describe::DescriptionSetup>("DescriptionSetup"),
                protocol::<delivery::DeliveryDestinationSecretSetResult>(
                    "DeliveryDestinationSecretSetResult",
                ),
                protocol::<voice_credential::VoiceCredentialSetResult>("VoiceCredentialSetResult"),
                protocol::<voice_credential::VoiceCredentialRemoveResult>(
                    "VoiceCredentialRemoveResult",
                ),
                protocol::<voice_credential::VoiceCredentialForgetCallsResult>(
                    "VoiceCredentialForgetCallsResult",
                ),
                protocol::<identity::EnvironmentEnrolResult>("EnvironmentEnrolResult"),
                protocol::<identity::EnvironmentForgetResult>("EnvironmentForgetResult"),
                protocol::<identity::EnvironmentRefreshResult>("EnvironmentRefreshResult"),
                protocol::<kr_protocol::update::HostUpdateHandoverResult>(
                    "HostUpdateHandoverResult",
                ),
                protocol::<privacy::PrivacyReport>("PrivacyReport"),
                protocol::<invitation::PairingSecurityEvent>("PairingSecurityEvent"),
                protocol::<pairing::OwnerConfirmationRequest>("OwnerConfirmationRequest"),
                protocol::<pairing::OwnerConfirmationProof>("OwnerConfirmationProof"),
                protocol::<pairing::PresenceAssertion>("PresenceAssertion"),
                // What the signer table's reader matches in its text columns: the key algorithm
                // and the application exactly, the label's byte limit, which the declaration's
                // schema does not carry, and the declaration whose label pattern it applies.
                Kept::Words(
                    "presence signer algorithm, application and label limit",
                    vec![
                        pairing::SecurityKeyAlgorithm::SkSshEd25519
                            .as_str()
                            .to_owned(),
                        pairing::PRESENCE_APPLICATION.to_owned(),
                        pairing::MAX_PRESENCE_SIGNER_LABEL_LEN.to_string(),
                    ],
                ),
                protocol::<pairing::PresenceSignerDeclaration>("PresenceSignerDeclaration"),
                Kept::Source(
                    "crates/kr-controller/src/grants/durable.rs",
                    &[
                        "StoredPolicy",
                        "StoredFeed",
                        "StoredEnrolment",
                        "StoredBinding",
                        "StoredLeaseRecord",
                        "StoredRevocation",
                        "StoredRemoval",
                    ],
                ),
                Kept::Source(
                    "crates/kr-controller/src/net/invitations.rs",
                    &["StoredCommitment"],
                ),
                Kept::Source(
                    "crates/kr-controller/src/net/devices.rs",
                    &["KeyDeclaration"],
                ),
                // What the entries of a revocation's answer read, kept beside the answer.
                Kept::Source(
                    "crates/kr-controller/src/authority/reads.rs",
                    &["Stored", "StoredWorker"],
                ),
                Kept::Words(
                    "methods a recorded pairing action names",
                    kr_controller::service::net::invitations::RECORDED_METHODS
                        .iter()
                        .map(|method| method.as_str().to_owned())
                        .collect(),
                ),
                Kept::Words(
                    "launch phases",
                    LaunchPhase::ALL
                        .iter()
                        .map(|phase| phase.as_str().to_owned())
                        .collect(),
                ),
                // What the registry keeps inside its tables and the answers it keeps for a retried call.
                protocol::<pairing::DevicePublicKeys>("DevicePublicKeys"),
                protocol::<error::ErrorCode>("ErrorCode"),
                protocol::<pairing::ClientBundle>("ClientBundle"),
                protocol::<pairing::ProposedGrant>("ProposedGrant"),
                protocol::<account::PolicyAuthorityLink>("PolicyAuthorityLink"),
                protocol::<sharing::OfflineValidityPolicy>("OfflineValidityPolicy"),
                protocol::<pairing::RevocationRequest>("RevocationRequest"),
                protocol::<push::DevicePushRegisterResult>("DevicePushRegisterResult"),
                protocol::<delivery::DeliveryDestinationConfigureResult>(
                    "DeliveryDestinationConfigureResult",
                ),
                protocol::<delivery::DeliveryDestinationRemoveResult>(
                    "DeliveryDestinationRemoveResult",
                ),
                protocol::<host_account::AccountSignInStarted>("AccountSignInStarted"),
                protocol::<host_account::AccountSignedOut>("AccountSignedOut"),
                // The consumed reasons it stores by their protocol names.
                protocol::<pairing::PairingConsumedReason>("PairingConsumedReason"),
                // The registry's columns of words, each with the enum that names the words kept
                // beside it, so a variant added to one moves the digest.
                Kept::Words(
                    "process start sources",
                    vec![
                        "linux_proc_stat".to_owned(),
                        "macos_proc_bsd_info".to_owned(),
                        "windows_process_creation_time".to_owned(),
                        "windows_process_start_seconds".to_owned(),
                    ],
                ),
                protocol::<identity::ProcessStartSource>("ProcessStartSource"),
                Kept::Words(
                    "invitation states",
                    vec![
                        "open".to_owned(),
                        "locked".to_owned(),
                        "committed".to_owned(),
                        "consumed".to_owned(),
                    ],
                ),
                Kept::Source("crates/kr-pairing/src/platform.rs", &["InvitationState"]),
                Kept::Words(
                    "host owner kinds",
                    vec!["migrated".to_owned(), "first_owner".to_owned()],
                ),
                Kept::Source(
                    "crates/kr-controller/src/net/invitations.rs",
                    &["HostOwner"],
                ),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "attention",
                StoreScope::Environment,
                "attention.sqlite3",
                sqlite_table("attention_schema"),
                version(kr_attention::store::SCHEMA_VERSION),
                version(kr_attention::store::OLDEST_SCHEMA_VERSION),
            ),
            // An earlier build kept the host's clock record in `attention-time.cbor`, a
            // `HostTimeState`. A daemon now takes it into the registry once, when it starts, and
            // removes it. That file and that type leave this entry when the code that takes it in
            // does.
            owned: vec![Claim {
                name: "attention-time.cbor",
                children: &[],
            }],
            kept: vec![
                protocol::<attention::AttentionAcknowledgeResult>("AttentionAcknowledgeResult"),
                protocol::<attention::AttentionQuietHoursResult>("AttentionQuietHoursResult"),
                protocol::<attention::ReviewAcknowledgeResult>("ReviewAcknowledgeResult"),
                protocol::<attention::VisitAcknowledgeResult>("VisitAcknowledgeResult"),
                protocol::<action::HostTimeState>("HostTimeState"),
                // The `source` of the cursors, the gaps, the items and the omitted ranges, and
                // the `record_source` of the items, the changes and the pending inputs, hold one
                // of these, and the store refuses a row that holds another.
                Kept::Words(
                    "attention sources",
                    attention::AttentionSource::ALL
                        .iter()
                        .map(|source| source.as_str().to_owned())
                        .collect(),
                ),
                // The `rule` of every item holds one of these, and the store refuses a row that
                // holds another.
                Kept::Words(
                    "attention rules",
                    attention::AttentionRule::ALL
                        .iter()
                        .map(|rule| rule.as_str().to_owned())
                        .collect(),
                ),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            // This release reads the schema after its own as it finds it: version 8 with the rule
            // for which generation's objects are deleted widened, which the release after this
            // one writes.
            entry: reading_through(
                entry(
                    "backup",
                    StoreScope::Environment,
                    "backup.sqlite",
                    sqlite_table("schema_version"),
                    version(kr_controller::backup::store::SCHEMA_VERSION),
                    version(kr_controller::backup::store::OLDEST_SCHEMA_VERSION),
                ),
                version(kr_controller::backup::store::READS_THROUGH_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: vec![protocol::<archive::ArchiveDescriptor>("ArchiveDescriptor")],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "delivery",
                StoreScope::Environment,
                "delivery.sqlite3",
                sqlite_table("delivery_schema"),
                version(kr_delivery::journal::SCHEMA_VERSION),
                version(kr_delivery::journal::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<push::PushDeliveryRequest>("PushDeliveryRequest"),
                protocol::<mailbox::SealedEnvelope>("SealedEnvelope"),
                protocol::<push::PushAlert>("PushAlert"),
                protocol::<push::PushUrgency>("PushUrgency"),
                Kept::Source(
                    "crates/kr-delivery/src/producer.rs",
                    &["Production", "Notice", "Audience"],
                ),
                Kept::Source("crates/kr-delivery/src/preview.rs", &["PreviewBody"]),
                // What a delivery's row says a signal caused it to be about, and the notice's own
                // copy of it.
                Kept::Source(
                    "crates/kr-delivery/src/signal_limits.rs",
                    &["SignalPush", "Class"],
                ),
                Kept::Source(
                    "crates/kr-delivery/src/journal.rs",
                    &["EventKey", "EventSource", "DeliveryState"],
                ),
                Kept::Source(
                    "crates/kr-delivery/src/destination.rs",
                    &["DestinationKind"],
                ),
                Kept::Source("crates/kr-delivery/src/push.rs", &["NextAction"]),
                Kept::Source("crates/kr-delivery/src/external.rs", &["ContentLine"]),
                // The document a queued external message is stored as, and its interval.
                Kept::Source(
                    "crates/kr-controller/src/push/client.rs",
                    &["StoredMessage", "StoredInterval"],
                ),
                // The words the code matches stored text against. The enums that name them are kept
                // beside them, so a variant added to one moves the digest even when its `ALL` is
                // not changed; the count of how often each word is spelt in the file that writes
                // it, which the pinned digest held, is not part of it.
                Kept::Words(
                    "push suppression reasons",
                    vec!["burst".to_owned(), "sustained".to_owned()],
                ),
                protocol::<push::PushSuppressionReason>("PushSuppressionReason"),
                Kept::Words(
                    "event sources",
                    kr_delivery::journal::EventSource::ALL
                        .iter()
                        .map(|source| source.as_str().to_owned())
                        .collect(),
                ),
                Kept::Words(
                    "delivery states",
                    kr_delivery::journal::DeliveryState::ALL
                        .iter()
                        .map(|state| state.as_str().to_owned())
                        .collect(),
                ),
                Kept::Words(
                    "destination kinds",
                    kr_delivery::destination::DestinationKind::ALL
                        .iter()
                        .map(|kind| kind.as_str().to_owned())
                        .collect(),
                ),
                Kept::Words(
                    "next actions",
                    kr_delivery::push::NextAction::ALL
                        .iter()
                        .map(|next| next.as_str().to_owned())
                        .collect(),
                ),
                // The keys of a queued message's document, not the words of an enum: the two
                // `Stored` items above pin the document's shape.
                Kept::Words(
                    "queued message keys",
                    [
                        "alert",
                        "body",
                        "delivery_id",
                        "interval",
                        "from_ms",
                        "to_ms",
                        "resources",
                        "withheld",
                    ]
                    .iter()
                    .map(|key| (*key).to_owned())
                    .collect(),
                ),
                Kept::Words(
                    "withheld reasons",
                    [
                        "outside_history_scope",
                        "resource_not_granted",
                        "no_production_time",
                    ]
                    .iter()
                    .map(|reason| (*reason).to_owned())
                    .collect(),
                ),
                Kept::Source("crates/kr-delivery/src/external.rs", &["Withheld"]),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "descriptions",
                StoreScope::Environment,
                "descriptions.sqlite3",
                sqlite_table("describe_schema"),
                version(kr_describe::store::SCHEMA_VERSION),
                version(kr_describe::store::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: Vec::new(),
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "privacy",
                StoreScope::Environment,
                "privacy.sqlite3",
                sqlite_table("privacy_schema"),
                version(kr_controller::privacy::SCHEMA_VERSION),
                version(kr_controller::privacy::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: Vec::new(),
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "mailbox-replay",
                StoreScope::Environment,
                "mailbox-replay.sqlite3",
                sqlite_table("mailbox_replay_schema"),
                version(kr_controller::mailbox_reader::record::SCHEMA_VERSION),
                version(kr_controller::mailbox_reader::record::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: Vec::new(),
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "capability-answers",
                StoreScope::Environment,
                "capability-answers.sqlite3",
                sqlite_table("capability_answers_schema"),
                version(kr_controller::capability_answers::SCHEMA_VERSION),
                version(kr_controller::capability_answers::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            // The answer a repeat of a request for the disclosed checks is given, kept for 30 days.
            kept: vec![protocol::<desktop::CapabilityChecks>("CapabilityChecks")],
        },
        // The hold a device's voice start leaves while its outcome may be unknown. A release that
        // does not name the file never opens it, so a rollback loses the hold and an update again
        // finds the rows the earlier release left.
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "voice-start-holds",
                StoreScope::Environment,
                kr_controller::voice_start_holds::VOICE_START_HOLDS_RECORD,
                sqlite_table("voice_start_holds_schema"),
                version(kr_controller::voice_start_holds::SCHEMA_VERSION),
                version(kr_controller::voice_start_holds::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: Vec::new(),
        },
        // What this host read out of the test reports a workflow's suite wrote, beside the result
        // the change-set store records for the run. A release that does not name the file records
        // its results without a report and loses nothing it protected.
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "test-reports",
                StoreScope::Environment,
                "test-reports.sqlite3",
                sqlite_table("test_reports_schema"),
                version(kr_controller::test_reports::SCHEMA_VERSION),
                version(kr_controller::test_reports::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: vec![protocol::<test_report::TestReport>("TestReport")],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "own-key-calls",
                StoreScope::Environment,
                "own-key-calls.sqlite3",
                sqlite_table("own_key_call_schema"),
                version(kr_controller::voice::own_key_calls::SCHEMA_VERSION),
                version(kr_controller::voice::own_key_calls::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: vec![Kept::Words(
                "the states an own-key call is stored with",
                kr_controller::voice::own_key_calls::STATES
                    .iter()
                    .map(|state| (*state).to_owned())
                    .collect(),
            )],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "relay-leases",
                StoreScope::Environment,
                "relay-leases.sqlite3",
                sqlite_table("relay_lease_schema"),
                version(kr_controller::relay_leases::record::SCHEMA_VERSION),
                version(kr_controller::relay_leases::record::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: vec![Kept::Words(
                "the reasons an ending is stored with",
                kr_controller::relay_leases::record::REASONS
                    .iter()
                    .map(|reason| (*reason).to_owned())
                    .collect(),
            )],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "machine-listing",
                StoreScope::Environment,
                "machine-listing.sqlite3",
                sqlite_table("machine_listing_schema"),
                version(kr_controller::machine_listing::record::SCHEMA_VERSION),
                version(kr_controller::machine_listing::record::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: vec![Kept::Words(
                "the results a listing is stored with",
                kr_controller::machine_listing::record::RESULTS
                    .iter()
                    .map(|result| (*result).to_owned())
                    .collect(),
            )],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "workflows",
                StoreScope::Environment,
                "workflows.db",
                Recording::SqliteUserVersion,
                kr_automation::store::WORKFLOW_SCHEMA_VERSION,
                kr_automation::store::WORKFLOW_OLDEST_SCHEMA_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<automation::WorkflowDefinition>("WorkflowDefinition"),
                // The code a refused workflow action keeps in `action_records.error_code`, read back as
                // the code it names.
                protocol::<error::ErrorCode>("ErrorCode"),
                protocol::<automation::NodeOutput>("NodeOutput"),
                protocol::<automation::WorkflowInstallResult>("WorkflowInstallResult"),
                protocol::<automation::WorkflowEnableResult>("WorkflowEnableResult"),
                protocol::<automation::WorkflowPauseResult>("WorkflowPauseResult"),
                protocol::<automation::WorkflowRunResult>("WorkflowRunResult"),
                protocol::<automation::NodeStatus>("NodeStatus"),
                protocol::<automation::ShellCommandParams>("ShellCommandParams"),
                protocol::<automation::RunTestsParams>("RunTestsParams"),
                protocol::<automation::RequestReviewParams>("RequestReviewParams"),
                protocol::<automation::AttentionNoticeParams>("AttentionNoticeParams"),
                protocol::<session::SessionCreateParams>("SessionCreateParams"),
                // The status a run is stored with, and the parameters of the nodes a stored
                // definition holds, which admission decodes again at each run.
                protocol::<automation::WorkflowRunStatus>("WorkflowRunStatus"),
                protocol::<changeset::ChangesetMaterializeParams>("ChangesetMaterializeParams"),
                protocol::<changeset::ChangesetCaptureParams>("ChangesetCaptureParams"),
                // The apply node's parameters as the store froze them, which are not the method's.
                protocol::<kr_automation::definition::StoredApplyParams>("StoredApplyParams"),
                Kept::Source(
                    "crates/kr-automation/src/store.rs",
                    &["StoredEvent", "JournalEventKind", "EventChain"],
                ),
                // The start of the text a node's receipt keeps for a refusal of its chain's
                // budget, which a rearm reads back to find the runs the budget paused.
                Kept::Words(
                    "the start of a chain's refusal text",
                    vec![kr_automation::error::CHAIN_REFUSAL_PREFIX.to_owned()],
                ),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "workflow-resources",
                StoreScope::Environment,
                "workflow-resources.db",
                Recording::SqliteUserVersion,
                kr_automation::resources::RESOURCES_SCHEMA_VERSION,
                kr_automation::resources::RESOURCES_OLDEST_SCHEMA_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<automation::WorkflowActionKind>("WorkflowActionKind"),
                protocol::<identity::ProcessStartIdentity>("ProcessStartIdentity"),
                protocol::<identity::BootIdentity>("BootIdentity"),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "catalogue",
                StoreScope::Environment,
                "catalogue/catalogue.sqlite3",
                Recording::SqliteUserVersion,
                version(kr_plugin_catalogue::db::SCHEMA_VERSION),
                version(kr_plugin_catalogue::db::OLDEST_SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<hostinfo::configuration::EnrolmentBudgets>("EnrolmentBudgets"),
                protocol::<catalogue::CatalogueAddResult>("CatalogueAddResult"),
                protocol::<catalogue::CatalogueSyncResult>("CatalogueSyncResult"),
                protocol::<catalogue::CataloguePinResult>("CataloguePinResult"),
                protocol::<catalogue::CatalogueRemoveResult>("CatalogueRemoveResult"),
                protocol::<catalogue::PluginInstallResult>("PluginInstallResult"),
                protocol::<catalogue::PluginRemoveResult>("PluginRemoveResult"),
                protocol::<catalogue::PluginPinResult>("PluginPinResult"),
                protocol::<catalogue::PluginEnableResult>("PluginEnableResult"),
                protocol::<catalogue::PluginGrantResult>("PluginGrantResult"),
                protocol::<kr_protocol::error::ProtocolError>("ProtocolError"),
                protocol::<kr_plugin_sdk::capability::CapabilityRequest>("CapabilityRequest"),
                protocol::<kr_protocol::ids::EnvironmentId>("EnvironmentId"),
                protocol::<kr_protocol::ids::PluginId>("PluginId"),
                protocol::<kr_protocol::scalars::Uuid>("Uuid"),
                Kept::Source("crates/kr-plugin-catalogue/src/db.rs", &["SetupHistory"]),
                Kept::Source("crates/kr-plugin-sdk/src/digest.rs", &["PayloadDigest"]),
                Kept::Words(
                    "setup records",
                    [
                        "environment-new-<EnvironmentId>",
                        "1 <EnvironmentId> allocated\n",
                        "1 <EnvironmentId> <Uuid>\n",
                        "setup:pending=<EnvironmentId>",
                        "setup:checkpoint=<Uuid>",
                        "setup:origin=<EnvironmentId>|retired",
                        "setup:key=<EnrolmentKey>",
                        "setup:lineage=1|tester",
                        "tester_origin:<EnrolmentKey>=1",
                        "setup:decision:<EnvironmentId>:<PluginId>=0:<PayloadDigest>|1:<PayloadDigest>|changed",
                    ]
                    .map(str::to_owned)
                    .to_vec(),
                ),
                Kept::Source(
                    "crates/kr-plugin-catalogue/src/repository.rs",
                    &["EnrolmentKey", "RepositoryKind"],
                ),
                Kept::Words("repository kinds", {
                    use kr_plugin_catalogue::RepositoryKind::{
                        Community, Local, Mirror, Official, Vendor,
                    };
                    [Official, Vendor, Community, Local, Mirror]
                        .into_iter()
                        .map(|kind| kind.as_str().to_owned())
                        .collect()
                }),
                Kept::Source(
                    "crates/kr-plugin-catalogue/src/trust.rs",
                    &["MetadataVersions"],
                ),
                Kept::Words(
                    "capability names",
                    kr_plugin_sdk::capability::PluginCapability::ALL
                        .iter()
                        .map(|capability| capability.as_str().to_owned())
                        .collect(),
                ),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "changesets",
                StoreScope::Environment,
                "changesets/changesets.sqlite",
                sqlite_table("schema_version"),
                version(kr_changeset::store::SCHEMA_VERSION),
                version(kr_changeset::store::OLDEST_SCHEMA_VERSION),
            ),
            owned: vec![Claim {
                name: "changesets",
                children: &["objects", "materialisations", "staging"],
            }],
            kept: vec![
                protocol::<changeset::ChangeSetVersionRecord>("ChangeSetVersionRecord"),
                // The code a refused action keeps in `actions.error_code`.
                protocol::<error::ErrorCode>("ErrorCode"),
                protocol::<changeset::MaterialisationRecord>("MaterialisationRecord"),
                protocol::<changeset::MaterialisationResult>("MaterialisationResult"),
                protocol::<changeset::CapturedPath>("CapturedPath"),
                protocol::<changeset::Exclusion>("Exclusion"),
                Kept::Source(
                    "crates/kr-changeset/src/version.rs",
                    &["Manifest", "DeletedPath"],
                ),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "projects",
                StoreScope::Environment,
                "projects/projects.sqlite",
                sqlite_table("schema_version"),
                version(kr_project::store::SCHEMA_VERSION),
                version(kr_project::store::OLDEST_SCHEMA_VERSION),
            ),
            owned: vec![Claim {
                name: "projects",
                children: &["git-profile"],
            }],
            kept: vec![
                protocol::<project::ProjectInitResult>("ProjectInitResult"),
                protocol::<project::ProjectCloneResult>("ProjectCloneResult"),
                protocol::<project::ProjectAdoptResult>("ProjectAdoptResult"),
                protocol::<project::ProjectOperationCancelResult>("ProjectOperationCancelResult"),
                protocol::<project::WorkspaceCreateResult>("WorkspaceCreateResult"),
                protocol::<project::WorkspaceRemoveResult>("WorkspaceRemoveResult"),
                protocol::<project::ProjectLocationAuthoriseResult>(
                    "ProjectLocationAuthoriseResult",
                ),
                protocol::<project::ProjectLocationWithdrawResult>("ProjectLocationWithdrawResult"),
                protocol::<project::ProjectLocationAttachResult>("ProjectLocationAttachResult"),
                protocol::<project::ProjectSummary>("ProjectSummary"),
                protocol::<project::OperationRecord>("OperationRecord"),
                Kept::Source("crates/kr-project/src/service.rs", &["CreationAnswer"]),
                Kept::Words(
                    "stored text of the project store",
                    kr_project::store::vocabularies(),
                ),
            ],
        },
        // The time each part of a session's retained output was produced, which a session's worker
        // keeps beside its spool. A worker is a program of its own: no lock an update holds keeps it
        // off the file between the update's check and its switch.
        Store {
            levels: None,
            writers: Writers::Commands,
            entry: entry(
                "output-times",
                StoreScope::Environment,
                "output-times/*.sqlite",
                sqlite_table("times_schema"),
                version(kr_worker::output_times::VERSION),
                version(kr_worker::output_times::VERSION),
            ),
            owned: Vec::new(),
            kept: Vec::new(),
        },
        // The binding revision each draft that names an application was written under, which the
        // daemon keeps beside the transfers journal in a store of its own. The transfers claim
        // below covers the file.
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "draft-revisions",
                StoreScope::Environment,
                "transfers/draft-revisions.sqlite3",
                sqlite_table("draft_revisions_schema"),
                version(kr_transfer::revisions::SCHEMA_VERSION),
                version(kr_transfer::revisions::SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: Vec::new(),
        },
        // Which files a prompt carried to a session, under which privacy generation and when, and
        // the fence a restart-bound start raises over what the store held, which the daemon keeps
        // beside the transfers journal in a store of its own. The transfers claim below covers
        // the file.
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "prompt-markers",
                StoreScope::Environment,
                "transfers/prompt-markers.sqlite3",
                sqlite_table("prompt_markers_schema"),
                version(kr_transfer::prompt_markers::SCHEMA_VERSION),
                version(kr_transfer::prompt_markers::SCHEMA_VERSION),
            ),
            owned: Vec::new(),
            kept: Vec::new(),
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            // A journal at version 6, which a build that kept a draft's binding revision in a
            // column of the journal wrote, is migrated: the daemon of this release keeps the
            // revisions in the store beside the journal and brings the journal to the current
            // version when it starts, and a rollback brings a journal at version 7, or at version
            // 6, back to version 5 before the release before is checked. This release reads
            // nothing through a version above the one it writes, so a journal that this release
            // started, at the current version, is refused by the release before it, which writes
            // and reads below it: no step goes back from it. Remove the step from version 6, and
            // the rollback of it, once no supported upgrade can start from a journal at version 6.
            entry: entry(
                "transfers",
                StoreScope::Environment,
                "transfers/transfers.sqlite",
                sqlite_table("schema_version"),
                version(kr_transfer::store::SCHEMA_VERSION),
                version(kr_transfer::store::OLDEST_SCHEMA_VERSION),
            ),
            owned: vec![Claim {
                name: "transfers",
                children: &["*"],
            }],
            kept: vec![
                protocol::<transfer::UploadBeginResult>("UploadBeginResult"),
                protocol::<transfer::UploadChunkResult>("UploadChunkResult"),
                protocol::<transfer::UploadFinishResult>("UploadFinishResult"),
                protocol::<transfer::UploadCancelResult>("UploadCancelResult"),
                protocol::<transfer::DraftCreateResult>("DraftCreateResult"),
                protocol::<transfer::DraftUpdateResult>("DraftUpdateResult"),
                protocol::<transfer::DraftDiscardResult>("DraftDiscardResult"),
                protocol::<transfer::AgentDraftAddAttachmentResult>(
                    "AgentDraftAddAttachmentResult",
                ),
                protocol::<transfer::AttachmentPreview>("AttachmentPreview"),
                Kept::Source("crates/kr-transfer/src/store.rs", &["SnapshotState"]),
                Kept::Words("snapshot states", {
                    use kr_transfer::store::SnapshotState::{
                        Expired, Failed, Open, Released, Reserving,
                    };
                    [Reserving, Open, Failed, Expired, Released]
                        .into_iter()
                        .map(|state| state.as_str().to_owned())
                        .collect()
                }),
                Kept::Source("crates/kr-transfer/src/store/pastes.rs", &["PasteRecord"]),
                Kept::Words("paste settlements", {
                    use kr_transfer::store::PasteRecord::{
                        Claimed, Pasted, Refused, Restored, Unknown, Withheld,
                    };
                    [Claimed, Pasted, Restored, Refused, Unknown, Withheld]
                        .into_iter()
                        .map(|record| record.as_str().to_owned())
                        .collect()
                }),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "environments",
                StoreScope::Environment,
                "environments.json",
                member("version", 0),
                kr_controller::bridge::store::RECORD_VERSION,
                0,
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<kr_protocol::identity::EnvironmentEnrolment>("EnvironmentEnrolment"),
                Kept::Source(
                    "crates/kr-controller/src/bridge/store.rs",
                    &[
                        "Record",
                        "Observation",
                        "ScopedChannel",
                        "EnrolmentInstance",
                    ],
                ),
            ],
        },
        // The policies the owner applied for the organisations the host is enrolled in. An earlier
        // release does not name this store, and the registry, which it reads, holds none of it.
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                kr_controller::grants::applied::STORE_NAME,
                StoreScope::Environment,
                "organisation-policy.json",
                member("version", 0),
                kr_controller::grants::applied::RECORD_VERSION,
                kr_controller::grants::applied::RECORD_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![Kept::Source(
                "crates/kr-controller/src/grants/applied.rs",
                &["Record", "StoredAppliedPolicy"],
            )],
        },
        // The launch commands the owner saved on this host. A release of level 0.78 before
        // `+436eb15f7fc2` (48 of the 50) does not name this store, so it leaves the file alone and
        // its launch buttons offer the installed agents only; the buttons return at the next
        // update. The other two name it.
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                kr_controller::launch_commands::STORE_NAME,
                StoreScope::Environment,
                kr_controller::launch_commands::FILE_NAME,
                member("version", 0),
                kr_controller::launch_commands::RECORD_VERSION,
                kr_controller::launch_commands::RECORD_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![Kept::Source(
                "crates/kr-controller/src/launch_commands.rs",
                &["Record", "StoredLaunchCommand"],
            )],
        },
        // The last search path a `kr` command reported, kept so that a restart keeps it. An earlier
        // release does not name this store and leaves the file alone; its daemon holds the report
        // in memory only.
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                kr_controller::search_path::STORE_NAME,
                StoreScope::Environment,
                kr_controller::search_path::FILE_NAME,
                member("version", 0),
                kr_controller::search_path::RECORD_VERSION,
                kr_controller::search_path::RECORD_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![Kept::Source(
                "crates/kr-controller/src/search_path.rs",
                &["Stored"],
            )],
        },
        // The last policy the host wrote, kept beside the registry so that a registry put back to an
        // earlier state does not bring an older policy back. Every one of the 50 releases of level
        // 0.78 names this store, at the version this release writes.
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "policy-mirror",
                StoreScope::Environment,
                "policy-mirror.cbor",
                cbor_member("version", 0),
                kr_controller::grants::mirror::RECORD_VERSION,
                kr_controller::grants::mirror::RECORD_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![
                Kept::Source("crates/kr-controller/src/grants/mirror.rs", &["Record"]),
                Kept::Source(
                    "crates/kr-controller/src/grants/durable.rs",
                    &[
                        "StoredPolicy",
                        "StoredEnrolment",
                        "StoredBinding",
                        "StoredLeaseRecord",
                    ],
                ),
            ],
        },
        // The record that a restored policy row waits for the person at this machine, kept beside
        // the registry. A release of level 0.78 before `+c2f1c97b3022` (the first two of the 50)
        // does not name this store and neither reads nor writes it; the other 48 name it. The
        // policy it keeps a digest of is the one the mirror above keeps.
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                kr_controller::grants::restored::STORE_NAME,
                StoreScope::Environment,
                "restored-policy.cbor",
                cbor_member("version", 0),
                kr_controller::grants::restored::RECORD_VERSION,
                kr_controller::grants::restored::RECORD_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![
                Kept::Source(
                    "crates/kr-controller/src/grants/restored.rs",
                    &["Record", "Owed", "Target"],
                ),
                Kept::Source(
                    "crates/kr-controller/src/grants/durable.rs",
                    &[
                        "StoredPolicy",
                        "StoredEnrolment",
                        "StoredBinding",
                        "StoredLeaseRecord",
                    ],
                ),
            ],
        },
        // The list of sessions a restore can start again, with the folder each started in and the
        // folder its shell was last read in. A file of a higher version, or one with a member this
        // release does not know at its own version, is left as it is, with nothing written while
        // it stands; a lower version that this release does not read, a damaged file of version 1
        // and bytes that are no list are replaced by the first write of the start. Its file limit
        // is the one of version 1, so a list that would not fit leaves last folders out.
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "restore",
                StoreScope::Environment,
                "restore",
                member("version", 0),
                kr_controller::restore::RECORD_VERSION,
                kr_controller::restore::OLDEST_RECORD_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![
                Kept::Source(
                    "crates/kr-controller/src/restore/record.rs",
                    &["List", "Entry", "Folder", "State"],
                ),
                protocol::<identity::BootIdentity>("BootIdentity"),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "machine-group",
                StoreScope::Environment,
                "machine-group",
                member("version", 0),
                kr_controller::machine::RECORD_VERSION,
                0,
            ),
            owned: Vec::new(),
            kept: vec![Kept::Source(
                "crates/kr-controller/src/machine.rs",
                &["MachineGroup", "Change", "Step"],
            )],
        },
        Store {
            levels: None,
            writers: Writers::Barred(&kr_shell_integration::host::terminal::PREFERENCE_WRITTEN),
            entry: entry(
                kr_shell_integration::host::terminal::PREFERENCE_WRITTEN.store,
                StoreScope::Environment,
                "terminal.json",
                member(
                    kr_shell_integration::host::terminal::PREFERENCE_VERSION_KEY,
                    0,
                ),
                kr_shell_integration::host::terminal::PREFERENCE_WRITTEN.version,
                0,
            ),
            owned: Vec::new(),
            kept: vec![Kept::Words(
                "the preference document",
                vec![
                    kr_shell_integration::host::terminal::PREFERENCE_KEY.to_owned(),
                    kr_shell_integration::host::terminal::PREFERENCE_VERSION_KEY.to_owned(),
                ],
            )],
        },
        Store {
            levels: None,
            writers: Writers::Barred(&kr_cli::service_manager::WRITTEN),
            entry: entry(
                kr_cli::service_manager::WRITTEN.store,
                StoreScope::Environment,
                "controller-service.json",
                member("version", 0),
                kr_cli::service_manager::WRITTEN.version,
                kr_cli::service_manager::RECORD_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![Kept::Source(
                "crates/kr-cli/src/service_manager.rs",
                &["Record", "Manager"],
            )],
        },
        Store {
            levels: None,
            writers: Writers::Barred(&kr_cli::login_item::WRITTEN),
            // This release reads the record as the release after it writes it, with a kind this
            // release does not know refused whole, and writes version 1.
            entry: reading_through(
                entry(
                    kr_cli::login_item::WRITTEN.store,
                    StoreScope::Environment,
                    kr_cli::login_item::RECORD_FILE,
                    member("version", 0),
                    kr_cli::login_item::WRITTEN.version,
                    0,
                ),
                kr_cli::login_item::READS_THROUGH,
            ),
            owned: Vec::new(),
            kept: vec![
                Kept::Source(
                    "crates/kr-cli/src/login_item/record.rs",
                    &["Record", "Pending", "Operation"],
                ),
                Kept::Source("crates/kr-cli/src/login_item/render.rs", &["Kind"]),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "native-bridges",
                StoreScope::Environment,
                "native-bridges/*.json",
                member("version", 0),
                kr_controller::catalogue::native_bridge::JOURNAL_VERSION,
                kr_controller::catalogue::native_bridge::JOURNAL_VERSION,
            ),
            owned: Vec::new(),
            kept: vec![
                Kept::Source(
                    "crates/kr-controller/src/catalogue/native_bridge/journal.rs",
                    &[
                        "Journal",
                        "State",
                        "Release",
                        "RecordedFacts",
                        "Removal",
                        "Change",
                        "Staging",
                        "Publication",
                        "Kept",
                    ],
                ),
                Kept::Source(
                    "crates/kr-controller/src/catalogue/native_bridge/tree.rs",
                    &["Identity"],
                ),
                Kept::Source("crates/kr-worker/src/broker/bridge.rs", &["BridgeSurface"]),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "agent-tools",
                StoreScope::Environment,
                "agent-tools/*.json",
                member("version", 0),
                kr_controller::agent_tools::INSTALLATION_RECORD_VERSION,
                0,
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<skill::ChangeManifest>("ChangeManifest"),
                Kept::Source(
                    "crates/kr-controller/src/agent_tools.rs",
                    &["InstallationRecord", "InstallationState"],
                ),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Daemon,
            entry: entry(
                "agent-tool-actions",
                StoreScope::Environment,
                "agent-tools/actions/*.json",
                member("version", 0),
                kr_controller::agent_tools::ACTION_RECORD_VERSION,
                0,
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<skill::AgentTarget>("AgentTarget"),
                protocol::<skill::AgentToolsInstallResult>("AgentToolsInstallResult"),
                protocol::<skill::AgentToolsInstallUserResult>("AgentToolsInstallUserResult"),
                protocol::<skill::AgentToolsRemoveResult>("AgentToolsRemoveResult"),
                Kept::Source(
                    "crates/kr-controller/src/agent_tools.rs",
                    &["ActionRecord", "UserProtection", "ProtectedOperation"],
                ),
            ],
        },
        // The records the client keeps on this device, in the user's state root.
        Store {
            levels: None,
            writers: Writers::Barred(&kr_client::answers::WRITTEN),
            entry: entry(
                kr_client::answers::WRITTEN.store,
                StoreScope::StateRoot,
                "kept-answers/*.answer",
                cbor_member("version", 0),
                kr_client::answers::WRITTEN.version,
                0,
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<kr_protocol::envelope::ActionTarget>("ActionTarget"),
                protocol::<kr_protocol::question::QuestionAnswer>("QuestionAnswer"),
                Kept::Source("crates/kr-client/src/answers.rs", &["AnswerDraft"]),
            ],
        },
        // The identifiers a kept answer went out under, beside the answer, so a reconnect can ask the
        // host what became of each.
        Store {
            levels: None,
            writers: Writers::Barred(&kr_client::sends::WRITTEN),
            entry: entry(
                kr_client::sends::WRITTEN.store,
                StoreScope::StateRoot,
                "kept-answers/*.send",
                cbor_member("version", 0),
                kr_client::sends::WRITTEN.version,
                0,
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<kr_protocol::ids::ActionId>("ActionId"),
                Kept::Source("crates/kr-client/src/sends.rs", &["SendRecord"]),
            ],
        },
        Store {
            levels: None,
            writers: Writers::Barred(&kr_cli::machine::WRITTEN),
            entry: entry(
                kr_cli::machine::WRITTEN.store,
                StoreScope::StateRoot,
                "machine-merge-plan",
                cbor_member("version", 0),
                kr_cli::machine::WRITTEN.version,
                0,
            ),
            owned: Vec::new(),
            kept: vec![
                protocol::<kr_protocol::machine::MachineGroup>("MachineGroup"),
                // The code a merge's recorded step failure names.
                protocol::<error::ErrorCode>("ErrorCode"),
                protocol::<kr_protocol::machine::MachineExpected>("MachineExpected"),
                protocol::<kr_protocol::envelope::MutationRequest>("MutationRequest"),
                protocol::<kr_protocol::identity::EnvironmentEnrolment>("EnvironmentEnrolment"),
                Kept::Source(
                    "crates/kr-cli/src/machine.rs",
                    &["Plan", "PlannedStep", "StepState", "Why", "Reach"],
                ),
            ],
        },
        // The configuration document, wherever the environment keeps it. A document with no
        // `version` member is read as the version its reader writes, and the lock counts it as
        // version 1, which every release that reads this document reads.
        Store {
            levels: Some(Levels {
                release: hostinfo::configuration::THIS_RELEASE,
                document: kr_protocol::schema::schema_for::<
                    hostinfo::configuration::ConfigurationDocument,
                >(),
            }),
            writers: Writers::Barred(&kr_cli::doctor::configuration::WRITTEN),
            // This release reads the version after its own, strictly, as a document of its own
            // version: one that holds a ceiling it lacks is refused whole.
            entry: reading_through(
                entry(
                    kr_cli::doctor::configuration::WRITTEN.store,
                    StoreScope::Configuration,
                    "config.json",
                    member("version", 1),
                    kr_cli::doctor::configuration::WRITTEN.version,
                    u32::try_from(hostinfo::configuration::OLDEST_VERSION).expect("a small number"),
                ),
                u32::try_from(hostinfo::configuration::READS_THROUGH).expect("a small number"),
            ),
            owned: Vec::new(),
            kept: vec![protocol_at_base::<
                hostinfo::configuration::ConfigurationDocument,
            >(
                "ConfigurationDocument", hostinfo::configuration::LEVELLED
            )],
        },
    ];
    stores.sort_by(|left, right| left.entry.store.cmp(&right.entry.store));
    stores
}

/// Everything else the host keeps under the state root, each with the reason it has no version.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn named() -> Vec<Named> {
    let leaf = |scope, name, reason| Named {
        scope,
        name,
        children: &[],
        opaque: false,
        databases: false,
        reason,
    };
    let content = |scope, name, reason| Named {
        scope,
        name,
        children: &[],
        opaque: true,
        databases: false,
        reason,
    };
    vec![
        leaf(
            StoreScope::StateRoot,
            "environment-id",
            "written once, as text, and never changed: a build reads no other form",
        ),
        leaf(
            StoreScope::StateRoot,
            "environment-new-*",
            "the optional allocation record belongs to catalogue format 4. A missing or unknown record cannot establish setup eligibility",
        ),
        content(
            StoreScope::StateRoot,
            "environments",
            "the state directories of the environments, each of which is named under its own scope",
        ),
        Named {
            scope: StoreScope::StateRoot,
            name: "kept-answers",
            children: &["answers.lock"],
            opaque: false,
            databases: false,
            reason: "the lock a write of a kept answer or of its record of sends holds from reading what it replaces until the new one is in place; empty",
        },
        leaf(
            StoreScope::StateRoot,
            "machine-merge-plan.lock",
            "the lock on the merge plan; empty",
        ),
        content(
            StoreScope::StateRoot,
            "entry-locks",
            "the locks that keep two writers of one startup file apart; empty files",
        ),
        content(
            StoreScope::StateRoot,
            "conversation-claims-1",
            "the locks that keep two launches of one saved conversation apart, across the sessions of the user; empty files named by the digest of the conversation's word, which the workers of every release that carries them open alike",
        ),
        content(
            StoreScope::StateRoot,
            "host",
            "the store of releases on a platform whose default state root holds it; its record is the store install-record, and roots/<digest>.root, roots/<digest>.registered (a command's roots) and roots/<digest>.document (an environment and a path, separated by a NUL byte) are frozen forms (two values separated by a NUL byte) that a change replaces with a file of another name; installer is one line naming the package manager that put the releases there, a file of its own so that the record is as an earlier release wrote it; channel/ holds the newest signed metadata that the update channel has served this host and latest_known_time.json, the latest time the update library saw, at most 16 files of at most 1 MiB, which a later read compares itself with so that a channel that serves older metadata is refused, and which a read replaces file by file only once the channel's root has been checked against the held one; automatic-update.log holds a line for each run of the automatic update, though a line is lost when two runs overlap, is emptied once it is over 1 MiB, and is read by nothing",
        ),
        leaf(
            StoreScope::StateRoot,
            "host-linger",
            "a marker that `kr host linger --enable` turned lingering on for the user, which `kr host linger --disable` reads before it turns it off; a file of four lines: one fixed line, then the device, the file number and the change time of the login manager's file for the user as it was after the enable, which the command compares with that file as it is when it reads the marker, and a reader that finds it absent, unreadable or not of this form takes it as not there",
        ),
        content(
            StoreScope::StateRoot,
            "run",
            "the runtime root on a platform whose default state root holds it; nothing in it outlives a boot",
        ),
        Named {
            scope: StoreScope::StateRoot,
            name: "update-notice",
            children: &[".*.tmp", "last.json", "last.lock", "told"],
            opaque: false,
            databases: false,
            reason: "what the daily notice of a newer host release keeps, none of which decides an update: told is a marker that setup wrote after it said what the daily read does, and without it nothing is read; last.json is a cache of the last read, when it was asked for and the release and sequence the pointer named, and a record that does not read makes a read due; last.lock is the lock that keeps two commands from asking for the same day's read; empty",
        },
        leaf(
            StoreScope::StateRoot,
            ".*.tmp",
            "a temporary file an interrupted write left; nothing reads it",
        ),
        leaf(
            StoreScope::StateRoot,
            ".shell-entries.json.kalareach-lock",
            "the lock `kr shell install` and `kr shell remove` hold on the record of the startup files they changed; empty",
        ),
        leaf(
            StoreScope::StateRoot,
            ".terminal-profiles.json.kalareach-lock",
            "the lock `kr host terminal-profile install` and `kr host terminal-profile remove` hold on the record of the terminal profiles they wrote; empty",
        ),
        leaf(
            StoreScope::Environment,
            "environment",
            "the environment's identity, written once as text and never changed",
        ),
        leaf(
            StoreScope::Environment,
            "controller-identity",
            "a marker that the controller's keys were made, which names the kind of key store; read as absent when it cannot be read",
        ),
        content(
            StoreScope::Environment,
            "host-attempts",
            "the record that each attempt of a command that ends the control daemon keeps, one small JSON file named with the attempt's identity: the command (a stop or a restart), its phase (asking, told, starting or start failed), its process with that process's start identity, the time of the phase and the daemon it stops; a file that cannot be read or parsed is read as none, and a control daemon right after it has bound its endpoints removes every file that does not name it as the daemon to stop",
        ),
        leaf(
            StoreScope::Environment,
            "controller.lock",
            "the daemon's singleton lock, which holds its process number as text",
        ),
        leaf(
            StoreScope::Environment,
            "controller.log",
            "the daemon's log, as text",
        ),
        leaf(
            StoreScope::Environment,
            "boot",
            "the boot the environment last ran in; a record that does not decode is read as none and written again, which costs one pass over sessions of an earlier boot",
        ),
        leaf(
            StoreScope::Environment,
            "release-matrix.json",
            "the last accepted copy of the published release matrix; a file that cannot be read or verified is read as none and written again",
        ),
        leaf(
            StoreScope::Environment,
            "capabilities",
            "the capability revision, a number as text; an environment whose record cannot be read keeps revision zero",
        ),
        leaf(
            StoreScope::Environment,
            "login-session",
            "an earlier release wrote it on Windows; nothing reads it",
        ),
        leaf(
            StoreScope::Environment,
            ".config.lock",
            "the lock on the configuration document; empty",
        ),
        leaf(
            StoreScope::Environment,
            "controller-service-link.json",
            "the one link that the enable of the boot choice made, beside the service definition's record: a file with a version, the unit file and the link's path, which `kr host startup --clear` removes only while the unit file is the one the definition's record names and the path is still a link to it; a reader that finds it absent, unreadable or not of this form takes it as not there, and one that does not fit removes nothing",
        ),
        leaf(
            StoreScope::Environment,
            "controller-service.lock",
            "the lock on the service definition; empty",
        ),
        leaf(
            StoreScope::Environment,
            kr_cli::login_item::LOCK_FILE,
            "the lock on the login item; empty",
        ),
        leaf(
            StoreScope::Environment,
            "terminal.lock",
            "the lock on the saved terminal preference; empty",
        ),
        leaf(
            StoreScope::Environment,
            "power.json",
            "a document the sleep setting used to live in; nothing reads it",
        ),
        leaf(
            StoreScope::Environment,
            ".*.tmp",
            "a temporary file an interrupted write left; nothing reads it",
        ),
        leaf(
            StoreScope::Environment,
            ".machine-group.*",
            "a temporary file an interrupted step left; nothing reads it",
        ),
        leaf(
            StoreScope::Environment,
            "*.partial",
            "a temporary file an interrupted write left; nothing reads it",
        ),
        content(
            StoreScope::Environment,
            "backup",
            "the backup service's staging area: objects in the archive's own formats",
        ),
        content(
            StoreScope::Environment,
            "catalogue",
            "the plugin catalogue's repositories: TUF metadata and package payloads in the formats TUF and the package format fix, and each repository's trust checkpoint under datastore/ in TUF's metadata form; the catalogue's database is the store of that name",
        ),
        content(
            StoreScope::Environment,
            "models",
            "the description model's files and their markers, downloaded content that a marker compared whole with the one expected says is complete",
        ),
        content(
            StoreScope::Environment,
            "terminfo",
            "terminal descriptions compiled from the build's own, written again when absent",
        ),
        content(
            StoreScope::Environment,
            "secrets",
            "the secret store's fallback files, one per name, in the secret store's own format",
        ),
        content(
            StoreScope::Environment,
            "jobs",
            "per-session launch definitions and their diagnostics, named by session and read by every daemon's sweep, so a name does not change",
        ),
        content(
            StoreScope::Environment,
            "workers",
            "one working directory per worker",
        ),
        content(
            StoreScope::Environment,
            "spool",
            "output history, a bounded spool the archive's own rule reads",
        ),
        Named {
            scope: StoreScope::Environment,
            name: "sessions",
            children: &[],
            opaque: true,
            databases: true,
            reason: "the per-session journals, which keep the archive's own rule (kr host import-journals)",
        },
        Named {
            scope: StoreScope::Environment,
            name: "workflow-scratch",
            children: &[],
            opaque: true,
            databases: true,
            reason: "the directories a workflow's commands run in, one for each node and removed when its row in the resource ledger is released unless the removal refuses the tree, which then stays and is named in the daemon's log; what a command writes there is its own",
        },
        content(
            StoreScope::Environment,
            "plugin-cache",
            "compiled plugin components, a cache written again when absent",
        ),
        content(
            StoreScope::Environment,
            "services",
            "plugin service directories",
        ),
    ]
}
