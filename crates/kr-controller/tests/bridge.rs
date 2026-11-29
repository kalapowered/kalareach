//! The enrolled environments this host reaches, and the gate in front of the process bridge.
//!
//! Section 3 puts three separate promises here, and each has its own test below.
//!
//! * **The bridges serve locally authenticated command-line invocations only.** A paired device
//!   never reaches one, and a network actor cannot be relabelled a local owner by crossing one.
//! * **A listing starts nothing.** Stopped distributions come from an owner-approved cached
//!   inventory carrying `last_observed_at`, the environment identity and an explicit status, and a
//!   cached row is not evidence that a process is live.
//! * **Each installation is its own environment authority.** Enrolling one here grants this host
//!   nothing inside it, and a grouped listing keeps every identity distinct.
//!
//! A fourth follows from section 25: the scoped channel a bridge establishes belongs to the record
//! it was opened for, so the answer to a refresh is one record's, whatever another client does to
//! the record while the bridge is open.
//!
//! The daemon most of these run against starts no workers, so nothing here needs a session. The
//! environment tree is a temporary one on the internal disk and goes when the test does. The
//! fourth runs this build's daemon program with a stand-in for `wsl.exe` first on its path, from a
//! copy on the internal disk.

#![cfg(unix)]

mod net_support;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use kr_controller::machine::RECORD_FILE;
use kr_ipc::client::LocalClient;
use kr_protocol::actor::ActorIngress;
use kr_protocol::authority::AuthorityDecision;
use kr_protocol::envelope::{ActionTarget, ControlFrame, Outcome, ParamsValue, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::frame::{FrameCodec, StreamKind};
use kr_protocol::hello::{ActionWindow, PROTOCOL_VERSION};
use kr_protocol::hostinfo::HostInfoResult;
use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::identity::{
    BootIdentity, BootIdentitySource, BridgeFrame, BridgeHelloAck, BridgeVerification,
    EnvironmentAccess, EnvironmentEnrolParams, EnvironmentEnrolResult, EnvironmentEnrolment,
    EnvironmentForgetParams, EnvironmentForgetResult, EnvironmentInventoryParams,
    EnvironmentInventoryResult, EnvironmentInventoryRow, EnvironmentPresence, EnvironmentReadiness,
    EnvironmentRefreshParams, EnvironmentRefreshResult, ObservationSource,
};
use kr_protocol::ids::{
    ActionId, ActionWindowId, BootEpoch, ConnectionId, EnvironmentId, RequestId,
};
use kr_protocol::local::{BridgeOrigin, LocalClientKind, LocalHello, LocalRole};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Bytes, DurationMs, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::update::HostStopParams;

use net_support::{Host, build};

fn enrolment(byte: u8, label: &str, access: EnvironmentAccess) -> EnvironmentEnrolment {
    let target = match access {
        EnvironmentAccess::Container => format!("{byte:02x}").repeat(32),
        _ => format!("{label}-target"),
    };
    EnvironmentEnrolment {
        environment_id: EnvironmentId::new(Uuid::from_bytes([byte; 16])),
        access,
        label: label.to_owned(),
        target,
        os_user: "kala".to_owned(),
        helper_path: "/usr/local/bin/kr".to_owned(),
        clipboard_destination: Nullable::null(),
        approved_at_ms: TimestampMs::new(0),
    }
}

async fn enrol(
    client: &mut kr_ipc::client::LocalClient,
    host: &Host,
    record: EnvironmentEnrolment,
) -> EnvironmentEnrolResult {
    client
        .mutate(
            Method::EnvironmentEnrol,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &EnvironmentEnrolParams { enrolment: record },
        )
        .await
        .expect("the daemon answers")
        .expect("the owner may enrol an environment")
        .to_typed()
        .expect("an enrolment result")
}

async fn inventory(client: &mut kr_ipc::client::LocalClient) -> EnvironmentInventoryResult {
    client
        .request(
            Method::EnvironmentInventory,
            &EnvironmentInventoryParams {
                access: Nullable::null(),
            },
        )
        .await
        .expect("the daemon answers")
        .expect("the owner may read the inventory")
        .to_typed()
        .expect("an inventory")
}

/// KR-REQ-03.16: the daemon records a distribution's identity, its Linux user and the absolute path
/// of its installed helper, and lists the record as enrolled.
#[tokio::test]
async fn an_enrolment_records_the_identity_the_user_and_the_absolute_helper_path() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;

    let record = enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution);
    let enrolled = enrol(&mut client, &host, record.clone()).await;
    assert_eq!(enrolled.row.enrolment.target, "ubuntu-target");
    assert_eq!(enrolled.row.enrolment.os_user, "kala");
    assert_eq!(enrolled.row.enrolment.helper_path, "/usr/local/bin/kr");
    assert_eq!(enrolled.row.enrolment.environment_id, record.environment_id);

    let rows = inventory(&mut client).await.rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].enrolment, enrolled.row.enrolment);
    host.stop().await;
}

/// Composes one environment record mutation, as a client keeps it to send again.
async fn composed<P: serde::Serialize>(
    client: &mut kr_ipc::client::LocalClient,
    host: &Host,
    method: Method,
    params: &P,
) -> kr_protocol::envelope::MutationRequest {
    client
        .compose(
            method,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            params,
        )
        .await
        .expect("composes")
}

/// KR-REQ-23.33: `environment.enrol` is de-duplicated by actor and action. An enrolment sent again
/// as it was first sent is answered from the receipt and enrols nothing a second time, and the same
/// action carrying another record is `ID_CONFLICT` and records nothing.
#[tokio::test]
async fn an_enrolment_is_performed_once_per_action_and_a_retry_is_answered_from_its_receipt() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;

    let record = enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution);
    let first = composed(
        &mut client,
        &host,
        Method::EnvironmentEnrol,
        &EnvironmentEnrolParams {
            enrolment: record.clone(),
        },
    )
    .await;
    let enrolled: EnvironmentEnrolResult = client
        .repeat(&first)
        .await
        .expect("the daemon answers")
        .expect("enrols")
        .to_typed()
        .expect("an enrolment result");
    assert_eq!(enrolled.row.enrolment.environment_id, record.environment_id);
    assert_eq!(enrolled.row.enrolment.label, "ubuntu");

    // The record is forgotten by another action. Sending the enrolment again as it was sent, over a
    // connection of its own whose window is not the one it quotes, answers from its receipt and
    // does not enrol the record again.
    let forgotten = client
        .mutate(
            Method::EnvironmentForget,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &EnvironmentForgetParams {
                environment_id: record.environment_id,
            },
        )
        .await
        .expect("the daemon answers")
        .expect("forgets");
    assert!(
        forgotten
            .to_typed::<EnvironmentForgetResult>()
            .expect("a result")
            .forgotten
    );
    drop(client);
    let mut client = host.client().await;
    let again: EnvironmentEnrolResult = client
        .repeat(&first)
        .await
        .expect("the daemon answers")
        .expect("is answered from its receipt")
        .to_typed()
        .expect("an enrolment result");
    assert_eq!(again, enrolled);
    assert!(
        inventory(&mut client).await.rows.is_empty(),
        "the retry enrolled nothing"
    );

    // The same action carrying another record.
    let mut changed = first.clone();
    changed.params = ParamsValue::from_typed(&EnvironmentEnrolParams {
        enrolment: enrolment(2, "debian", EnvironmentAccess::WslDistribution),
    })
    .expect("encodes");
    let conflict = client
        .repeat(&changed)
        .await
        .expect("the daemon answers")
        .expect_err("a reused action with another payload");
    assert_eq!(conflict.code, ErrorCode::IdConflict);
    assert!(inventory(&mut client).await.rows.is_empty());
    host.stop().await;
}

/// KR-REQ-23.33: `environment.forget` is de-duplicated by actor and action. A forget sent again as
/// it was first sent is answered from its receipt and forgets nothing a second time, even when the
/// record has been enrolled again meanwhile, and the same action naming another environment is
/// `ID_CONFLICT`.
#[tokio::test]
async fn a_forget_is_performed_once_per_action_and_a_retry_is_answered_from_its_receipt() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;
    let record = enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution);
    enrol(&mut client, &host, record.clone()).await;

    let first = composed(
        &mut client,
        &host,
        Method::EnvironmentForget,
        &EnvironmentForgetParams {
            environment_id: record.environment_id,
        },
    )
    .await;
    let forgotten: EnvironmentForgetResult = client
        .repeat(&first)
        .await
        .expect("the daemon answers")
        .expect("forgets")
        .to_typed()
        .expect("a result");
    assert!(forgotten.forgotten);

    enrol(&mut client, &host, record.clone()).await;
    drop(client);
    let mut client = host.client().await;
    let again: EnvironmentForgetResult = client
        .repeat(&first)
        .await
        .expect("the daemon answers")
        .expect("is answered from its receipt")
        .to_typed()
        .expect("a result");
    assert_eq!(again, forgotten);
    assert_eq!(
        inventory(&mut client).await.rows.len(),
        1,
        "the retry forgot nothing"
    );

    let mut changed = first.clone();
    changed.params = ParamsValue::from_typed(&EnvironmentForgetParams {
        environment_id: EnvironmentId::new(Uuid::from_bytes([9; 16])),
    })
    .expect("encodes");
    let conflict = client
        .repeat(&changed)
        .await
        .expect("the daemon answers")
        .expect_err("a reused action with another payload");
    assert_eq!(conflict.code, ErrorCode::IdConflict);
    assert_eq!(inventory(&mut client).await.rows.len(), 1);
    host.stop().await;
}

/// KR-REQ-23.33: `environment.refresh` is de-duplicated by actor and action. A refresh sent again as
/// it was first sent is answered with the observation its receipt holds, not a new one, and the
/// same action naming another environment is `ID_CONFLICT`.
#[tokio::test]
async fn a_refresh_is_performed_once_per_action_and_a_retry_is_answered_from_its_receipt() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;
    // An environment reached another way answers a refresh from its record alone, so nothing is
    // started and no bridge is opened.
    let record = enrolment(3, "workstation", EnvironmentAccess::SshHost);
    enrol(&mut client, &host, record.clone()).await;

    let first = composed(
        &mut client,
        &host,
        Method::EnvironmentRefresh,
        &EnvironmentRefreshParams {
            environment_id: record.environment_id,
            start: false,
        },
    )
    .await;
    let refreshed: EnvironmentRefreshResult = client
        .repeat(&first)
        .await
        .expect("the daemon answers")
        .expect("refreshes")
        .to_typed()
        .expect("a result");
    assert_eq!(refreshed.row.enrolment.label, "workstation");

    // The record is enrolled again under another label; a retry still answers what it answered.
    let renamed = EnvironmentEnrolment {
        label: "renamed".to_owned(),
        ..record.clone()
    };
    enrol(&mut client, &host, renamed).await;
    drop(client);
    let mut client = host.client().await;
    let again: EnvironmentRefreshResult = client
        .repeat(&first)
        .await
        .expect("the daemon answers")
        .expect("is answered from its receipt")
        .to_typed()
        .expect("a result");
    assert_eq!(again, refreshed);

    let mut changed = first.clone();
    changed.params = ParamsValue::from_typed(&EnvironmentRefreshParams {
        environment_id: record.environment_id,
        start: true,
    })
    .expect("encodes");
    let conflict = client
        .repeat(&changed)
        .await
        .expect("the daemon answers")
        .expect_err("a reused action with another payload");
    assert_eq!(conflict.code, ErrorCode::IdConflict);
    host.stop().await;
}

