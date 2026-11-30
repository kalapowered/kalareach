//! A paired device's binding of a file for a typed submission, over a real paired connection.
//!
//! An installed integration declares what its upstream accepts of a prompt's files, and a device
//! that asks for a path the declaration names is admitted as the person at this machine is: the
//! daemon decides it once, for both doors. The environment is given its package before the daemon
//! starts; every other answer is the daemon's own. The package is published for Linux and macOS,
//! so the suite runs on Unix hosts.

#![cfg(unix)]

#[allow(dead_code)]
mod declared_package;
mod net_support;

use kr_crypto::keys::DeviceKeys;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::ActionId;
use kr_protocol::method::Method;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Bytes, Digest256, Nullable, U64};
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AgentDraftAddAttachmentResult, AttachmentContribution,
    ChunkDescriptor, DraftCreateParams, DraftCreateResult, InsertionMethod, InsertionState,
    UploadBeginParams, UploadChunkParams, UploadFinishParams,
};
use net_support::{Device, Host, RawDevice, an_open_session, on_the_session};

/// A finished upload of `name`'s bytes that `actor` owns, bound to `session`.
fn published_for(
    host: &Host,
    actor: &kr_protocol::ids::ActorId,
    name: &str,
    session: kr_protocol::ids::SessionId,
) -> kr_protocol::transfer::AttachmentHandle {
    let service = host.controller().transfer().service();
    let bytes = name.as_bytes().to_vec();
    let digest = Digest256::from_bytes(kr_cbor::sha256(&bytes));
    let begun = service
        .upload_begin(
            actor,
            &UploadBeginParams {
                environment_id: host.environment_id,
                session_id: Nullable::some(session),
                device_id: Nullable::null(),
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest,
                declared_media_type: "application/octet-stream".to_owned(),
                original_file_name: name.to_owned(),
            },
            None,
            None,
        )
        .expect("reserves the upload");
    service
        .upload_chunk(
            actor,
            &UploadChunkParams {
                transfer_id: begun.transfer_id,
                chunk: ChunkDescriptor {
                    index: U64::new(0),
                    byte_len: U64::new(bytes.len() as u64),
                    digest,
                },
                bytes: Bytes::new(bytes.clone()),
            },
            None,
        )
        .expect("takes the chunk");
    service
        .upload_finish(
            actor,
            &UploadFinishParams {
                transfer_id: begun.transfer_id,
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest,
            },
            None,
        )
        .expect("publishes the attachment")
        .handle
}

/// KR-REQ-12.29, KR-REQ-23.41: a paired device binds a file of its own to a draft of its own for a
/// typed submission when an installed integration declares the contribution, and is refused as for
/// an undeclared path when its contribution differs from the declaration or names the path the
/// integration did not declare. Nothing is bound by a refusal: the draft is at the revision the
/// refusals were asked at when the declared contribution binds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_binds_a_declared_contribution_and_is_refused_an_undeclared_one() {
    let temp = kr_ipc::testing::TempHost::create();
    let _installed = declared_package::install(
        &temp,
        &kr_worker::broker::connectors::fixture::Shape::codex_backend_attaching(),
    )
    .await;
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = Host::start_on_environment(&owner, temp).await;
    let (session_id, _) = an_open_session(&host);
    let device = Device::create().await;
    let record = net_support::pair_with(
        &host,
        &device,
        &owner,
        net_support::proposal(ActionRight::ALL),
    )
    .await;
    let raw = RawDevice::connect(&host, &device, &record).await;
    raw.claim();
    let target = on_the_session(&host, session_id);
    let made: DraftCreateResult = raw
        .mutate(
            Method::DraftCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &DraftCreateParams {
                environment_id: host.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(session_id),
                application_instance_id: Nullable::null(),
                text: "a device's draft".to_owned(),
            },
        )
        .await
        .expect("the device makes a draft")
        .to_typed()
        .expect("a result of the declared shape");
    let draft = made.draft;
    let handle = published_for(&host, &record.principal(), "own.bin", session_id);
    let declared = AttachmentContribution {
        operation_id: "prompt_submit".to_owned(),
        accepted_media_types: vec![handle.declared_media_type.clone()],
        max_byte_len: U64::new(1024),
        max_count: U64::new(2),
        insertion_method: InsertionMethod::TypedSubmission,
        external_destination: Nullable::null(),
        model_media_capability: false,
    };
    let mut larger = declared.clone();
    larger.max_byte_len = U64::new(2048);
    let composer = AttachmentContribution {
        insertion_method: InsertionMethod::VerifiedComposerInsertion,
        ..declared.clone()
    };

    let mut answers = Vec::new();
    for (label, contribution) in [
        ("a larger file", larger),
        ("a composer insertion", composer),
        ("the declaration", declared),
    ] {
        let answer = raw
            .mutate(
                Method::AgentDraftAddAttachment,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &AgentDraftAddAttachmentParams {
                    draft_id: draft.draft_id,
                    expected_revision: draft.revision,
                    transfer_id: handle.transfer_id,
                    contribution,
                },
            )
            .await;
        answers.push((
            label,
            answer
                .map(|value| {
                    let bound: AgentDraftAddAttachmentResult =
                        value.to_typed().expect("a result of the declared shape");
                    (bound.attachment.insertion_method, bound.attachment.state)
                })
                .map_err(|error| error.code),
        ));
    }

    assert_eq!(
        answers,
        vec![
            ("a larger file", Err(ErrorCode::UnsupportedCapability)),
            (
                "a composer insertion",
                Err(ErrorCode::UnsupportedCapability)
            ),
            (
                "the declaration",
                Ok((InsertionMethod::TypedSubmission, InsertionState::Recorded))
            ),
        ]
    );
    raw.close();
    host.stop().await;
}
