//! The search path a `kr` command reports to the daemon: kept in memory in the order given, bounded,
//! taken from the daemon's own user on its local socket alone, and written nowhere. And the list of
//! agent programs that the daemon finds on it: read by the owner at the machine and by a decision
//! that holds `host.manage`, and holding no path.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kr_protocol::agent_programs::{
    HostAgentProgramsListParams, HostAgentProgramsListResult, HostSearchPathReportParams,
    HostSearchPathReportResult, MAX_SEARCH_PATH_BYTES, MAX_SEARCH_PATH_ENTRIES, ProgramLookup,
};
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Request, Response};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActorId, ConnectionId, EnvironmentId, RequestId};
use kr_protocol::local::BridgeOrigin;
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::scalars::{U64, Uuid};

use super::Controller;
use super::the_fence_at_every_effect::{accepted, admitted, daemon, mutation_of, refusal};

/// A daemon on a tree of its own, and one connection admitted as the daemon's own user.
struct Door {
    controller: Arc<Controller>,
    connection_id: ConnectionId,
    actor_id: ActorId,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
}

impl Door {
    async fn new() -> Self {
        let (temp, controller, _clock) = daemon().await;
        let (connection_id, actor_id) = admitted(&controller).await;
        Self {
            controller,
            connection_id,
            actor_id,
            temp,
        }
    }

    /// The answer to a report of `directories` that `actor` sends, with `origin` where a process
    /// bridge carried it.
    async fn send_as(
        &self,
        actor: &ActorId,
        origin: Option<BridgeOrigin>,
        directories: Vec<String>,
    ) -> ControlFrame {
        let mutation = mutation_of(
            &self.temp,
            Method::HostSearchPathReport,
            ParamsValue::from_typed(&HostSearchPathReportParams { directories }).expect("encodes"),
        );
        let captured = self
            .controller
            .admitted_revision(self.connection_id)
            .expect("the connection is registered");
        self.controller
            .write_method(
                actor,
                &mutation,
                Method::HostSearchPathReport,
                self.connection_id,
                origin,
                Some(accepted(&self.controller)),
                Some(captured),
            )
            .await
            .into_answer_for_test()
    }

    /// The answer to a report that the daemon's own user sends on its local socket.
    async fn send(&self, directories: &[PathBuf]) -> ControlFrame {
        self.send_as(&self.actor_id, None, text(directories)).await
    }

    /// The directories the daemon holds, which are the record's where one stands.
    fn held(&self) -> Vec<PathBuf> {
        self.controller.catalogue().search_path().directories()
    }

    fn has_a_record(&self) -> bool {
        self.controller.catalogue().search_path().has_record()
    }
}

/// The directory `name` below the root, in this platform's own absolute form: `/name` on Unix and
/// `C:\name` on Windows.
fn dir(name: &str) -> PathBuf {
    PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" }).join(name)
}

/// A report of `directories`, as the text the daemon is sent, in the order given.
fn text(directories: &[PathBuf]) -> Vec<String> {
    directories
        .iter()
        .map(|directory| directory.display().to_string())
        .collect()
}

/// What a kept report answers, or a failure of the case where the daemon refused it.
fn kept(frame: &ControlFrame) -> HostSearchPathReportResult {
    match frame {
        ControlFrame::Response(Response {
            outcome: Outcome::Ok(params),
            ..
        }) => params.to_typed().expect("the answer decodes"),
        other => panic!("the report was not kept: {other:?}"),
    }
}

/// The files under `root` with their lengths, as the daemon's tree stands now.
fn files_under(root: &Path) -> BTreeSet<(PathBuf, u64)> {
    let mut found = BTreeSet::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.metadata() {
                Ok(metadata) if metadata.is_dir() => pending.push(entry.path()),
                Ok(metadata) => {
                    found.insert((entry.path(), metadata.len()));
                }
                Err(_) => {}
            }
        }
    }
    found
}