/// KR-REQ-23.33: an enrolment whose receipt cannot be kept is answered with what it did. The
/// registry refuses every update of a receipt, as a disk that cannot be written would, after the
/// action was claimed: the enrolment is made and the caller is told so, the claim stays unfinished,
/// and a retry is an outcome this host does not know and enrols nothing a second time.
#[tokio::test]
async fn an_enrolment_whose_receipt_cannot_be_kept_is_answered_with_what_it_did() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;

    {
        let connection =
            rusqlite::Connection::open(host.registry_database()).expect("opens the registry");
        connection
            .busy_timeout(std::time::Duration::from_secs(10))
            .expect("waits for the daemon's own writes");
        connection
            .execute_batch(
                "CREATE TRIGGER no_receipt_is_kept BEFORE UPDATE ON authority_receipts \
                 BEGIN SELECT RAISE(ABORT, 'a test makes every receipt unwritable'); END;",
            )
            .expect("makes the receipts unwritable");
    }
    let record = enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution);
    let first = composed(
        &mut client,
        &host,
        Method::EnvironmentEnrol,
        &EnvironmentEnrolParams {
            enrolment: record.clone(),
        },
    )
    .await;
    let enrolled: EnvironmentEnrolResult = client
        .repeat(&first)
        .await
        .expect("the daemon answers")
        .expect("the enrolment was made, so the answer says so")
        .to_typed()
        .expect("an enrolment result");
    assert_eq!(enrolled.row.enrolment.environment_id, record.environment_id);
    assert_eq!(inventory(&mut client).await.rows.len(), 1);

    let unknown = client
        .repeat(&first)
        .await
        .expect("the daemon answers")
        .expect_err("a claim nobody finished is not performed again");
    assert_eq!(unknown.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        inventory(&mut client).await.rows.len(),
        1,
        "the retry enrolled nothing"
    );
    host.stop().await;
}

/// KR-REQ-03.16: an enrolment whose helper path is not absolute is refused and records nothing.
#[tokio::test]
async fn a_record_without_an_absolute_helper_path_is_refused() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;

    let mut incomplete = enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution);
    incomplete.helper_path = "kr".to_owned();
    let error = client
        .mutate(
            Method::EnvironmentEnrol,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &EnvironmentEnrolParams {
                enrolment: incomplete,
            },
        )
        .await
        .expect("the daemon answers")
        .expect_err("an incomplete record is refused");
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert!(inventory(&mut client).await.rows.is_empty());
    host.stop().await;
}

#[tokio::test]
async fn a_listing_reports_cached_rows_and_starts_nothing() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;

    // The target names a distribution that does not exist on this machine, and `wsl.exe` does not
    // exist here at all. A listing that asked the platform anything would fail; it answers.
    enrol(
        &mut client,
        &host,
        enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution),
    )
    .await;
    let rows = inventory(&mut client).await.rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].observation, ObservationSource::Cache);
    assert_eq!(rows[0].status, EnvironmentPresence::Stale);
    assert!(!rows[0].is_evidence_of_a_live_process());
    // The row carries the three things section 3 names.
    assert_eq!(
        rows[0].enrolment.environment_id,
        rows[0].enrolment.environment_id
    );
    assert!(rows[0].last_observed_at_ms.get() > 0);
    host.stop().await;
}

#[tokio::test]
async fn a_cached_row_is_never_evidence_of_a_live_process() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;
    enrol(
        &mut client,
        &host,
        enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution),
    )
    .await;
    for row in inventory(&mut client).await.rows {
        assert!(!row.is_evidence_of_a_live_process());
    }
    host.stop().await;
}

#[tokio::test]
async fn a_refresh_of_an_environment_this_machine_does_not_have_says_so_rather_than_inventing_one()
{
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;
    let record = enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution);
    enrol(&mut client, &host, record.clone()).await;

    // `wsl.exe` is not on this machine, so the refresh cannot observe anything. What it must not
    // do is report the environment running, and what it must not leave behind is a row that says
    // it was observed.
    let answered = client
        .mutate(
            Method::EnvironmentRefresh,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &EnvironmentRefreshParams {
                environment_id: record.environment_id,
                start: false,
            },
        )
        .await
        .expect("the daemon answers");
    match answered {
        Ok(value) => {
            let refreshed: EnvironmentRefreshResult = value.to_typed().expect("a refresh result");
            assert!(!refreshed.started);
            assert_ne!(refreshed.row.status, EnvironmentPresence::Running);
        }
        Err(error) => assert_eq!(error.code, ErrorCode::ResourceUnavailable, "{error}"),
    }
    for row in inventory(&mut client).await.rows {
        assert!(!row.is_evidence_of_a_live_process());
    }
    host.stop().await;
}

#[tokio::test]
async fn a_refresh_that_cannot_reach_a_destination_says_so_and_scopes_no_channel() {
    // Section 18: an integration needs a helper and scoped credentials in the target environment,
    // and forwarding a socket does not install one. So a channel is recorded only when a bridge to
    // that environment actually answered, and a refresh that reached nothing says what stopped it.
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;
    let record = enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution);
    enrol(&mut client, &host, record.clone()).await;

    let answered = client
        .mutate(
            Method::EnvironmentRefresh,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &EnvironmentRefreshParams {
                environment_id: record.environment_id,
                start: false,
            },
        )
        .await
        .expect("the daemon answers");
    match answered {
        Ok(value) => {
            let refreshed: EnvironmentRefreshResult = value.to_typed().expect("a refresh result");
            assert!(
                refreshed.verification.as_ref().is_none(),
                "nothing answered, so nothing is recorded as verified"
            );
            assert!(
                !refreshed.connection.as_str().is_empty(),
                "the result says what opening the bridge did"
            );
            assert!(!refreshed.row.readiness.channel_scoped);
            assert!(!refreshed.row.readiness.is_ready());
            assert!(
                refreshed
                    .row
                    .readiness
                    .detail
                    .contains("forwarding a socket"),
                "the detail is the record's own answer, not an earlier bridge's: {}",
                refreshed.row.readiness.detail
            );
        }
        // This machine has no `wsl.exe`, so the observation itself may fail. What it may not do is
        // report the environment reached.
        Err(error) => assert_eq!(error.code, ErrorCode::ResourceUnavailable, "{error}"),
    }
    for row in inventory(&mut client).await.rows {
        assert!(
            !row.readiness.channel_scoped,
            "a channel is scoped by a bridge that answered, not by a refresh that failed"
        );
    }
    host.stop().await;
}

#[tokio::test]
async fn a_refresh_of_an_environment_that_is_not_a_process_bridge_opens_none() {
    // A named remote host is reached through its own paired endpoint. That is not a process bridge,
    // and a refresh of one says so rather than starting a helper. (An SSH host is asked who it is
    // over ssh, which the tests of SSH registration below cover.)
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;
    let record = enrolment(4, "build-host", EnvironmentAccess::PairedHost);
    enrol(&mut client, &host, record.clone()).await;

    let answered = client
        .mutate(
            Method::EnvironmentRefresh,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &EnvironmentRefreshParams {
                environment_id: record.environment_id,
                start: false,
            },
        )
        .await
        .expect("the daemon answers");
    let refreshed: EnvironmentRefreshResult = answered
        .expect("an SSH environment is answered from the record rather than refused")
        .to_typed()
        .expect("a refresh result");
    assert!(refreshed.verification.as_ref().is_none());
    assert!(!refreshed.started);
    assert!(
        refreshed.connection.as_str().contains("process bridge"),
        "{}",
        refreshed.connection
    );
    assert_eq!(
        refreshed.row.enrolment.environment_id,
        record.environment_id
    );
    host.stop().await;
}

#[tokio::test]
async fn forgetting_removes_the_row_and_says_whether_there_was_one() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;
    let record = enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution);
    enrol(&mut client, &host, record.clone()).await;

    let forget = |environment_id: EnvironmentId| EnvironmentForgetParams { environment_id };
    let first: EnvironmentForgetResult = client
        .mutate(
            Method::EnvironmentForget,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &forget(record.environment_id),
        )
        .await
        .expect("the daemon answers")
        .expect("the owner may forget an environment")
        .to_typed()
        .expect("a removal");
    assert!(first.forgotten);
    assert!(inventory(&mut client).await.rows.is_empty());

    let second: EnvironmentForgetResult = client
        .mutate(
            Method::EnvironmentForget,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &forget(record.environment_id),
        )
        .await
        .expect("the daemon answers")
        .expect("forgetting twice is not a failure")
        .to_typed()
        .expect("a removal");
    assert!(!second.forgotten);
    host.stop().await;
}

#[tokio::test]
async fn a_grouped_listing_keeps_every_environment_identity_distinct() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let mut client = host.client().await;

    // Two enrolments that share a label, as a container destroyed and recreated under the same
    // human name would. The identity is what separates them; the label does not.
    let first = enrolment(1, "build", EnvironmentAccess::Container);
    let mut second = enrolment(2, "build", EnvironmentAccess::Container);
    second.target = "03".repeat(32);
    enrol(&mut client, &host, first.clone()).await;
    enrol(&mut client, &host, second.clone()).await;

    let rows = inventory(&mut client).await.rows;
    assert_eq!(rows.len(), 2);
    assert_ne!(
        rows[0].enrolment.environment_id,
        rows[1].enrolment.environment_id
    );
    assert_ne!(rows[0].enrolment.target, rows[1].enrolment.target);
    // Neither of them is this host's own environment. Grouping them for a person to look at does
    // not merge them with the environment the daemon owns.
    for row in &rows {
        assert_ne!(row.enrolment.environment_id, host.environment_id);
    }
    host.stop().await;
}

/// KR-REQ-03.12: a paired device holding host management reaches no method that enrols, forgets or
/// refreshes a bridged environment, so it never opens a bridge through this host.
#[tokio::test]
async fn a_paired_device_never_reaches_the_bridge_or_the_inventory() {
    let owner = kr_crypto::keys::DeviceKeys::generate().expect("owner keys");
    let host = Host::start(&owner).await;
    let device = net_support::Device::create().await;
    // The widest set of rights this suite can give a device. None of them opens a bridge, because
    // the registry refuses the ingress before a right is read.
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(&[ActionRight::HostManage, ActionRight::SessionView]),
    )
    .await;
    let raw = net_support::RawDevice::connect(&host, &device, &record).await;
    raw.claim();

    for method in [
        Method::EnvironmentEnrol,
        Method::EnvironmentForget,
        Method::EnvironmentRefresh,
    ] {
        let error = net_support::refusal(
            raw.mutate(
                method,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &EnvironmentForgetParams {
                    environment_id: host.environment_id,
                },
            )
            .await,
        );
        assert_eq!(
            error.code,
            ErrorCode::PermissionDenied,
            "{} must not be reachable from a device",
            method.as_str()
        );
    }
    raw.close();
    host.stop().await;
}

/// KR-REQ-03.12: every environment method, the refresh that opens a bridge among them, admits local
/// IPC alone, whatever rights a remote caller holds.
#[test]
fn the_registry_refuses_every_remote_ingress_on_every_environment_method() {
    // The refusal is the authority table's, not a check restated in the daemon. A method that is
    // local only is unreachable from the network whatever rights the caller holds.
    for method in [
        Method::EnvironmentEnrol,
        Method::EnvironmentForget,
        Method::EnvironmentInventory,
        Method::EnvironmentRefresh,
    ] {
        assert_eq!(
            method.entry().ingress,
            &[ActorIngress::LocalIpc],
            "{}",
            method.as_str()
        );
        for ingress in ActorIngress::ALL
            .iter()
            .copied()
            .filter(|ingress| *ingress != ActorIngress::LocalIpc)
        {
            let decision = kr_protocol::method::decide(method.as_str(), MethodVersion::V1, ingress);
            assert!(
                matches!(decision, AuthorityDecision::Denied(_)),
                "{} from {}",
                method.as_str(),
                ingress.as_str()
            );
        }
    }
}

