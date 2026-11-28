//! The authorised-file read check against a host that is already running, asked by hand on a Mac.
//!
//! KR-REQ-03.02: the platform's file-access controls are honoured. The cases of `desktop_checks.rs`
//! run the worker inside the test's own process, so the platform decides about the file for the
//! test program. This case asks a host that is already running to perform the read check on a
//! nominated file, and writes what the host then holds. When the file is in a place the platform
//! guards (the Desktop, Documents and Downloads folders, or a removable volume) and the program
//! the platform holds responsible for the worker has no access, the platform asks the person at
//! the machine, and the read check reports what was decided. Which program is asked about is the
//! platform's choice: the terminal application for a host that terminal started, and the host
//! program itself for a host that is its own responsible process.
//!
//! The record of the read check names no file: its binary is null, and the case refuses a record
//! if any string in it holds the nominated file's name, the last part of its path. A whole path
//! holds that name too; the name of a parent folder alone is not looked for. What ties the
//! findings to the nominated file is the request that carried it, the two guards made before the
//! request (the default profile is headless and no run is going) and the run having begun after
//! the request. That holds while nothing else asks this host for the checks: every run performs
//! the read, and a run with no file nominated gives a read record that passes every check here. So
//! use a host for this case alone.
//!
//! Give the file a long name, such as one with a random token. The name is tested as a substring
//! of every string in the record, identifiers, numbers and state names included, so a short or
//! common name refuses a correct record: `file` is in the capability's own name, and `mission` is
//! in `permission_required`.
//!
//! It is ignored by default because it can raise a prompt on the screen of whoever is at the
//! machine. Run it by hand against a running host, as this process, with:
//!
//! * `KR_RUNTIME_DIR` and `KR_STATE_DIR` set to the host's.
//! * the host's default worker profile set to `headless_user` in its configuration document, and a
//!   session of that profile running. The checks run in the host's default profile: with another
//!   default they end without a session, and with a desktop profile they also take a screen
//!   image, read the accessibility tree and start an application. The case reads the profile
//!   before it asks and refuses to ask for any other.
//! * `KR_FILE_ACCESS_FILE`, the absolute path the read check is nominated.
//! * `KR_FILE_ACCESS_OUT`, where the host's findings are written, as JSON.
//!
//! The read check has five seconds, so a prompt nobody has answered shows as a check that had not
//! read the file in time; answering it and asking again shows what the platform decided.
#![cfg(target_os = "macos")]

use std::time::Duration;

use kr_ipc::client::LocalClient;
use kr_ipc::paths::HostPaths;
use kr_protocol::desktop::{
    CapabilityChecksState, CapabilityEvidenceSource, CapabilityState,
    EnvironmentCapabilitiesCheckParams, EnvironmentCapabilitiesParams,
    EnvironmentCapabilitiesResult, capabilities,
};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::identity::WorkerProfile;
use kr_protocol::ids::{ActionId, BuildId, EnvironmentId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, TimestampMs};
use serde_json::{Value, json};

const PATIENCE: Duration = Duration::from_secs(90);

/// What the host shows of its capabilities now.
async fn shown(
    client: &mut LocalClient,
    environment_id: EnvironmentId,
) -> EnvironmentCapabilitiesResult {
    client
        .request(
            Method::EnvironmentCapabilities,
            &EnvironmentCapabilitiesParams { environment_id },
        )
        .await
        .expect("the call reaches the host")
        .expect("environment.capabilities succeeds")
        .to_typed()
        .expect("a result of the declared shape")
}

/// The part of `file` that a record must not hold: its name, or the whole of `file` where it has
/// no name.
fn name_of(file: &str) -> &str {
    std::path::Path::new(file)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(file)
}

/// Whether any string anywhere in `value` holds `needle`.
fn holds(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(text) => text.contains(needle),
        Value::Array(items) => items.iter().any(|item| holds(item, needle)),
        Value::Object(members) => members.values().any(|member| holds(member, needle)),
        _ => false,
    }
}