/// How long the case lets pass between two reads of the state root, how many reads in a row must
/// agree for the tree to count as still, and how many reads it makes in all. The agreeing reads
/// span more than the period of the daemon's privacy tick, and the total is a bound of its own: a
/// tree that is written without end fails the case in place of holding it.
const SETTLING_PAUSE: std::time::Duration = std::time::Duration::from_millis(250);
const SETTLING_AGREEING: usize = 6;
const SETTLING_READS: usize = 120;

/// The files under `root` once the daemon has stopped writing them by itself: `SETTLING_AGREEING`
/// reads in a row, `SETTLING_PAUSE` apart, that agree. A daemon goes on with work of its own after
/// it has started (the first pass of its privacy tick, the reconciliations it spawns), and on a
/// busy host that work can land between one reading of its tree and the next, whatever a request
/// did.
async fn settled_files_under(root: &Path) -> BTreeSet<(PathBuf, u64)> {
    let mut last = files_under(root);
    let mut agreeing = 1;
    for _ in 0..SETTLING_READS {
        tokio::time::sleep(SETTLING_PAUSE).await;
        let now = files_under(root);
        if now == last {
            agreeing += 1;
            if agreeing >= SETTLING_AGREEING {
                return now;
            }
        } else {
            agreeing = 1;
            last = now;
        }
    }
    panic!(
        "the files under {} were still changing after {SETTLING_READS} reads",
        root.display()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_from_the_daemons_user_is_kept_and_a_second_report_replaces_the_first() {
    let door = Door::new().await;
    assert!(!door.has_a_record(), "a daemon starts with no record");

    let first = kept(&door.send(&[dir("one"), dir("two")]).await);
    assert_eq!((first.kept, first.dropped), (U64::new(2), U64::new(0)));
    assert_eq!(door.held(), vec![dir("one"), dir("two")]);

    let second = kept(&door.send(&[dir("three")]).await);
    assert_eq!((second.kept, second.dropped), (U64::new(1), U64::new(0)));
    assert_eq!(door.held(), vec![dir("three")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_or_relative_entry_is_dropped_at_the_door() {
    let door = Door::new().await;
    let answered = kept(
        &door
            .send(&[PathBuf::new(), PathBuf::from("relative/bin"), dir("one")])
            .await,
    );
    assert_eq!(
        (answered.kept, answered.dropped),
        (U64::new(1), U64::new(2))
    );
    assert_eq!(door.held(), vec![dir("one")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_over_a_bound_is_refused_whole_and_the_record_stands() {
    let door = Door::new().await;
    kept(&door.send(&[dir("one")]).await);
    // The record's facts at a time well after it: the directories it holds and its age.
    let facts = || {
        door.controller
            .catalogue()
            .search_path()
            .view_at(std::time::Instant::now() + std::time::Duration::from_secs(120))
    };
    let stood = facts();

    let entries = |count: usize| -> Vec<String> {
        text(
            &(0..count)
                .map(|index| dir(&format!("d{index}")))
                .collect::<Vec<_>>(),
        )
    };
    // One directory of exactly `bytes` bytes, in the platform's absolute form.
    let of_bytes = |bytes: usize| -> Vec<String> {
        let root = text(&[dir("")]).remove(0);
        vec![format!("{root}{}", "a".repeat(bytes - root.len()))]
    };

    let over_the_entries = door
        .send_as(&door.actor_id, None, entries(MAX_SEARCH_PATH_ENTRIES + 1))
        .await;
    let refused = refusal(&over_the_entries).expect("a report of too many directories is refused");
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert_eq!(door.held(), vec![dir("one")]);
    assert_eq!(facts(), stood, "an entry count over the bound");

    let over_the_bytes = door
        .send_as(&door.actor_id, None, of_bytes(MAX_SEARCH_PATH_BYTES + 1))
        .await;
    let refused = refusal(&over_the_bytes).expect("a report of too many bytes is refused");
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert_eq!(door.held(), vec![dir("one")]);
    assert_eq!(facts(), stood, "a byte count over the bound");

    // The controls: a report at the entry bound and one of exactly the byte limit are kept whole.
    let answered = kept(
        &door
            .send_as(&door.actor_id, None, entries(MAX_SEARCH_PATH_ENTRIES))
            .await,
    );
    assert_eq!(
        answered.kept,
        U64::new(u64::try_from(MAX_SEARCH_PATH_ENTRIES).expect("a small count"))
    );
    assert_eq!(door.held().len(), MAX_SEARCH_PATH_ENTRIES);
    let answered = kept(
        &door
            .send_as(&door.actor_id, None, of_bytes(MAX_SEARCH_PATH_BYTES))
            .await,
    );
    assert_eq!(
        (answered.kept, answered.dropped),
        (U64::new(1), U64::new(0))
    );
    assert_eq!(door.held().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_writes_nothing_under_the_state_root() {
    let door = Door::new().await;
    let state = door.controller.paths.state_root().to_path_buf();
    // The daemon's own writes after its start end before the first reading and again before the
    // second, so a difference between them is what the two reports left.
    let before = settled_files_under(&state).await;
    kept(&door.send(&[dir("one"), dir("two")]).await);
    kept(&door.send(&[dir("three")]).await);
    let after = settled_files_under(&state).await;
    // The files that stand in one reading and not in the other, each with its length: what the
    // two reports changed, and nothing else of the tree.
    let changed: Vec<&(PathBuf, u64)> = before.symmetric_difference(&after).collect();
    assert!(
        changed.is_empty(),
        "a report changed the files under the state root: {changed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_from_a_paired_device_or_a_process_bridge_is_refused_and_no_record_is_made() {
    let door = Door::new().await;
    let directories = text(&[dir("one")]);

    let from_a_device = door
        .send_as(
            &ActorId::new("device:test").expect("an actor"),
            None,
            directories.clone(),
        )
        .await;
    let refused = refusal(&from_a_device).expect("a report from a paired device is refused");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        refused.message.contains("did not arrive there"),
        "{refused:?}"
    );
    assert!(!door.has_a_record());

    let from_a_bridge = door
        .send_as(
            &door.actor_id,
            Some(BridgeOrigin {
                environment_id: EnvironmentId::new(Uuid::from_bytes([0x0a; 16])),
                ingress: kr_protocol::actor::ActorIngress::LocalIpc,
                clipboard_writes: false,
            }),
            directories,
        )
        .await;
    let refused = refusal(&from_a_bridge).expect("a report that a bridge carried is refused");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("process bridge"), "{refused:?}");
    assert!(!door.has_a_record());

    // The control: the daemon's own user, with no origin, is taken.
    kept(&door.send(&[dir("one")]).await);
    assert!(door.has_a_record());
}

/// One read of `host.agent_programs.list`.
fn list_request() -> Request {
    Request {
        request_id: RequestId::new(1),
        method: Method::HostAgentProgramsList.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(&HostAgentProgramsListParams {}).expect("encodes"),
    }
}

/// What a read of the list answers, or a failure of the case where the daemon refused it.
fn listed(frame: &ControlFrame) -> HostAgentProgramsListResult {
    match frame {
        ControlFrame::Response(Response {
            outcome: Outcome::Ok(params),
            ..
        }) => params.to_typed().expect("the answer decodes"),
        other => panic!("the list was not answered: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_list_is_refused_to_a_caller_with_no_decision_that_holds_host_manage() {
    let door = Door::new().await;
    for name in ["device:test", "workflow:test", "user:1"] {
        let caller = ActorId::new(name).expect("a principal");
        let answer = door
            .controller
            .read_method(&caller, &list_request(), false)
            .await;
        let refused = refusal(&answer).unwrap_or_else(|| panic!("{name} is refused: {answer:?}"));
        assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_list_is_answered_to_the_owner_and_to_a_decision_that_holds_host_manage() {
    let door = Door::new().await;
    let owner = door
        .controller
        .read_method(&door.actor_id, &list_request(), false)
        .await;
    assert!(!listed(&owner).packages.is_empty());
    let device = door
        .controller
        .read_method(
            &ActorId::new("device:test").expect("a principal"),
            &list_request(),
            true,
        )
        .await;
    assert!(!listed(&device).packages.is_empty());
}

/// The list takes no parameters: a request that holds a member is refused as invalid, and a request
/// with none is served after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_request_that_holds_a_member_is_refused_as_invalid() {
    let door = Door::new().await;
    let mut request = list_request();
    request.params =
        ParamsValue::from_typed(&serde_json::json!({ "unexpected": "member" })).expect("encodes");
    let answer = door
        .controller
        .read_method(&door.actor_id, &request, false)
        .await;
    let refused = refusal(&answer).unwrap_or_else(|| panic!("the member was taken: {answer:?}"));
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");

    let served = door
        .controller
        .read_method(&door.actor_id, &list_request(), false)
        .await;
    assert!(!listed(&served).packages.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_a_record_and_nothing_installed_each_package_is_not_found_and_the_answer_holds_no_path()
 {
    let door = Door::new().await;
    let reported = door.temp.root().join("a-directory-the-person-reported");
    kept(&door.send(std::slice::from_ref(&reported)).await);
    let answer = listed(
        &door
            .controller
            .read_method(&door.actor_id, &list_request(), false)
            .await,
    );
    assert!(
        answer.search_path.0.is_some(),
        "the record says it stands: {answer:?}"
    );
    assert_eq!(
        answer.trusts_a_signing_root,
        kr_plugin_catalogue::SeedTrust::compiled().names_a_root()
    );
    let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("the bundled generation");
    if !answer.trusts_a_signing_root {
        assert!(bundle.trust().permit(bundle.highest_root()).is_err());
    }
    if bundle
        .trust()
        .tester()
        .is_some_and(|set| !set.keys().is_empty())
    {
        assert!(answer.trusts_a_signing_root);
    }
    let held: BTreeSet<_> = bundle
        .packages()
        .iter()
        .map(|package| package.plugin_id.as_str())
        .collect();
    let listed_ids: BTreeSet<_> = answer
        .packages
        .iter()
        .map(|package| package.plugin_id.as_str())
        .collect();
    assert!(!answer.packages.is_empty());
    assert_eq!(answer.packages.len(), held.len());
    assert_eq!(listed_ids, held);
    assert!(held.contains("kalareach/codex"));
    assert!(held.contains("kalareach/claude-code"));
    let tester_lock = kr_plugin_sdk::bundle::BundleLock::from_slice(
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../bundled-plugins-tester.lock"
        )),
        "tester lock",
    )
    .expect("the tester lock");
    if bundle.lock() == &tester_lock {
        assert_eq!(held.len(), 2);
        assert!(!held.contains("kalareach/opencode"));
    } else {
        assert!(held.contains("kalareach/opencode"));
    }
    let first = reported.display().to_string();
    for package in &answer.packages {
        assert!(!package.installed && package.in_this_build, "{package:?}");
        assert_eq!(package.program, ProgramLookup::NotFound, "{package:?}");
        assert_eq!(
            package.build_catalogue_id.0.as_deref(),
            Some(kr_plugin_catalogue::seed::OFFICIAL)
        );
        // A label is the package's own display name, and not the first directory reported.
        let compiled = crate::catalogue::agent_programs::compiled_generation()
            .iter()
            .find(|compiled| compiled.plugin_id == package.plugin_id)
            .unwrap_or_else(|| panic!("{} is in the compiled generation", package.plugin_id));
        assert_eq!(
            package.label,
            compiled.manifest.display_name.as_str(),
            "{package:?}"
        );
        assert!(
            !package.label.contains(&first) && package.command.0.as_deref() != Some(first.as_str()),
            "the first directory reported is in a label or a command: {package:?}"
        );
    }
    let encoded = serde_json::to_string(&answer).expect("encodes");
    assert!(
        !encoded.contains(&first) && !encoded.contains(&door.temp.root().display().to_string()),
        "the encoded answer names a path of the fixture: {encoded}"
    );
}

// Both bundles support these hosts. Only Codex can use setup. Claude Code needs a native bridge.
#[cfg(all(
    debug_assertions,
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "macos", target_arch = "aarch64")
    )
))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_next_list_offers_setup_when_a_reported_directory_appears_after_seeding() {
    use crate::catalogue::agent_programs::Walk;
    use kr_protocol::agent_programs::{AgentAdmission, SetupPrior};
    use kr_protocol::hostinfo::CommandIntegrationState;
    use std::os::unix::fs::PermissionsExt as _;

    tokio::time::timeout(super::a_floor_owed_its_record::WAIT, async {
        let door = Door::new().await;
        let root = door.temp.root();
        let catalogue = door.controller.catalogue();
        catalogue
            .program_walk
            .set(Walk::within(root))
            .expect("one walk");
        let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("bundled packages");
        let seeded = catalogue.seed(&bundle).await;
        assert!(seeded.failure.is_none(), "{}", seeded.report());

        let place = |path: &Path| {
            std::fs::write(path, b"#!/bin/sh\n: > \"$0.ran\"\n").expect("stand-in");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).expect("mode");
        };
        // A folder made under the process's creation mask can be writable by its group, which the
        // walk refuses. Name the mode, as the walk's own cases do.
        let folder = |path: &Path| {
            std::fs::create_dir(path).expect("folder");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("mode");
        };
        let bin = root.join("bin");
        let later = root.join("new-bin");
        folder(&bin);
        place(&bin.join("claude"));
        let report = kept(&door.send(&[bin.clone(), later.clone()]).await);
        assert_eq!((report.kept, report.dropped), (U64::new(2), U64::new(0)));

        let manager = ActorId::new("device:test").expect("a principal");
        let read = async |id, expected| {
            let mut request = list_request();
            request.request_id = RequestId::new(id);
            let frame = door.controller.read_method(&manager, &request, true).await;
            let answer = listed(&frame);
            assert!(answer.search_path.0.is_some());
            for (id, program) in [
                ("kalareach/claude-code", ProgramLookup::Found),
                ("kalareach/codex", expected),
            ] {
                let row = answer
                    .packages
                    .iter()
                    .find(|row| row.plugin_id.as_str() == id)
                    .unwrap_or_else(|| panic!("missing {id}"));
                assert_eq!(row.program, program, "{row:?}");
                assert!(
                    row.installed && row.enabled && !row.integration_grant_held,
                    "{row:?}"
                );
                assert_eq!(row.admission.0, Some(AgentAdmission::Admitted), "{id}");
                assert_eq!(row.integration, CommandIntegrationState::NotGranted, "{id}");
            }
            assert!(!bin.join("claude.ran").exists() && !later.join("codex.ran").exists());
            answer.setup
        };

        assert!(read(1, ProgramLookup::NotFound).await.is_empty());
        // The client returns after the install. No new path report or catalogue change.
        folder(&later);
        let codex = later.join("codex");
        place(&codex);
        let offers = read(2, ProgramLookup::Found).await;
        let [offer] = offers.as_slice() else {
            panic!("expected one setup offer: {offers:?}")
        };
        assert_eq!(offer.plugin_id.as_str(), "kalareach/codex");
        assert_eq!(offer.prior, SetupPrior::UntouchedSeed);
        assert!(
            offer
                .grant
                .iter()
                .any(|name| name == "command_integration.launch")
        );
        std::fs::remove_file(codex).expect("remove the stand-in");
        assert!(read(3, ProgramLookup::NotFound).await.is_empty());
    })
    .await
    .expect("bounded discovery");
}