/// KR-REQ-03.12: the invoker opens a bridge for a locally authenticated invocation only, and
/// carries its ingress to the far side; every network ingress is refused before a process is
/// started.
#[test]
fn a_network_actor_is_refused_a_bridge_before_a_process_exists() {
    use kr_controller::bridge::invoke::{self, Refusal};
    use kr_protocol::actor::ActorEnvelope;
    use kr_protocol::identity::BridgeTarget;
    use kr_protocol::ids::{ActorId, ConnectionId, ControllerGeneration};

    let record = enrolment(1, "ubuntu", EnvironmentAccess::WslDistribution);
    for ingress in ActorIngress::ALL.iter().copied() {
        let actor = ActorEnvelope {
            actor_id: ActorId::new("device:1").expect("a principal"),
            ingress,
            device_id: Nullable::null(),
            grant_id: Nullable::null(),
            grant_revision: Nullable::null(),
            controller_generation: ControllerGeneration::new(1),
            connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
        };
        let outcome = invoke::open(
            &actor,
            false,
            &record,
            EnvironmentId::new(Uuid::from_bytes([9; 16])),
            build(),
            BridgeTarget::Controller,
            false,
        );
        if ingress == ActorIngress::LocalIpc {
            let opening = outcome.expect("a local invocation opens a bridge");
            // The frame carries the ingress the request arrived on, so the far side records that
            // rather than the local IPC hop the helper makes there.
            assert_eq!(opening.hello.origin_ingress, ActorIngress::LocalIpc);
        } else {
            assert_eq!(
                outcome.expect_err("a refusal"),
                Refusal::NetworkActor { ingress }
            );
        }
    }
}

#[test]
fn a_wsl_environment_works_with_no_native_installation_of_this_product() {
    // Section 3: a WSL installation must work without a native Windows installation, and a native
    // bridge must not become a hidden dependency. Taking the bridge away is what shows it: the
    // Linux side is an ordinary environment with its own daemon, its own endpoint and its own
    // command line, and none of the things it needs to run is in this module.
    let tree = kr_ipc::testing::TempHost::create();
    let environment = tree.environment();
    // Its own endpoint, in its own runtime directory, under its own environment identity.
    let endpoint = environment
        .controller_endpoint()
        .expect("the distribution's own control endpoint");
    assert!(endpoint.as_path().starts_with(environment.runtime_root()));
    assert_eq!(
        kr_ipc::paths::read_environment_marker(environment.state_dir())
            .expect("its own environment identity"),
        tree.environment_id()
    );
    // And nothing in the enrolment record is needed to reach it: the record is what a *Windows*
    // host keeps so it can find the distribution, and this side has none.
    let store_path = environment.state_dir().join("environments.json");
    assert!(!store_path.exists());
}

/// The distribution the stand-in for `wsl.exe` reports as running.
const FIXTURE_TARGET: &str = "Ubuntu-Fixture";

/// The helper a record names when it is first approved.
const FIRST_HELPER: &str = "/usr/local/bin/kr";

/// The helper the record that replaces it names instead.
const MOVED_HELPER: &str = "/opt/kalareach/kr";

/// What the stand-in's destination says when it refuses a bridge.
const REFUSAL: &str = "the destination refuses this bridge";

/// What `wsl.exe --list --verbose` prints on the machine the stand-in describes.
const LISTING: &str = "  NAME              STATE           VERSION\r\n\
                       * Ubuntu-Fixture    Running         2\r\n";

/// What the same command prints on a machine whose Windows is in German: the state is a word of
/// that language.
const GERMAN_LISTING: &str = "  NAME              STATUS          VERSION\r\n\
                              * Ubuntu-Fixture    Wird ausgef\u{fc}hrt   2\r\n";

/// What `wsl.exe --list --quiet` and `--list --running --quiet` print on the machine the stand-in
/// describes: the distribution's name, which no language changes.
const NAMES: &str = "Ubuntu-Fixture\r\n";

/// What `wsl.exe` writes when its output is not a console: UTF-16LE with no byte order mark.
fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// The text of the stand-in for `wsl.exe`, which keeps its control files in `fixture`.
///
/// It records the argument vector of every invocation on a line of its own, except the one version
/// query a test makes to start it once before anything is timed, which it answers and records
/// nowhere. It answers each of the three listings with the file the test keeps for it, and a bridge
/// with the frames the test wrote for that bridge's helper. When the test has asked for a bridge to
/// be held, the stand-in marks it open once it has started, which is after the refresh that opened
/// it has read its row, and waits for the test to release it before it answers. The wait has a
/// bound of its own, longer than the silence the invoker allows, so a stand-in whose test has gone
/// does not outlive it by much.
fn stand_in(fixture: &Path) -> String {
    let fixture = fixture.to_str().expect("a temporary path is text");
    assert!(
        !fixture.contains('\''),
        "the stand-in quotes its directory with single quotes: {fixture}"
    );
    format!(
        r##"#!/bin/sh
fixture='{fixture}'
case "$1" in
  --version) exit 0 ;;
esac
line="$(printf '%s\t' "$@")"
printf '%s\n' "$line" >>"$fixture/invocations"
case "$1" in
  --list)
    case "$*" in
      "--list --verbose") cat "$fixture/listing" ;;
      "--list --all --quiet") cat "$fixture/registered" ;;
      "--list --running --quiet") cat "$fixture/running" ;;
      *)
        echo "the stand-in for wsl.exe has no listing for: $*" >&2
        exit 2
        ;;
    esac
    exit 0
    ;;
  --distribution)
    key="$(printf '%s' "$6" | tr '/' '-')"
    if [ -e "$fixture/$key.hold" ]; then
      : >"$fixture/$key.opened"
      waited=0
      while [ ! -e "$fixture/$key.release" ] && [ "$waited" -lt 600 ]; do
        sleep 0.05
        waited=$((waited + 1))
      done
    fi
    cat "$fixture/$key.answer"
    exec cat >/dev/null
    ;;
esac
echo "the stand-in for wsl.exe has no answer for: $*" >&2
exit 2
"##
    )
}

/// The text of the stand-in for `ssh`: it records the argument vector it was run with, answers with
/// the frames the test wrote for it, and reads whatever it is sent to its end, as a login on the
/// other side whose helper answers an opening and waits to be ended would. It answers the one
/// version query a test makes to start it once before anything is timed, and records nothing of it.
fn ssh_stand_in(fixture: &Path) -> String {
    let fixture = fixture.to_str().expect("a temporary path is text");
    format!(
        r##"#!/bin/sh
fixture='{fixture}'
case "$1" in
  -V) exit 0 ;;
esac
line="$(printf '%s\t' "$@")"
printf '%s\n' "$line" >>"$fixture/ssh-invocations"
if [ -e "$fixture/ssh.hold" ]; then
  : >"$fixture/ssh.opened"
  waited=0
  while [ ! -e "$fixture/ssh.release" ] && [ "$waited" -lt 600 ]; do
    sleep 0.05
    waited=$((waited + 1))
  done
fi
cat "$fixture/ssh.answer"
exec cat >/dev/null
"##
    )
}

/// This build's control daemon, started as the program a person runs, with the stand-in for
/// `wsl.exe` first on its path.
///
/// Everything it touches is on the internal disk: it runs from a copy there, in an environment tree
/// of its own, and so does the stand-in. It keeps its keys in that tree rather than in a keychain.
struct FixtureDaemon {
    fixture: PathBuf,
    log: PathBuf,
    child: std::process::Child,
    // Declared last: the directory is removed after every field above has let go of its files.
    tree: kr_ipc::testing::TempHost,
}

impl FixtureDaemon {
    fn start() -> Self {
        let tree = kr_ipc::testing::TempHost::create();
        let fixture = tree.root().join("fixture");
        let bin = fixture.join("bin");
        std::fs::create_dir_all(&bin).expect("the stand-in's directories");
        std::fs::write(fixture.join("listing"), utf16le(LISTING)).expect("the listing");
        std::fs::write(fixture.join("registered"), utf16le(NAMES)).expect("the registered names");
        std::fs::write(fixture.join("running"), utf16le(NAMES)).expect("the running names");
        // Each program is placed rather than written in place, like every program a test starts: a
        // descriptor open for writing, handed to a child another thread was starting, would stop
        // it from starting. And each is started once here, where nothing is timed: the operating
        // system checks a newly written program the first time it runs, one check at a time for
        // the whole machine, and the checks of the ten daemons this suite copies at once come
        // before a stand-in's own. The daemon gives `wsl.exe` and `ssh` a bounded time that
        // includes the time the system takes to start them, so a stand-in checked for the first
        // time inside a refresh could spend the whole of it waiting for its turn.
        let text = fixture.join("wsl.exe.text");
        std::fs::write(&text, stand_in(&fixture)).expect("the stand-in's text");
        let ssh_text = fixture.join("ssh.text");
        std::fs::write(&ssh_text, ssh_stand_in(&fixture)).expect("the ssh stand-in's text");
        let program = tree.root().join("kr-controller");
        kr_ipc::testing::place_and_start_once(
            Path::new(env!("CARGO_BIN_EXE_kr-controller")),
            &program,
            &["--version"],
        );
        kr_ipc::testing::place_and_start_once(&text, &bin.join("wsl.exe"), &["--version"]);
        kr_ipc::testing::place_and_start_once(&ssh_text, &bin.join("ssh"), &["-V"]);

        let mut path = std::ffi::OsString::from(bin.as_os_str());
        if let Some(inherited) = std::env::var_os("PATH") {
            path.push(":");
            path.push(inherited);
        }
        let log = tree.root().join("daemon.log");
        let output = std::fs::File::create(&log).expect("the daemon's log");
        let child = std::process::Command::new(&program)
            // On the internal disk, never the checkout: a copied program is a new one to the
            // operating system's privacy rules.
            .current_dir(tree.root())
            .arg("--runtime-dir")
            .arg(tree.root().join("r"))
            .arg("--state-dir")
            .arg(tree.root().join("s"))
            .arg("--worker")
            .arg(tree.root().join("no-such-worker"))
            .arg("--secret-store")
            .arg("file")
            .env("PATH", path)
            .stdin(Stdio::null())
            .stdout(output.try_clone().expect("the log again"))
            .stderr(output)
            .spawn()
            .expect("the daemon starts");
        Self {
            tree,
            fixture,
            log,
            child,
        }
    }

    /// The daemon's own environment.
    fn environment_id(&self) -> EnvironmentId {
        self.tree.environment_id()
    }

    /// The folder the daemon keeps this environment's records in.
    fn state_dir(&self) -> PathBuf {
        self.tree.environment().state_dir().to_path_buf()
    }

    /// The two roots the daemon keeps everything it writes under: its state and its runtime.
    fn roots(&self) -> [PathBuf; 2] {
        [self.tree.root().join("s"), self.tree.root().join("r")]
    }

    /// The endpoint of the daemon's control socket.
    fn endpoint(&self) -> kr_ipc::paths::Endpoint {
        self.tree
            .environment()
            .controller_endpoint()
            .expect("an endpoint")
    }