/// What is wrong with the findings as the answer to a request for the read check on `file` made at
/// `asked_at`: nothing when the list is empty. The record of the read check is accepted only as the
/// worker writes it, with no binary and with no string in it that holds the file's name.
fn problems_with(
    found: &EnvironmentCapabilitiesResult,
    file: &str,
    asked_at: TimestampMs,
) -> Vec<String> {
    let mut problems = Vec::new();
    if found.checks.state != CapabilityChecksState::Current {
        problems.push(format!(
            "the checks ended as {:?}, failure {:?}",
            found.checks.state, found.checks.failure
        ));
    }
    match found.checks.started_at_ms.as_ref() {
        Some(started) if started.get() >= asked_at.get() => {}
        other => problems.push(format!(
            "the run began at {other:?}, which is not at or after this request at {asked_at:?}"
        )),
    }
    if found.checks.session_id.as_ref().is_none() {
        problems.push("no session is named as having performed the checks".to_owned());
    }
    match found.desktop.record(capabilities::AUTHORISED_FILE_READ) {
        None => problems.push("the read check has no record".to_owned()),
        Some(read) => {
            if read.subject.session_id.as_ref() != found.checks.session_id.as_ref() {
                problems.push(format!(
                    "the read record is about session {:?}, not the run's session {:?}",
                    read.subject.session_id, found.checks.session_id
                ));
            }
            if read.identity.binary.is_present() {
                problems.push(format!(
                    "the read record names a binary, which the worker leaves null: {:?}",
                    read.identity.binary
                ));
            }
            // The path holds its name, so a record that holds either holds the name.
            let record = serde_json::to_value(read).expect("the read record serialises");
            if holds(&record, name_of(file)) {
                problems.push("the read record holds the nominated file's name".to_owned());
            }
            if read.evidence_source != CapabilityEvidenceSource::DisclosedProbe {
                problems.push(format!(
                    "the read record comes from {:?}, not a disclosed probe",
                    read.evidence_source
                ));
            }
            if read.observed_at_ms.get() < asked_at.get() {
                problems.push(format!(
                    "the read record was observed at {:?}, before this request at {asked_at:?}",
                    read.observed_at_ms
                ));
            }
            if read.state == CapabilityState::PermissionRequired
                && read.disabled_reason.as_ref().is_none()
            {
                problems.push("a refusal says why, and this one does not".to_owned());
            }
        }
    }
    // Only the read ran. A host whose sessions run in a desktop profile performs the screen,
    // accessibility and application checks as well, and each of those raises a prompt of its own.
    for record in &found.desktop.records {
        if record.capability.as_str() != capabilities::AUTHORISED_FILE_READ
            && record.evidence_source == CapabilityEvidenceSource::DisclosedProbe
        {
            problems.push(format!(
                "{} was performed, and this case asks for the read check alone",
                record.capability.as_str()
            ));
        }
    }
    problems
}

