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
    async fn send(&self, directories: &[&str]) -> ControlFrame {
        self.send_as(
            &self.actor_id,
            None,
            directories
                .iter()
                .map(|directory| (*directory).to_owned())
                .collect(),
        )
        .await
    }

    /// The directories the daemon holds, which are the record's where one stands.
    fn held(&self) -> Vec<PathBuf> {
        self.controller.catalogue().search_path().directories()
    }

    fn has_a_record(&self) -> bool {
        self.controller.catalogue().search_path().has_record()
    }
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_from_the_daemons_user_is_kept_and_a_second_report_replaces_the_first() {
    let door = Door::new().await;
    assert!(!door.has_a_record(), "a daemon starts with no record");

    let first = kept(&door.send(&["/opt/one", "/opt/two"]).await);
    assert_eq!((first.kept, first.dropped), (U64::new(2), U64::new(0)));
    assert_eq!(
        door.held(),
        vec![PathBuf::from("/opt/one"), PathBuf::from("/opt/two")]
    );

    let second = kept(&door.send(&["/opt/three"]).await);
    assert_eq!((second.kept, second.dropped), (U64::new(1), U64::new(0)));
    assert_eq!(door.held(), vec![PathBuf::from("/opt/three")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_or_relative_entry_is_dropped_at_the_door() {
    let door = Door::new().await;
    let answered = kept(&door.send(&["", "relative/bin", "/opt/one"]).await);
    assert_eq!(
        (answered.kept, answered.dropped),
        (U64::new(1), U64::new(2))
    );
    assert_eq!(door.held(), vec![PathBuf::from("/opt/one")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_over_a_bound_is_refused_whole_and_the_record_stands() {
    let door = Door::new().await;
    kept(&door.send(&["/opt/one"]).await);

    let many: Vec<String> = (0..=MAX_SEARCH_PATH_ENTRIES)
        .map(|index| format!("/d{index}"))
        .collect();
    let over_the_entries = door.send_as(&door.actor_id, None, many).await;
    let refused = refusal(&over_the_entries).expect("a report of too many directories is refused");
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert_eq!(door.held(), vec![PathBuf::from("/opt/one")]);

    let long = vec![format!("/{}", "a".repeat(MAX_SEARCH_PATH_BYTES))];
    let over_the_bytes = door.send_as(&door.actor_id, None, long).await;
    let refused = refusal(&over_the_bytes).expect("a report of too many bytes is refused");
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert_eq!(door.held(), vec![PathBuf::from("/opt/one")]);

    // The control: a report at the entry bound is kept whole.
    let at_the_bound: Vec<String> = (0..MAX_SEARCH_PATH_ENTRIES)
        .map(|index| format!("/d{index}"))
        .collect();
    let answered = kept(&door.send_as(&door.actor_id, None, at_the_bound).await);
    assert_eq!(
        answered.kept,
        U64::new(u64::try_from(MAX_SEARCH_PATH_ENTRIES).expect("a small count"))
    );
    assert_eq!(door.held().len(), MAX_SEARCH_PATH_ENTRIES);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_writes_nothing_under_the_state_root() {
    let door = Door::new().await;
    let state = door.controller.paths.state_root().to_path_buf();
    let before = files_under(&state);
    kept(&door.send(&["/opt/one", "/opt/two"]).await);
    kept(&door.send(&["/opt/three"]).await);
    let after = files_under(&state);
    assert_eq!(
        before, after,
        "a report changed the files under the state root"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_from_a_paired_device_or_a_process_bridge_is_refused_and_no_record_is_made() {
    let door = Door::new().await;
    let directories = vec!["/opt/one".to_owned()];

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
    kept(&door.send(&["/opt/one"]).await);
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
    kept(
        &door
            .send(&[reported.to_str().expect("a path that is text")])
            .await,
    );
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
    assert!(!answer.packages.is_empty());
    for package in &answer.packages {
        assert!(!package.installed && package.in_this_build, "{package:?}");
        assert_eq!(package.program, ProgramLookup::NotFound, "{package:?}");
        assert_eq!(
            package.build_catalogue_id.0.as_deref(),
            Some(kr_plugin_catalogue::seed::OFFICIAL)
        );
    }
    let text = serde_json::to_string(&answer).expect("encodes");
    assert!(
        !text.contains(&door.temp.root().display().to_string()),
        "the encoded answer names a path of the fixture: {text}"
    );
}