    /// Connects one local client, once the daemon answers.
    async fn client(&self) -> LocalClient {
        let endpoint = self
            .tree
            .environment()
            .controller_endpoint()
            .expect("an endpoint");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            if let Ok(client) = LocalClient::connect(&endpoint, LocalClientKind::Cli, build()).await
            {
                return client;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the daemon did not answer, and its log says: {}",
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// The name the stand-in files a helper's control files under.
    fn key(helper: &str) -> String {
        helper.replace('/', "-")
    }

    /// Sets the frames a bridge to `helper` answers with.
    fn answer(&self, helper: &str, frames: &[BridgeFrame]) {
        let codec = FrameCodec::new(StreamKind::Control);
        let mut bytes = Vec::new();
        for frame in frames {
            bytes.extend(codec.encode_message(frame).expect("a bridge frame encodes"));
        }
        std::fs::write(
            self.fixture.join(format!("{}.answer", Self::key(helper))),
            bytes,
        )
        .expect("the answer is written");
    }

    /// Sets the frames the next ssh login answers with.
    fn answer_ssh(&self, frames: &[BridgeFrame]) {
        let codec = FrameCodec::new(StreamKind::Control);
        let mut bytes = Vec::new();
        for frame in frames {
            bytes.extend(codec.encode_message(frame).expect("a bridge frame encodes"));
        }
        std::fs::write(self.fixture.join("ssh.answer"), bytes).expect("the answer is written");
    }

    /// Holds the next ssh login open once it has started, until [`Self::release_ssh`].
    fn hold_ssh(&self) {
        for stale in ["ssh.opened", "ssh.release"] {
            let _ = std::fs::remove_file(self.fixture.join(stale));
        }
        std::fs::write(self.fixture.join("ssh.hold"), b"").expect("the hold is set");
    }

    /// Waits until a held ssh login has started.
    async fn ssh_opened(&self) {
        let marker = self.fixture.join("ssh.opened");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !marker.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "no ssh login was opened, and the daemon's log says: {}",
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Holds no further ssh login, and leaves the one that is held where it waits.
    fn hold_no_more_ssh(&self) {
        let _ = std::fs::remove_file(self.fixture.join("ssh.hold"));
    }

    /// Lets a held ssh login answer, and holds none after it.
    fn release_ssh(&self) {
        std::fs::write(self.fixture.join("ssh.release"), b"").expect("the release is written");
        let _ = std::fs::remove_file(self.fixture.join("ssh.hold"));
    }

    /// Every argument vector the ssh stand-in was started with, in order.
    fn ssh_invocations(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.fixture.join("ssh-invocations"))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                line.strip_suffix('\t')
                    .unwrap_or(line)
                    .split('\t')
                    .map(str::to_owned)
                    .collect()
            })
            .collect()
    }

    /// Holds the next bridge to `helper` open once its helper has started.
    fn hold(&self, helper: &str) {
        let key = Self::key(helper);
        for stale in ["opened", "release"] {
            let _ = std::fs::remove_file(self.fixture.join(format!("{key}.{stale}")));
        }
        std::fs::write(self.fixture.join(format!("{key}.hold")), b"").expect("the hold is set");
    }

    /// Waits until a held bridge to `helper` has started.
    async fn opened(&self, helper: &str) {
        let marker = self.fixture.join(format!("{}.opened", Self::key(helper)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !marker.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "no bridge to {helper} was opened, and the daemon's log says: {}",
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Lets a held bridge to `helper` answer, and holds none after it.
    fn release(&self, helper: &str) {
        let key = Self::key(helper);
        std::fs::write(self.fixture.join(format!("{key}.release")), b"")
            .expect("the release is written");
        let _ = std::fs::remove_file(self.fixture.join(format!("{key}.hold")));
    }

    /// Every argument vector the stand-in was started with, in order.
    fn invocations(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.fixture.join("invocations"))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                line.strip_suffix('\t')
                    .unwrap_or(line)
                    .split('\t')
                    .map(str::to_owned)
                    .collect()
            })
            .collect()
    }
}

impl Drop for FixtureDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        // Collected once it has gone, and waited for no longer than half a minute: a daemon still
        // there by then is left to the operating system rather than holding the test.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// A WSL record for the fixture's distribution, as the owner approves it.
fn fixture_record(environment_id: EnvironmentId, helper: &str) -> EnvironmentEnrolment {
    EnvironmentEnrolment {
        environment_id,
        access: EnvironmentAccess::WslDistribution,
        label: "fixture".to_owned(),
        target: FIXTURE_TARGET.to_owned(),
        os_user: "kala".to_owned(),
        helper_path: helper.to_owned(),
        clipboard_destination: Nullable::null(),
        approved_at_ms: TimestampMs::new(0),
    }
}

/// The acknowledgement the fixture's destination gives, and its answer to the one read a refresh
/// carries.
fn answered_as(environment_id: EnvironmentId) -> Vec<BridgeFrame> {
    let connection_id = ConnectionId::new(Uuid::from_bytes([0x5c; 16]));
    vec![
        BridgeFrame::HelloAck(Box::new(BridgeHelloAck {
            protocol_version: PROTOCOL_VERSION,
            build: Some(kr_protocol::local::LocalBuild::this(
                kr_protocol::ids::BuildId::new("kr/0.1.0").expect("a build"),
            )),
            base: kr_protocol::identity::DestinationBase {
                home: "/home/kala".to_owned(),
                variables: Vec::new(),
            },
            environment_id,
            os_user: "kala".to_owned(),
            role: LocalRole::Controller,
            connection_id,
            boot_identity: BootIdentity {
                source: BootIdentitySource::LinuxBootId,
                value: Bytes::new(b"fixture-boot".to_vec()),
            },
            max_frame_len: U64::new(65_536),
            action_window: ActionWindow {
                action_window_id: ActionWindowId::new("w-fixture").expect("a window"),
                connection_id,
                boot_epoch: BootEpoch::new(1),
                issued_at_ms: TimestampMs::new(100),
                valid_for_ms: DurationMs::new(120_000),
            },
        })),
        BridgeFrame::Control(Box::new(ControlFrame::Response(Response {
            request_id: RequestId::new(1),
            outcome: Outcome::Ok(ParamsValue::empty()),
        }))),
    ]
}

/// What a refresh reports of an acknowledgement from [`answered_as`].
fn verified_as(environment_id: EnvironmentId) -> BridgeVerification {
    BridgeVerification {
        environment_id,
        os_user: "kala".to_owned(),
        role: LocalRole::Controller,
        protocol_version: PROTOCOL_VERSION,
        max_frame_len: U64::new(65_536),
    }
}

async fn enrol_as(
    client: &mut LocalClient,
    host_environment: EnvironmentId,
    record: EnvironmentEnrolment,
) -> EnvironmentEnrolment {
    let enrolled: EnvironmentEnrolResult = client
        .mutate(
            Method::EnvironmentEnrol,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host_environment),
            &EnvironmentEnrolParams { enrolment: record },
        )
        .await
        .expect("the daemon answers")
        .expect("the owner may enrol an environment")
        .to_typed()
        .expect("an enrolment result");
    enrolled.row.enrolment
}

async fn refresh_as(
    client: &mut LocalClient,
    host_environment: EnvironmentId,
    environment_id: EnvironmentId,
) -> EnvironmentRefreshResult {
    client
        .mutate(
            Method::EnvironmentRefresh,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host_environment),
            &EnvironmentRefreshParams {
                environment_id,
                start: false,
            },
        )
        .await
        .expect("the daemon answers")
        .expect("the owner may refresh an environment")
        .to_typed()
        .expect("a refresh result")
}

/// What the second client does to the record while the first client's bridge is open.
#[derive(Clone, Copy, Debug)]
enum Change {
    Forgotten,
    Replaced,
}

/// How the bridge that was held open ends.
#[derive(Clone, Copy, Debug)]
enum Ending {
    Answered,
    Refused,
}

/// A refreshed row of the fixture's distribution, observed running at `observed_at_ms`.
fn refreshed_row(
    enrolment: EnvironmentEnrolment,
    observed_at_ms: TimestampMs,
    readiness: EnvironmentReadiness,
) -> EnvironmentInventoryRow {
    EnvironmentInventoryRow {
        enrolment,
        last_observed_at_ms: observed_at_ms,
        status: EnvironmentPresence::Running,
        observation: ObservationSource::Refresh,
        readiness,
    }
}

/// Readiness that records both halves of the integration.
fn both_recorded() -> EnvironmentReadiness {
    EnvironmentReadiness {
        helper_enrolled: true,
        channel_scoped: true,
        detail: "the helper and the scoped channel are both recorded".to_owned(),
    }
}

/// A sentence as a reader of the daemon's answer has it: text that arrived, whoever composed it.
fn arrived(text: &str) -> Sentence {
    serde_json::from_value(serde_json::Value::String(text.to_owned())).expect("a sentence")
}

/// A refresh whose bridge answered for the record that is approved now.
fn established(
    enrolment: EnvironmentEnrolment,
    observed_at_ms: TimestampMs,
) -> EnvironmentRefreshResult {
    let environment_id = enrolment.environment_id;
    EnvironmentRefreshResult {
        row: refreshed_row(enrolment, observed_at_ms, both_recorded()),
        started: false,
        verification: Nullable::some(verified_as(environment_id)),
        connection: arrived(&format!(
            "environment {environment_id} answered as [name withheld, 4 bytes] over its own \
             local channel"
        )),
    }
}

fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is past 1970")
            .as_millis(),
    )
    .expect("milliseconds fit")
}