/// KR-REQ-03.02: asks the running host for the read check on a nominated file and writes what the
/// host then holds. It fails if the host's default profile is not headless, if a run of the checks
/// was already going, if any check other than the read was performed, or if the record it reads is
/// not the record the worker writes for a read made after this request: taken before the request,
/// in another session, not a disclosed probe, or one that names a binary or holds the file's name.
/// It passes for every state the read check can end in, so a person reads the written findings for
/// what the platform decided.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "raises the platform's file-access prompt; run by hand against a running host with KR_FILE_ACCESS_FILE and KR_FILE_ACCESS_OUT"]
async fn the_read_check_of_a_running_host_names_what_the_platform_decided() {
    let file = std::env::var("KR_FILE_ACCESS_FILE").expect("KR_FILE_ACCESS_FILE names the file");
    let out = std::env::var("KR_FILE_ACCESS_OUT").expect("KR_FILE_ACCESS_OUT names where it goes");

    let host = HostPaths::discover().expect("this user's host paths");
    let environment_id = host
        .recorded_environment_id()
        .expect("the environment identity reads")
        .expect("the host has been started");
    let endpoint = host
        .environment(environment_id)
        .controller_endpoint()
        .expect("the control endpoint");
    let build = BuildId::new("kr-by-hand/0").expect("a build identifier");
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build)
        .await
        .expect("connects to the running host");

    // The checks run in the host's default profile. In any other the request would be refused for
    // want of a session or, in a desktop profile, would also capture the screen, read the
    // accessibility tree and start an application: nothing is asked of such a host.
    let before = shown(&mut client, environment_id).await;
    assert_eq!(
        before.default_worker_profile,
        WorkerProfile::HeadlessUser,
        "set the host's default worker profile to headless_user before asking for the read check"
    );
    // A run that is already going would be joined by this request, and its record is not an
    // answer to the file nominated here.
    assert_ne!(
        before.checks.state,
        CapabilityChecksState::Running,
        "a run of the checks is already going on this host; ask again when it has ended"
    );
    let asked_at = kr_ipc::now_ms();

    let request = client
        .compose(
            Method::EnvironmentCapabilitiesCheck,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(environment_id),
            &EnvironmentCapabilitiesCheckParams {
                environment_id,
                authorised_file: Nullable::some(file.clone()),
            },
        )
        .await
        .expect("the request is built");
    client
        .repeat(&request)
        .await
        .expect("the call reaches the host")
        .expect("the host takes the request for the checks");

    let found = tokio::time::timeout(PATIENCE, async {
        loop {
            let found = shown(&mut client, environment_id).await;
            if matches!(
                found.checks.state,
                CapabilityChecksState::Current | CapabilityChecksState::Failed
            ) {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("the checks end within the limit");

    std::fs::write(
        &out,
        serde_json::to_string_pretty(&found).expect("the findings serialise"),
    )
    .unwrap_or_else(|error| panic!("{out} could not be written: {error}"));

    // The findings are written above whatever they say. What is accepted is the record of this
    // request: a run that began after it was asked and ended current, with a disclosed probe's
    // read record of that run's session. That the read was of the file nominated here rests on the
    // request that carried it and on this host being asked by this case alone.
    let problems = problems_with(&found, &file, asked_at);
    assert!(
        problems.is_empty(),
        "the findings written to {out} are not the answer to this request: {problems:#?}"
    );
}

/// The file the fixture's request nominates.
const FILE: &str = "/srv/archive/reports/quarterly-summary.txt";
/// When the fixture's request was made, in milliseconds.
const ASKED_AT: u64 = 1_700_000_000_000;
const ENVIRONMENT: &str = "6f0d8b52-3c1e-4a57-9b1d-2a8e5f4c7d10";
const SESSION: &str = "c3a1e9d4-7b52-4f0a-8e6d-1b9c2f5a7e33";
const OTHER_SESSION: &str = "0d94b7a2-5e18-4c63-a2f9-8b3e6d1c4a57";

/// What a host holds after the read check, in the shape of the findings this case writes: the
/// platform refused the file, the read record is the one the worker writes for the read (no
/// binary, version or package, the route's name as its schema, the three invalidations of a
/// probe, a refusal that withholds the path), and the run began after the request. Each case
/// below edits one thing of it.
fn findings() -> Value {
    json!({
        "environment_id": ENVIRONMENT,
        "desktop": {
            "desktop": {
                "desktop_session_id": null,
                "kind": "none",
                "platform_session": null,
                "login_generation": null,
                "generation_source": "unavailable",
                "os_user": "tester",
                "uid": "4242",
                "boot_identity": {
                    "source": "macos_boot_session_uuid",
                    "value": "Zml4dHVyZS1ib290LWlkZW50aXR5"
                },
                "graphic_access": false,
                "remote": false,
                "availability": "unknown",
                "container": "host",
                "display_server": "none",
                "compositor": null,
                "worker_profile": "headless_user"
            },
            "records": [
                {
                    "capability": "desktop.accessibility",
                    "version": "1",
                    "subject": {
                        "environment_id": ENVIRONMENT,
                        "desktop_session_id": null,
                        "session_id": null,
                        "application": null,
                        "terminal": null
                    },
                    "revision": "5",
                    "state": "temporarily_unavailable",
                    "evidence_source": "platform_query",
                    "identity": {
                        "binary": null,
                        "version": null,
                        "package": null,
                        "schema": null,
                        "profile": "headless_user"
                    },
                    "invalidation": ["desktop_generation", "worker_profile", "binary_identity"],
                    "disabled_reason": "this execution context has no graphical login session's access, which is what the headless profile means",
                    "observed_at_ms": "1700000000200"
                },
                {
                    "capability": "desktop.authorised_file_read",
                    "version": "1",
                    "subject": {
                        "environment_id": ENVIRONMENT,
                        "desktop_session_id": null,
                        "session_id": SESSION,
                        "application": null,
                        "terminal": null
                    },
                    "revision": "5",
                    "state": "permission_required",
                    "evidence_source": "disclosed_probe",
                    "identity": {
                        "binary": null,
                        "version": null,
                        "package": null,
                        "schema": "authorised-file-read",
                        "profile": "headless_user"
                    },
                    "invalidation": [
                        "binary_identity",
                        "desktop_generation",
                        "worker_profile"
                    ],
                    "disabled_reason": "this context performed the operation and the operating system refused it: the platform refused to open [path withheld, 42 bytes]: [message withheld, 36 bytes]. No privacy permission is known for that path: a privacy protection of the operating system refuses this account",
                    "observed_at_ms": "1700000000150"
                }
            ]
        },
        "default_worker_profile": "headless_user",
        "persistence": [],
        "power": {
            "setting": "off",
            "active": false,
            "reason": null,
            "mechanism": "macos_power_assertion",
            "power_source": "unknown",
            "sessions_with_work": "0",
            "pending_requests": "0",
            "since_ms": null,
            "holder": null,
            "withheld_reason": null
        },
        "checks": {
            "state": "current",
            "started_at_ms": "1700000000100",
            "finished_at_ms": "1700000000160",
            "session_id": SESSION,
            "failure": null
        }
    })
}

/// The read record of a findings document.
fn read_record(findings: &mut Value) -> &mut Value {
    findings["desktop"]["records"]
        .as_array_mut()
        .expect("the records are a list")
        .iter_mut()
        .find(|record| record["capability"] == capabilities::AUTHORISED_FILE_READ)
        .expect("the fixture has a read record")
}

/// What `problems_with` finds in the fixture after `edit` has changed it.
fn problems_after(edit: impl FnOnce(&mut Value)) -> Vec<String> {
    let mut document = findings();
    edit(&mut document);
    let found: EnvironmentCapabilitiesResult =
        serde_json::from_value(document).expect("the edited findings keep the declared shape");
    problems_with(&found, FILE, TimestampMs::new(ASKED_AT))
}

#[test]
fn the_record_the_worker_writes_is_accepted() {
    let problems = problems_after(|_| {});
    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn a_record_that_names_a_binary_is_refused() {
    let problems = problems_after(|document| {
        read_record(document)["identity"]["binary"] = json!("/opt/tools/helper");
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(problems[0].contains("names a binary"), "{problems:#?}");
}

#[test]
fn a_record_that_holds_the_files_name_is_refused() {
    let problems = problems_after(|document| {
        read_record(document)["disabled_reason"] =
            json!("the platform refused to open quarterly-summary.txt");
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(problems[0].contains("file's name"), "{problems:#?}");
}

#[test]
fn a_record_whose_binary_is_the_file_is_refused_for_both() {
    let problems = problems_after(|document| {
        read_record(document)["identity"]["binary"] = json!(FILE);
    });
    assert_eq!(problems.len(), 2, "{problems:#?}");
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("names a binary")),
        "{problems:#?}"
    );
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("file's name")),
        "{problems:#?}"
    );
}

#[test]
fn a_record_of_another_session_is_refused() {
    let problems = problems_after(|document| {
        read_record(document)["subject"]["session_id"] = json!(OTHER_SESSION);
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(problems[0].contains("about session"), "{problems:#?}");
}

#[test]
fn findings_that_name_no_session_are_refused() {
    let problems = problems_after(|document| {
        document["checks"]["session_id"] = Value::Null;
        read_record(document)["subject"]["session_id"] = Value::Null;
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(problems[0].contains("no session"), "{problems:#?}");
}

#[test]
fn a_run_that_began_before_the_request_is_refused() {
    let problems = problems_after(|document| {
        document["checks"]["started_at_ms"] = json!((ASKED_AT - 1).to_string());
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(problems[0].contains("the run began"), "{problems:#?}");
}

#[test]
fn a_record_observed_before_the_request_is_refused() {
    let problems = problems_after(|document| {
        read_record(document)["observed_at_ms"] = json!((ASKED_AT - 1).to_string());
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(problems[0].contains("was observed at"), "{problems:#?}");
}

#[test]
fn a_record_that_is_not_a_disclosed_probe_is_refused() {
    let problems = problems_after(|document| {
        read_record(document)["evidence_source"] = json!("platform_query");
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(
        problems[0].contains("not a disclosed probe"),
        "{problems:#?}"
    );
}

#[test]
fn a_second_disclosed_probe_is_refused() {
    let problems = problems_after(|document| {
        document["desktop"]["records"][0]["evidence_source"] = json!("disclosed_probe");
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(problems[0].contains("was performed"), "{problems:#?}");
}

#[test]
fn a_refusal_that_gives_no_reason_is_refused() {
    let problems = problems_after(|document| {
        read_record(document)["disabled_reason"] = Value::Null;
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(problems[0].contains("says why"), "{problems:#?}");
}

#[test]
fn checks_that_did_not_end_current_are_refused() {
    let problems = problems_after(|document| {
        document["checks"]["state"] = json!("running");
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(problems[0].contains("the checks ended as"), "{problems:#?}");
}

#[test]
fn findings_without_a_read_record_are_refused() {
    let problems = problems_after(|document| {
        document["desktop"]["records"]
            .as_array_mut()
            .expect("the records are a list")
            .retain(|record| record["capability"] != capabilities::AUTHORISED_FILE_READ);
    });
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert!(problems[0].contains("no record"), "{problems:#?}");
}