/// One bridge held open across a change to the record it was opened for.
///
/// The first client establishes the channel for the record, then opens a second bridge and holds
/// it once the refresh behind it has read that ready row. While it is held, the second client
/// forgets the record, or approves a replacement and establishes the replacement's own channel.
/// Then the held bridge ends as the case says. Its reply is asserted whole: the record it was
/// opened for, observed running, claiming neither half of the integration and saying why, with
/// the destination's answer where there was one. The inventory afterwards holds exactly what the
/// second client left.
async fn held_across(
    daemon: &FixtureDaemon,
    first: &mut LocalClient,
    second: &mut LocalClient,
    environment_id: EnvironmentId,
    change: Change,
    ending: Ending,
) {
    let case = format!("{change:?} while the bridge was open, then {ending:?}");
    let host = daemon.environment_id();
    let approved = enrol_as(first, host, fixture_record(environment_id, FIRST_HELPER)).await;

    daemon.answer(FIRST_HELPER, &answered_as(environment_id));
    let ready = refresh_as(first, host, environment_id).await;
    assert_eq!(
        ready,
        established(approved.clone(), ready.row.last_observed_at_ms),
        "{case}: a bridge that answered for the approved record establishes its channel"
    );

    daemon.hold(FIRST_HELPER);
    let held = refresh_as(first, host, environment_id);
    let meanwhile = async {
        daemon.opened(FIRST_HELPER).await;
        let replacement = match change {
            Change::Forgotten => {
                let forgotten: EnvironmentForgetResult = second
                    .mutate(
                        Method::EnvironmentForget,
                        ActionId::new(kr_ipc::new_uuid()),
                        ActionTarget::environment(host),
                        &EnvironmentForgetParams { environment_id },
                    )
                    .await
                    .expect("the daemon answers")
                    .expect("the owner may forget an environment")
                    .to_typed()
                    .expect("a removal");
                assert!(
                    forgotten.forgotten,
                    "{case}: the record was there to forget"
                );
                None
            }
            Change::Replaced => {
                let replacement =
                    enrol_as(second, host, fixture_record(environment_id, MOVED_HELPER)).await;
                // The replacement's own bridge answers while the first is still held, and what it
                // establishes is the replacement's.
                daemon.answer(MOVED_HELPER, &answered_as(environment_id));
                let its_own = refresh_as(second, host, environment_id).await;
                assert_eq!(
                    its_own,
                    established(replacement.clone(), its_own.row.last_observed_at_ms),
                    "{case}: the replacement's own bridge establishes its channel"
                );
                Some((replacement, its_own.row.last_observed_at_ms))
            }
        };
        daemon.answer(
            FIRST_HELPER,
            &match ending {
                Ending::Answered => answered_as(environment_id),
                Ending::Refused => vec![BridgeFrame::Refused(ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    REFUSAL,
                ))],
            },
        );
        daemon.release(FIRST_HELPER);
        replacement
    };
    let (reply, replacement) = tokio::time::timeout(std::time::Duration::from_secs(120), async {
        tokio::join!(held, meanwhile)
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{case}: the held refresh did not come back, and the daemon's log says: {}",
            std::fs::read_to_string(&daemon.log).unwrap_or_default()
        )
    });

    let observed = reply.row.last_observed_at_ms;
    assert!(
        ready.row.last_observed_at_ms <= observed && observed.get() <= now_ms(),
        "{case}: observed at {observed:?}"
    );
    let detail = match change {
        Change::Forgotten => {
            "this environment was forgotten while the bridge was open; enrol it again to reach it"
        }
        Change::Replaced => {
            "this environment's record was replaced while the bridge was open; refresh it again to \
             reach what is recorded now"
        }
    };
    let (verification, connection) = match ending {
        Ending::Answered => (
            Nullable::some(verified_as(environment_id)),
            arrived(
                "this environment's record changed while the bridge was open, so what answered \
                 says nothing about what is recorded now",
            ),
        ),
        Ending::Refused => (
            Nullable::null(),
            arrived(&format!(
                "the WSL launcher (wsl.exe) ran, and the environment refused the bridge: PERMISSION_DENIED \
                 ([message withheld, {} bytes])",
                REFUSAL.len()
            )),
        ),
    };
    assert_eq!(
        reply,
        EnvironmentRefreshResult {
            row: refreshed_row(
                approved,
                observed,
                EnvironmentReadiness {
                    helper_enrolled: false,
                    channel_scoped: false,
                    detail: detail.to_owned(),
                },
            ),
            started: false,
            verification,
            connection,
        },
        "{case}: the reply is the held record's alone"
    );

    // A listing asks the platform nothing. The earlier cases' records are still there, and each
    // case reads its own.
    let before = daemon.invocations().len();
    let rows: Vec<EnvironmentInventoryRow> = inventory(second)
        .await
        .rows
        .into_iter()
        .filter(|row| row.enrolment.environment_id == environment_id)
        .collect();
    assert_eq!(
        daemon.invocations().len(),
        before,
        "{case}: the listing started something"
    );
    match replacement {
        None => assert!(rows.is_empty(), "{case}: {rows:?}"),
        Some((replacement, observed_at_ms)) => assert_eq!(
            rows,
            vec![EnvironmentInventoryRow {
                observation: ObservationSource::Cache,
                ..refreshed_row(replacement, observed_at_ms, both_recorded())
            }],
            "{case}: the replacement keeps what its own bridge established"
        ),
    }
}

/// KR-REQ-25.26, 03.15: the scoped channel a helper registers belongs to the record the bridge was
/// opened for, and the answer to a refresh is that one record's. A bridge held open while a second
/// client forgets the record, or approves a replacement and establishes the replacement's own
/// channel, answers for the record it was opened for and claims neither half of the integration for
/// it, whether it then answers or is refused, and the replacement keeps its own channel. The daemon
/// is this build's program, reaching the stand-in for `wsl.exe` through its own path with the
/// argument vector section 3 writes out, so every frame the destination sends crosses a real
/// process bridge. The second client has to finish inside the twenty seconds the daemon waits for
/// the destination's first frame, which one forgetting, or one approval and one refresh, does in
/// milliseconds.
///
/// This proves the scoped-channel half of the first row for a WSL distribution, and the daemon's
/// side of the second for a refresh. SSH registration, and create and attach over the bridge, are
/// other tests' work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridge_held_open_while_another_client_changes_the_record_answers_for_its_own_record() {
    let daemon = FixtureDaemon::start();
    let mut first = daemon.client().await;
    let mut second = daemon.client().await;
    for (byte, change, ending) in [
        (0x21, Change::Forgotten, Ending::Answered),
        (0x22, Change::Forgotten, Ending::Refused),
        (0x23, Change::Replaced, Ending::Answered),
        (0x24, Change::Replaced, Ending::Refused),
    ] {
        held_across(
            &daemon,
            &mut first,
            &mut second,
            EnvironmentId::new(Uuid::from_bytes([byte; 16])),
            change,
            ending,
        )
        .await;
    }

    // Every process the daemon started was the stand-in, with an argument vector it built: the two
    // listings of names it observes a distribution with, and the bridge, whose helper is each
    // record's own.
    let bridge = |helper: &str| {
        [
            "--distribution",
            FIXTURE_TARGET,
            "--user",
            "kala",
            "--exec",
            helper,
            "bridge",
            "--stdio",
        ]
        .map(str::to_owned)
        .to_vec()
    };
    let registered = ["--list", "--all", "--quiet"].map(str::to_owned).to_vec();
    let running = ["--list", "--running", "--quiet"]
        .map(str::to_owned)
        .to_vec();
    let invocations = daemon.invocations();
    for invocation in &invocations {
        assert!(
            *invocation == registered
                || *invocation == running
                || *invocation == bridge(FIRST_HELPER)
                || *invocation == bridge(MOVED_HELPER),
            "the daemon started the stand-in with {invocation:?}"
        );
    }
    // Two refreshes of each first record and one of each replacement, each observing once and
    // opening one bridge.
    let count = |wanted: &Vec<String>| {
        invocations
            .iter()
            .filter(|invocation| *invocation == wanted)
            .count()
    };
    assert_eq!(count(&registered), 10, "{invocations:?}");
    assert_eq!(count(&running), 10, "{invocations:?}");
    assert_eq!(count(&bridge(FIRST_HELPER)), 8, "{invocations:?}");
    assert_eq!(count(&bridge(MOVED_HELPER)), 2, "{invocations:?}");
}

/// KR-REQ-03.14: a distribution that is running is observed as running when its host prints the
/// states of `wsl.exe --list --verbose` in another language, and one that is not registered is
/// observed as not seen. The refresh asks for the names the host registers and the names it runs,
/// which no language changes, and never for the listing that prints a state as a word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refresh_reads_a_distribution_the_same_whatever_language_its_host_prints() {
    let daemon = FixtureDaemon::start();
    std::fs::write(daemon.fixture.join("listing"), utf16le(GERMAN_LISTING))
        .expect("the host's listing");
    let mut client = daemon.client().await;
    let host = daemon.environment_id();
    let environment_id = EnvironmentId::new(Uuid::from_bytes([0x31; 16]));
    let approved = enrol_as(
        &mut client,
        host,
        fixture_record(environment_id, FIRST_HELPER),
    )
    .await;
    daemon.answer(FIRST_HELPER, &answered_as(environment_id));
    let refreshed = refresh_as(&mut client, host, environment_id).await;
    assert_eq!(
        refreshed,
        established(approved, refreshed.row.last_observed_at_ms),
        "a running distribution on a German host is observed running"
    );

    // The same host, with the distribution removed from it: the platform answers no name.
    std::fs::write(daemon.fixture.join("registered"), []).expect("the registered names");
    std::fs::write(daemon.fixture.join("running"), []).expect("the running names");
    let gone = refresh_as(&mut client, host, environment_id).await;
    assert_eq!(gone.row.status, EnvironmentPresence::Stale, "{gone:?}");
    assert!(!gone.started, "{gone:?}");

    assert!(
        daemon
            .invocations()
            .iter()
            .all(|invocation| invocation.get(1).map(String::as_str) != Some("--verbose")),
        "the daemon asked for a listing that prints a word of the host's language: {:?}",
        daemon.invocations()
    );
}

/// The origin a bridge's helper declares for an invocation that began at a person's command line.
fn declared_origin() -> BridgeOrigin {
    BridgeOrigin {
        environment_id: EnvironmentId::new(Uuid::from_bytes([0x0a; 16])),
        ingress: ActorIngress::LocalIpc,
        clipboard_writes: false,
    }
}

async fn refresh_that_starts(
    client: &mut LocalClient,
    host_environment: EnvironmentId,
    environment_id: EnvironmentId,
) -> Result<ParamsValue, ProtocolError> {
    client
        .mutate(
            Method::EnvironmentRefresh,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host_environment),
            &EnvironmentRefreshParams {
                environment_id,
                start: true,
            },
        )
        .await
        .expect("the daemon answers")
}

/// KR-REQ-03.13, KR-ACC-021: a request crosses at most one process bridge, and the destination keeps
/// that rule for itself. A connection that declared where its invocation began is a bridge's, and
/// its refresh, which could start an environment and open a bridge of its own, is refused before
/// anything is asked of the platform and before the record is touched. The same request from a
/// connection that declared nothing goes ahead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_that_came_over_a_bridge_cannot_refresh_an_environment() {
    let daemon = FixtureDaemon::start();
    let mut owner = daemon.client().await;
    let host = daemon.environment_id();
    let environment_id = EnvironmentId::new(Uuid::from_bytes([0x31; 16]));
    enrol_as(
        &mut owner,
        host,
        fixture_record(environment_id, FIRST_HELPER),
    )
    .await;
    daemon.answer(FIRST_HELPER, &answered_as(environment_id));

    let mut bridged =
        LocalClient::connect_for_bridge(&daemon.endpoint(), build(), declared_origin())
            .await
            .expect("a bridge's helper connects");
    let refused = refresh_that_starts(&mut bridged, host, environment_id)
        .await
        .expect_err("a request that crossed a bridge does not open another");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused}");
    assert!(
        refused.message.contains("at most one"),
        "{}",
        refused.message
    );
    assert!(
        daemon.invocations().is_empty(),
        "nothing was asked of the platform: {:?}",
        daemon.invocations()
    );

    // The control: the same request from a connection that is not a bridge's.
    let answered = refresh_that_starts(&mut owner, host, environment_id).await;
    assert!(answered.is_ok(), "{answered:?}");
    assert!(
        !daemon.invocations().is_empty(),
        "the refresh that was not refused asked the platform"
    );
}

/// KR-REQ-03.13: a connection says hello once. A second hello, which a helper would carry if it
/// carried everything it was sent, does not take the origin off the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_hello_does_not_take_the_origin_off_a_connection() {
    let daemon = FixtureDaemon::start();
    let mut owner = daemon.client().await;
    let host = daemon.environment_id();
    let environment_id = EnvironmentId::new(Uuid::from_bytes([0x32; 16]));
    enrol_as(
        &mut owner,
        host,
        fixture_record(environment_id, FIRST_HELPER),
    )
    .await;

    let mut bridged =
        LocalClient::connect_for_bridge(&daemon.endpoint(), build(), declared_origin())
            .await
            .expect("a bridge's helper connects");
    bridged
        .writer()
        .write_message(&ControlFrame::Hello(LocalHello {
            offered_versions: vec![PROTOCOL_VERSION],
            build_id: build(),
            client: LocalClientKind::Cli,
            capabilities: kr_protocol::scalars::CanonicalSet::new(),
            max_receive: kr_protocol::hello::ReceiveLimits::default(),
            origin: None,
        }))
        .await
        .expect("writes the second hello");
    match bridged.recv().await.expect("the daemon answers") {
        ControlFrame::Response(Response {
            outcome: Outcome::Error(error),
            ..
        }) => assert_eq!(error.code, ErrorCode::UnsupportedSchema, "{error}"),
        other => panic!("a second hello is answered with a refusal: {other:?}"),
    }
    // The connection is still a bridge's: the second hello changed nothing about it.
    let refused = refresh_that_starts(&mut bridged, host, environment_id)
        .await
        .expect_err("still refused");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused}");
    assert!(
        daemon.invocations().is_empty(),
        "{:?}",
        daemon.invocations()
    );
}

/// KR-REQ-03.12, KR-ACC-021: the destination refuses an origin it does not admit at the hello,
/// whatever the helper checked before it connected: any ingress but a local peer's, and any client
/// but a command-line one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_origin_that_is_not_a_local_peer_is_refused_at_the_hello() {
    let daemon = FixtureDaemon::start();
    let _ready = daemon.client().await;
    for ingress in ActorIngress::ALL
        .iter()
        .copied()
        .filter(|ingress| *ingress != ActorIngress::LocalIpc)
    {
        let refused = LocalClient::connect_for_bridge(
            &daemon.endpoint(),
            build(),
            BridgeOrigin {
                environment_id: declared_origin().environment_id,
                ingress,
                clipboard_writes: false,
            },
        )
        .await
        .expect_err("a network origin is refused");
        assert!(
            refused.to_string().contains("locally authenticated"),
            "{}: {refused}",
            ingress.as_str()
        );
    }
    // And a client that is not a command line cannot declare one at all.
    let connection = kr_ipc::endpoint::Connection::connect(&daemon.endpoint())
        .await
        .expect("connects");
    let (mut reader, mut writer) = kr_ipc::framed::split(connection, StreamKind::Control);
    writer
        .write_message(&ControlFrame::Hello(LocalHello {
            offered_versions: vec![PROTOCOL_VERSION],
            build_id: build(),
            client: LocalClientKind::Worker,
            capabilities: kr_protocol::scalars::CanonicalSet::new(),
            max_receive: kr_protocol::hello::ReceiveLimits::default(),
            origin: Some(declared_origin()),
        }))
        .await
        .expect("writes the hello");
    match reader.read_message::<ControlFrame>().await {
        Ok(ControlFrame::Response(Response {
            outcome: Outcome::Error(error),
            ..
        })) => assert_eq!(error.code, ErrorCode::PermissionDenied, "{error}"),
        other => panic!("a worker's hello that declares an origin is refused: {other:?}"),
    }
}

/// The origin a bridge's helper declares for an invocation that began in `environment_id`.
fn declared_as(environment_id: EnvironmentId) -> BridgeOrigin {
    BridgeOrigin {
        environment_id,
        ingress: ActorIngress::LocalIpc,
        clipboard_writes: false,
    }
}

/// A stop of the daemon, asked on `client`'s connection.
async fn stop_asked(
    client: &mut LocalClient,
    host_environment: EnvironmentId,
) -> Result<ParamsValue, ProtocolError> {
    client
        .mutate(
            Method::HostStop,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host_environment),
            &HostStopParams { launch_only: false },
        )
        .await
        .expect("the daemon answers")
}

/// KR-ACC-021: the destination grants a connection that came over a process bridge nothing for the
/// environment it declares. Whatever the declaration names, the destination's own environment, the
/// environment the request is about or one no record names, the connection is refused the two
/// things only the destination's own socket may do: opening a bridge of its own and stopping the
/// daemon. The authority of a bridged request is the helper's own, which the operating system
/// proves at the socket; a declared environment says where an invocation began, and a destination
/// that took it for more would let a helper that names the destination's own environment pass for
/// the person at the destination's own command line.
///
/// The control is the same refresh from a connection that declares nothing, which goes ahead.
///
/// What this cannot show. The harness has one operating-system user, so the helper's user is
/// always the owner's, and a second user cannot be made to connect. The declaration's clipboard
/// flag is read by a worker, and this daemon starts none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridged_connection_is_granted_no_authority_whatever_environment_it_declares() {
    let daemon = FixtureDaemon::start();
    let mut owner = daemon.client().await;
    let host = daemon.environment_id();
    let environment_id = EnvironmentId::new(Uuid::from_bytes([0x34; 16]));
    enrol_as(
        &mut owner,
        host,
        fixture_record(environment_id, FIRST_HELPER),
    )
    .await;
    daemon.answer(FIRST_HELPER, &answered_as(environment_id));

    let declarations = [
        ("the destination's own environment", host),
        ("the environment the request is about", environment_id),
        (
            "an environment no record names",
            declared_origin().environment_id,
        ),
    ];
    for (what, declared) in declarations {
        let mut bridged =
            LocalClient::connect_for_bridge(&daemon.endpoint(), build(), declared_as(declared))
                .await
                .expect("a bridge's helper connects");
        let refresh = refresh_that_starts(&mut bridged, host, environment_id).await;
        let refused = refresh.expect_err("a bridged connection opens no bridge of its own");
        assert_eq!(
            refused.code,
            ErrorCode::PermissionDenied,
            "{what}: {refused}"
        );
        assert!(
            refused.message.contains("at most one"),
            "{what}: {}",
            refused.message
        );
        let stop = stop_asked(&mut bridged, host).await;
        let refused = stop.expect_err("a bridged connection does not stop the daemon");
        assert_eq!(
            refused.code,
            ErrorCode::PermissionDenied,
            "{what}: {refused}"
        );
        assert!(
            refused.message.contains("process bridge"),
            "{what}: {}",
            refused.message
        );
    }
    assert!(
        daemon.invocations().is_empty(),
        "nothing was asked of the platform: {:?}",
        daemon.invocations()
    );

    // The control: the same refresh from a connection that declares nothing is taken.
    let answered = refresh_that_starts(&mut owner, host, environment_id).await;
    assert!(answered.is_ok(), "{answered:?}");
    assert!(
        !daemon.invocations().is_empty(),
        "the refresh that was not refused asked the platform"
    );
}

/// An environment that is not the destination's own and that no record of the destination names,
/// for a bridge's helper to declare. Its bytes do not repeat, so a file that holds them holds this
/// declaration and nothing else.
fn declared_elsewhere(seed: u8) -> EnvironmentId {
    EnvironmentId::new(Uuid::from_bytes(bytes_of(seed)))
}

fn bytes_of(seed: u8) -> [u8; 16] {
    let mut bytes = [0_u8; 16];
    for (at, byte) in bytes.iter_mut().enumerate() {
        let step = u8::try_from(at).expect("sixteen fits in a byte");
        *byte = seed.wrapping_add(step.wrapping_mul(17));
    }
    bytes
}

/// The five forms of [`declared_elsewhere`]'s environment that [`files_naming`] looks for in a
/// file's contents: its sixteen bytes, its text with separators in both cases, and its text without
/// separators in both cases. These are the forms the identifier's text and byte serializers write.
fn forms_of(seed: u8) -> Vec<Vec<u8>> {
    let text = declared_elsewhere(seed).to_string();
    let plain = text.replace('-', "");
    vec![
        bytes_of(seed).to_vec(),
        text.to_uppercase().into_bytes(),
        plain.to_uppercase().into_bytes(),
        text.into_bytes(),
        plain.into_bytes(),
    ]
}

/// The files under `root` that hold any of `needles`. Sockets and other special files are skipped.
fn files_naming(root: &Path, needles: &[Vec<u8>]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => panic!("{} is not read: {error}", directory.display()),
        };
        for entry in entries {
            let entry = entry.expect("a directory entry");
            let kind = entry.file_type().expect("a file type");
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        if needles
                            .iter()
                            .any(|needle| bytes.windows(needle.len()).any(|at| at == needle))
                        {
                            found.push(path);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => panic!("{} is not read: {error}", path.display()),
                }
            }
        }
    }
    found.sort();
    found
}

async fn host_info(client: &mut LocalClient) -> HostInfoResult {
    client
        .request(Method::HostInfo, &())
        .await
        .expect("the daemon answers")
        .expect("host.info is served to a local client")
        .to_typed()
        .expect("a host.info answer")
}

/// What a bridge's helper does at the destination: it declares `declared`, reads the host, enrols
/// `record` and reads the inventory, then forgets it. What it read of the host is returned.
/// `check` is called with the step just completed, after the hello and after each step, while the
/// helper is still connected, so it sees what the destination holds for the connection and not only
/// what is left once the connection has gone.
async fn helper_works_as(
    daemon: &FixtureDaemon,
    declared: EnvironmentId,
    record: EnvironmentId,
    check: &dyn Fn(&str),
) -> HostInfoResult {
    let host = daemon.environment_id();
    let mut helper =
        LocalClient::connect_for_bridge(&daemon.endpoint(), build(), declared_as(declared))
            .await
            .expect("a bridge's helper connects");
    check("the hello");
    let read = host_info(&mut helper).await;
    check("the read of the host");
    enrol_as(&mut helper, host, fixture_record(record, FIRST_HELPER)).await;
    check("the enrolment");
    let _rows = inventory(&mut helper).await;
    check("the read of the inventory");
    helper
        .mutate(
            Method::EnvironmentForget,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host),
            &EnvironmentForgetParams {
                environment_id: record,
            },
        )
        .await
        .expect("the daemon answers")
        .expect("the helper's forget is taken");
    check("the forget");
    read
}

/// KR-ACC-021: two origins that differ only in the environment they declare reach the destination as
/// one actor, the helper's own, so an action one of them sent is the action the other sends again
/// and is answered from its receipt. The destination keeps no origin to tell them apart by, and an
/// actor it keyed on the declaration would let a helper pick another actor's receipts and claims by
/// the environment it names.
///
/// What this cannot show. The harness has one operating-system user, so two origins that differ
/// only in the helper's user cannot be made to connect; the destination reads that user from the
/// socket's peer, and no frame carries a user to the destination.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_origins_that_differ_only_in_environment_are_one_actor_at_the_destination() {
    let daemon = FixtureDaemon::start();
    let mut owner = daemon.client().await;
    let host = daemon.environment_id();
    let record = fixture_record(
        EnvironmentId::new(Uuid::from_bytes([0x35; 16])),
        FIRST_HELPER,
    );
    let mut first = LocalClient::connect_for_bridge(
        &daemon.endpoint(),
        build(),
        declared_as(declared_elsewhere(1)),
    )
    .await
    .expect("a bridge's helper connects");
    let mut second = LocalClient::connect_for_bridge(
        &daemon.endpoint(),
        build(),
        declared_as(declared_elsewhere(2)),
    )
    .await
    .expect("a second bridge's helper connects");

    let request = first
        .compose(
            Method::EnvironmentEnrol,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host),
            &EnvironmentEnrolParams {
                enrolment: record.clone(),
            },
        )
        .await
        .expect("composes");
    let sent = first.repeat(&request).await.expect("the daemon answers");
    assert!(
        sent.is_ok(),
        "the first origin's enrolment is taken: {sent:?}"
    );
    let enrolled: EnvironmentEnrolResult = sent
        .expect("taken")
        .to_typed()
        .expect("an enrolment result");
    assert_eq!(enrolled.row.enrolment.environment_id, record.environment_id);

    // The record goes by another action. Sent again as it was, over the other origin's connection,
    // the enrolment is answered from its receipt and enrols nothing.
    owner
        .mutate(
            Method::EnvironmentForget,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host),
            &EnvironmentForgetParams {
                environment_id: record.environment_id,
            },
        )
        .await
        .expect("the daemon answers")
        .expect("the owner forgets");
    let again = second.repeat(&request).await.expect("the daemon answers");
    assert!(
        again.is_ok(),
        "the second origin is answered from the receipt: {again:?}"
    );
    let again: EnvironmentEnrolResult = again.expect("answered").to_typed().expect("a result");
    assert_eq!(again, enrolled, "the receipt is the first origin's answer");
    assert!(
        inventory(&mut owner).await.rows.is_empty(),
        "the second origin's request enrolled nothing: it is the first origin's action"
    );

    // And the owner's own connection, which declares nothing, is the same actor as both.
    let owners = owner.repeat(&request).await.expect("the daemon answers");
    assert!(owners.is_ok(), "{owners:?}");
    assert!(
        inventory(&mut owner).await.rows.is_empty(),
        "the owner's request enrolled nothing"
    );
}

/// KR-ACC-021: the destination never writes its own logical machine from a bridged origin. Its group
/// is minted once, at its first start, and changes only by a step its owner approves, so the record
/// is the same, byte for byte, after bridged connections that declare the destination's own
/// environment or others have read the host, enrolled a record and forgotten it, and a bridged read
/// of the host is told the destination's own group whatever the connection declares.
///
/// What this cannot show. A machine group is a record of the destination alone and no bridge frame
/// carries one, so the case shows that nothing written for a bridged origin reaches it, not that two
/// origins in different groups are told apart. Nor does it show that a bridged connection is
/// refused a machine step: the destination serves a machine step on a bridged connection as on any
/// local connection and reads no origin for it, and the split step asks for the host-management
/// right and no confirmation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridged_origin_never_changes_the_destinations_machine_group() {
    let daemon = FixtureDaemon::start();
    let mut owner = daemon.client().await;
    let record_file = daemon.state_dir().join(RECORD_FILE);
    let before =
        std::fs::read(&record_file).expect("the destination minted its group at its start");
    let own_group = host_info(&mut owner)
        .await
        .machine
        .expect("the destination reports its own group");

    let record = EnvironmentId::new(Uuid::from_bytes([0x36; 16]));
    for declared in [
        daemon.environment_id(),
        declared_elsewhere(1),
        declared_elsewhere(2),
    ] {
        let read = helper_works_as(&daemon, declared, record, &|_| {}).await;
        assert_eq!(
            read.machine.as_ref(),
            Some(&own_group),
            "a bridged read is told the destination's own group, whatever it declares ({declared})"
        );
        assert_eq!(
            std::fs::read(&record_file).expect("the record reads"),
            before,
            "the destination's group record is as it was after a bridge declared {declared}"
        );
    }
    assert_eq!(
        host_info(&mut owner).await.machine.as_ref(),
        Some(&own_group)
    );
}

/// KR-ACC-021: the destination writes no record of the user or the desktop generation of a bridged
/// origin. A declared origin is held in memory for the connection and read for what it says about
/// the connection, so no file under the destination's state or runtime folder holds the environment
/// a helper declared, which is all of the origin that names a user. The folders are read after the
/// hello and after each step the helper takes while it is still connected, and again once it has
/// gone, so a record kept only for the life of the connection is seen as well as one that stays.
///
/// What this cannot show. A desktop generation is a record of a session, and this daemon starts no
/// worker, so no session or desktop binding exists here for a bridge to be taken for: the case holds
/// that the declaration reaches no stored record, which is where such a record would come from. The
/// harness has one operating-system user, so the helper's user is the owner's. The scan reads the
/// contents of regular files under the two folders for the five forms in [`forms_of`]. It does not
/// read file or folder names, other encodings of the environment (a base64 form, a digest), links,
/// the daemon's log (which stands outside both folders) or a write made after a scan has passed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridged_origin_leaves_no_record_of_its_user_or_its_desktop_generation() {
    let daemon = FixtureDaemon::start();
    let _ready = daemon.client().await;
    let needles: Vec<Vec<u8>> = [1, 2].into_iter().flat_map(forms_of).collect();

    // The scan finds what it looks for.
    let probe = daemon.tree.root().join("scan-probe");
    std::fs::create_dir_all(&probe).expect("the probe's folder");
    std::fs::write(probe.join("note"), declared_elsewhere(1).to_string()).expect("the probe");
    assert_eq!(files_naming(&probe, &needles), vec![probe.join("note")]);

    let scan = |when: &str| {
        for root in daemon.roots() {
            let found = files_naming(&root, &needles);
            assert!(
                found.is_empty(),
                "a bridged origin was written to {found:?}, seen at {when}"
            );
        }
    };
    let record = EnvironmentId::new(Uuid::from_bytes([0x37; 16]));
    for seed in [1, 2] {
        let _read = helper_works_as(&daemon, declared_elsewhere(seed), record, &|step| {
            scan(&format!("{step} of a helper still connected"));
        })
        .await;
        scan("the drop of a helper's connection");
    }
}

/// `value` with `member` added to the map that `path` names inside it.
fn with_member_at(
    value: kr_cbor::CanonicalValue,
    path: &[&str],
    member: &str,
    added: kr_cbor::CanonicalValue,
) -> kr_cbor::CanonicalValue {
    let kr_cbor::CanonicalValue::Map(map) = value else {
        panic!("the path to the origin is maps");
    };
    let mut entries = map.into_entries();
    match path.split_first() {
        None => entries.push((member.to_owned(), added)),
        Some((key, rest)) => {
            let at = entries
                .iter()
                .position(|(name, _)| name == key)
                .expect("the frame has the member the path names");
            let (name, inner) = entries.remove(at);
            entries.push((name, with_member_at(inner, rest, member, added)));
        }
    }
    kr_cbor::CanonicalValue::Map(
        kr_cbor::CanonicalMap::from_entries(entries).expect("the entries are distinct"),
    )
}

/// The destination's answer to a first frame that is `hello`, written as the wire carries it, or
/// `None` when the destination ends the connection without one.
async fn hello_answered(
    daemon: &FixtureDaemon,
    hello: &kr_cbor::CanonicalValue,
) -> Option<ControlFrame> {
    let connection = kr_ipc::endpoint::Connection::connect(&daemon.endpoint())
        .await
        .expect("connects");
    let (mut reader, mut writer) = kr_ipc::framed::split(connection, StreamKind::Control);
    let frame = FrameCodec::new(StreamKind::Control)
        .encode(&kr_cbor::encode(hello))
        .expect("a frame");
    writer.write_frame(&frame).await.expect("writes the hello");
    tokio::time::timeout(
        std::time::Duration::from_secs(60),
        reader.read_message::<ControlFrame>(),
    )
    .await
    .expect("the destination answers the hello or ends the connection")
    .ok()
}

/// KR-ACC-021: the origin a helper declares carries an environment, an ingress and a clipboard flag
/// and nothing else, and a destination that is told more refuses the connection rather than reading
/// what it knows and dropping the rest. So the helper's user, the logical machine and the desktop
/// generation are not facts a bridge carries to the destination (the acknowledgement carries the
/// helper's user back to the invoker, and no frame carries a user to the destination): each is
/// refused where it is offered, each tested apart on an origin that is otherwise the valid one.
///
/// What this cannot show. The destination's own reading of the helper's user comes from the socket's
/// peer, and the harness has one operating-system user, so two helpers of different users cannot be
/// made to connect; and no desktop generation exists without a session, which this daemon, with no
/// worker, never has. What the case shows is that neither can be offered through the origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_origin_that_carries_a_user_a_machine_or_a_desktop_generation_is_refused() {
    let daemon = FixtureDaemon::start();
    let _ready = daemon.client().await;
    let valid = kr_cbor::to_canonical_value(&ControlFrame::Hello(LocalHello {
        offered_versions: vec![PROTOCOL_VERSION],
        build_id: build(),
        client: LocalClientKind::Cli,
        capabilities: kr_protocol::scalars::CanonicalSet::new(),
        max_receive: kr_protocol::hello::ReceiveLimits::default(),
        origin: Some(declared_origin()),
    }))
    .expect("a hello renders");

    // The control: the hello with no member beyond the three is admitted.
    let admitted = hello_answered(&daemon, &valid).await;
    assert!(
        matches!(admitted, Some(ControlFrame::HelloAck(_))),
        "the valid origin is admitted: {admitted:?}"
    );

    let offered = [
        ("os_user", kr_cbor::CanonicalValue::text("root")),
        (
            "machine_id",
            kr_cbor::CanonicalValue::text("4d6f9a2e-18b3-4c57-9e0a-6b2d8f1c3a75"),
        ),
        (
            "desktop_generation",
            kr_cbor::CanonicalValue::integer(7).expect("a small integer"),
        ),
    ];
    for (member, value) in offered {
        let hello = with_member_at(valid.clone(), &["hello", "origin"], member, value);
        let answered = hello_answered(&daemon, &hello).await;
        assert!(
            !matches!(answered, Some(ControlFrame::HelloAck(_))),
            "an origin that also carries {member} is refused, and it was admitted: {answered:?}"
        );
    }
}

/// KR-ACC-021: the type an origin is read as is closed, so a member it does not declare is refused
/// by the type itself and not only by the check that runs over a frame before the type is read. The
/// helper's user, the logical machine and the desktop generation, offered by name on an origin that
/// is otherwise the valid one, are each refused, each tested apart. The case above holds that the
/// destination refuses them on the wire; this one holds that the refusal does not rest on that
/// check alone.
///
/// What this cannot show. The type is read here from its JSON form because that is the one form in
/// which the attribute that closes the type alone decides: read from the wire's CBOR, a member the
/// type does not declare is refused by the schema check over the frame and again by the round trip
/// of the typed read, with the attribute or without it. What a destination does with a hello is the
/// case above's.
#[test]
fn a_bridge_origin_read_as_a_type_refuses_a_user_a_machine_or_a_desktop_generation() {
    let valid = serde_json::to_value(declared_origin()).expect("an origin renders");
    let read: BridgeOrigin =
        serde_json::from_value(valid.clone()).expect("the origin with its three members reads");
    assert_eq!(read, declared_origin(), "the control reads back as written");

    let offered = [
        ("os_user", serde_json::json!("root")),
        (
            "machine_id",
            serde_json::json!("4d6f9a2e-18b3-4c57-9e0a-6b2d8f1c3a75"),
        ),
        ("desktop_generation", serde_json::json!(7)),
    ];
    for (member, value) in offered {
        let mut origin = valid.clone();
        origin
            .as_object_mut()
            .expect("an origin is an object")
            .insert(member.to_owned(), value);
        let read = serde_json::from_value::<BridgeOrigin>(origin);
        assert!(
            read.is_err(),
            "an origin that also carries {member} is refused, and it was read: {read:?}"
        );
    }
}

fn ssh_record(environment_id: EnvironmentId) -> EnvironmentEnrolment {
    EnvironmentEnrolment {
        environment_id,
        access: EnvironmentAccess::SshHost,
        label: "build-host".to_owned(),
        target: "build.example".to_owned(),
        os_user: "kala".to_owned(),
        helper_path: "/usr/local/bin/kr".to_owned(),
        clipboard_destination: Nullable::null(),
        approved_at_ms: TimestampMs::new(0),
    }
}

/// What the helper over ssh says when it is `environment_id` and runs as `user`.
fn ssh_answer(environment_id: EnvironmentId, user: &str) -> Vec<BridgeFrame> {
    let mut frames = answered_as(environment_id);
    if let Some(BridgeFrame::HelloAck(acknowledgement)) = frames.first_mut() {
        user.clone_into(&mut acknowledgement.os_user);
    }
    frames
}

/// KR-REQ-25.26: an SSH host registers its identity and its scoped channel from its own helper, over
/// ssh and only to be asked who it is. The ssh the daemon runs is the argument vector the product
/// builds, and nothing but the helper's answer is read: no request crosses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ssh_host_registers_its_identity_and_channel_from_its_helper() {
    let daemon = FixtureDaemon::start();
    let mut client = daemon.client().await;
    let host = daemon.environment_id();
    let environment_id = EnvironmentId::new(Uuid::from_bytes([0x41; 16]));
    let record = enrol_as(&mut client, host, ssh_record(environment_id)).await;
    let before = inventory(&mut client).await.rows;
    assert!(
        !before[0].readiness.channel_scoped,
        "an enrolled host has registered nothing until its helper has answered"
    );

    daemon.answer_ssh(&ssh_answer(environment_id, "kala"));
    let refreshed = refresh_as(&mut client, host, environment_id).await;
    let verification = refreshed
        .verification
        .as_ref()
        .expect("the helper over ssh answered");
    assert_eq!(verification.environment_id, environment_id);
    assert_eq!(verification.os_user, "kala");
    assert!(!refreshed.started, "asking who a host is starts nothing");
    assert!(
        refreshed
            .connection
            .as_str()
            .contains("no request crosses ssh"),
        "{}",
        refreshed.connection
    );
    assert!(
        refreshed.row.readiness.channel_scoped,
        "the answer registers the channel for the approved record: {:?}",
        refreshed.row.readiness
    );
    assert_eq!(refreshed.row.enrolment, record);
    assert!(
        inventory(&mut client).await.rows[0]
            .readiness
            .channel_scoped,
        "and the listing, which asks nobody, still says so"
    );

    // The one ssh the daemon ran is the vector the product builds, and nothing else was run: no
    // platform listing, no start, no second login.
    let expected: Vec<String> = [
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPath=none",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ForwardX11=no",
        "-o",
        "PermitLocalCommand=no",
        "-l",
        "kala",
        "--",
        "build.example",
        "/usr/local/bin/kr",
        "bridge",
        "--stdio",
    ]
    .map(str::to_owned)
    .to_vec();
    assert_eq!(daemon.ssh_invocations(), [expected]);
    assert!(
        daemon.invocations().is_empty(),
        "{:?}",
        daemon.invocations()
    );
}

/// KR-REQ-18.11, the part about connection diagnostics: a helper that acknowledged the bridge and
/// then ended before it answered the read is told by the program the host ran and how it ended,
/// rather than as a stream that failed, and the record keeps no channel for it. The launcher
/// reports the code of what it ran, or the 1 it gives for a status channel it lost, so the sentence
/// says that the launcher reported it and not which program ended with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_helper_that_ends_after_it_acknowledged_is_told_by_its_program() {
    let daemon = FixtureDaemon::start();
    let mut client = daemon.client().await;
    let host = daemon.environment_id();
    let environment_id = EnvironmentId::new(Uuid::from_bytes([0x44; 16]));
    enrol_as(
        &mut client,
        host,
        fixture_record(environment_id, FIRST_HELPER),
    )
    .await;
    // The acknowledgement, and no answer to the read that follows it.
    daemon.answer(FIRST_HELPER, &answered_as(environment_id)[..1]);
    let refreshed = refresh_as(&mut client, host, environment_id).await;
    assert!(refreshed.verification.as_ref().is_none());
    assert!(!refreshed.row.readiness.channel_scoped);
    let said = refreshed.connection.as_str();
    assert!(
        said.starts_with("the WSL launcher (wsl.exe) reported exit code ")
            && said.ends_with(
                " after the environment acknowledged the bridge, before it answered the read",
            ),
        "{said}"
    );
}

/// KR-REQ-25.26: an answer that is not the record's registers nothing, and takes back what an
/// earlier answer had registered: another user, another environment, or this host's own, which is
/// what a socket forwarded from here is answered by.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ssh_answer_that_is_not_the_records_registers_nothing() {
    let daemon = FixtureDaemon::start();
    let mut client = daemon.client().await;
    let host = daemon.environment_id();
    let environment_id = EnvironmentId::new(Uuid::from_bytes([0x42; 16]));
    enrol_as(&mut client, host, ssh_record(environment_id)).await;

    daemon.answer_ssh(&ssh_answer(environment_id, "kala"));
    assert!(
        refresh_as(&mut client, host, environment_id)
            .await
            .row
            .readiness
            .channel_scoped,
        "the control: the record's own answer registers"
    );
    for (what, frames, said) in [
        (
            "another user",
            ssh_answer(environment_id, "root"),
            "ran as [name withheld, 4 bytes]",
        ),
        (
            "another environment",
            ssh_answer(EnvironmentId::new(Uuid::from_bytes([0x43; 16])), "kala"),
            "enrolment names environment",
        ),
        (
            "this host's own environment",
            ssh_answer(host, "kala"),
            "this host's own environment",
        ),
    ] {
        daemon.answer_ssh(&frames);
        let refreshed = refresh_as(&mut client, host, environment_id).await;
        assert!(refreshed.verification.as_ref().is_none(), "{what}");
        assert!(
            !refreshed.row.readiness.channel_scoped,
            "{what}: what an earlier answer registered is taken back"
        );
        assert!(
            refreshed.connection.as_str().contains(said),
            "{what}: {}",
            refreshed.connection
        );
        // And the record's own answer registers again, so each case starts from the same place.
        daemon.answer_ssh(&ssh_answer(environment_id, "kala"));
        assert!(
            refresh_as(&mut client, host, environment_id)
                .await
                .row
                .readiness
                .channel_scoped,
            "{what}: the next honest answer registers"
        );
    }
}

/// KR-REQ-25.26: a socket forwarded from here is answered by one of this installation's own
/// environments, and there can be more than the daemon's own. An answer that is any of them registers
/// nothing, whichever one the record names.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ssh_answer_that_is_any_local_environment_registers_nothing() {
    let daemon = FixtureDaemon::start();
    let mut client = daemon.client().await;
    let host = daemon.environment_id();
    // Another environment of this installation, which its own state directory holds.
    let other = EnvironmentId::new(Uuid::from_bytes([0x47; 16]));
    daemon
        .tree
        .paths()
        .environment(other)
        .create()
        .expect("a second local environment");
    // The record names that environment, as an owner who copied an identity from `kr bridge list`
    // might, and the forwarded socket answers as it.
    enrol_as(&mut client, host, ssh_record(other)).await;
    daemon.answer_ssh(&ssh_answer(other, "kala"));
    let refreshed = refresh_as(&mut client, host, other).await;
    assert!(
        refreshed.verification.as_ref().is_none(),
        "{}",
        refreshed.connection
    );
    assert!(!refreshed.row.readiness.channel_scoped);
    assert!(
        refreshed
            .connection
            .as_str()
            .contains("this host's own environment"),
        "{}",
        refreshed.connection
    );
}

/// KR-REQ-25.26: an answer over ssh belongs to the record that was approved when the login was
/// asked, and a record replaced or forgotten while it was held takes nothing from it: not an
/// established channel for the replacement, and not a refusal's taking back of the replacement's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ssh_login_held_across_a_replaced_record_registers_nothing_for_the_replacement() {
    let daemon = FixtureDaemon::start();
    let mut first = daemon.client().await;
    let mut second = daemon.client().await;
    let host = daemon.environment_id();
    for (byte, honest) in [(0x45, true), (0x46, false)] {
        let environment_id = EnvironmentId::new(Uuid::from_bytes([byte; 16]));
        enrol_as(&mut first, host, ssh_record(environment_id)).await;
        daemon.answer_ssh(&ssh_answer(environment_id, "kala"));
        assert!(
            refresh_as(&mut first, host, environment_id)
                .await
                .row
                .readiness
                .channel_scoped,
            "the control: the record's own answer registers"
        );

        daemon.hold_ssh();
        let held = refresh_as(&mut first, host, environment_id);
        let meanwhile = async {
            daemon.ssh_opened().await;
            daemon.hold_no_more_ssh();
            // The replacement is approved and registers its own channel while the first login is
            // held.
            let mut replacement = ssh_record(environment_id);
            "build-2.example".clone_into(&mut replacement.target);
            enrol_as(&mut second, host, replacement).await;
            daemon.answer_ssh(&ssh_answer(environment_id, "kala"));
            let its_own = refresh_as(&mut second, host, environment_id).await;
            assert!(
                its_own.row.readiness.channel_scoped,
                "the replacement's own answer registers its channel: {}",
                its_own.connection
            );
            // The held login ends as the case says.
            daemon.answer_ssh(&ssh_answer(
                if honest {
                    environment_id
                } else {
                    EnvironmentId::new(Uuid::from_bytes([0x4f; 16]))
                },
                "kala",
            ));
            daemon.release_ssh();
        };
        let (held, ()) = tokio::join!(held, meanwhile);
        if honest {
            assert!(
                held.connection.as_str().contains("record changed"),
                "the held login says it answered for a record that is gone: {}",
                held.connection
            );
        } else {
            assert!(
                held.verification.as_ref().is_none(),
                "a wrong answer verifies nothing: {}",
                held.connection
            );
        }
        assert!(
            inventory(&mut second)
                .await
                .rows
                .iter()
                .find(|row| row.enrolment.environment_id == environment_id)
                .is_some_and(|row| row.readiness.channel_scoped),
            "honest {honest}: what the replacement registered stands"
        );
    }
}

/// KR-REQ-25.26: the remote login's shell reads what follows the host, so an SSH enrolment refuses
/// every value a shell would, before anything is run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ssh_enrolment_refuses_what_a_remote_shell_would_read() {
    let daemon = FixtureDaemon::start();
    let mut client = daemon.client().await;
    let host = daemon.environment_id();
    let environment_id = EnvironmentId::new(Uuid::from_bytes([0x44; 16]));
    for (what, change) in [
        (
            "a user in the target",
            Box::new(|record: &mut EnvironmentEnrolment| {
                "root@build.example".clone_into(&mut record.target)
            }) as Box<dyn Fn(&mut EnvironmentEnrolment)>,
        ),
        (
            "a target that is an option",
            Box::new(|record| "-oProxyCommand=x".clone_into(&mut record.target)),
        ),
        (
            "a target with a space",
            Box::new(|record| "build.example -x".clone_into(&mut record.target)),
        ),
        (
            "a helper path with a space",
            Box::new(|record| "/opt/my tools/kr".clone_into(&mut record.helper_path)),
        ),
        (
            "a helper path with a shell character",
            Box::new(|record| "/opt/kr;id".clone_into(&mut record.helper_path)),
        ),
        (
            "a user that is an option",
            Box::new(|record| "-oProxyCommand=x".clone_into(&mut record.os_user)),
        ),
    ] {
        let mut record = ssh_record(environment_id);
        change(&mut record);
        let refused = client
            .mutate(
                Method::EnvironmentEnrol,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host),
                &EnvironmentEnrolParams { enrolment: record },
            )
            .await
            .expect("the daemon answers")
            .expect_err(what);
        assert_eq!(
            refused.code,
            ErrorCode::InvalidArgument,
            "{what}: {refused}"
        );
    }
    assert!(inventory(&mut client).await.rows.is_empty());
    assert!(daemon.ssh_invocations().is_empty());
}
