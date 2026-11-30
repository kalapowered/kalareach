//! A phone lists the pictures a paired host holds for a session: from the command to the
//! thumbnail, after a real upload, a draft the picture is bound to and a prompt that sent it.
//!
//! The host is kr-controller's in-process daemon with a real session worker behind it, whose agent
//! records what it is sent. The phone is this crate's backend on the mock runtime, paired with the
//! host, and every call below is made the way the page makes it, through the invoke path.

#![cfg(unix)]

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;

use std::sync::Arc;
use std::time::Duration;

use kr_protocol::agent::{AgentMutationTarget, AgentPromptParams};
use kr_protocol::ids::{AgentBindingRevision, ApplicationInstanceId, DraftId, SessionId};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Nullable, TimestampMs};
use net_support::proposal;
use net_support::worker::{Adopted, Upstream};
use serde_json::{Value, json};
use support::{WATCHDOG, hostless_phone, pair_under, unpaired_phone};

/// A pairing grant over every session whose history reaches back to the start, that holds the
/// rights a phone needs to send a picture and to read the list of what a session was sent.
fn pairing() -> kr_protocol::pairing::ProposedGrant {
    let mut grant = proposal(&[
        ActionRight::SessionView,
        ActionRight::FilesRead,
        ActionRight::FilesUpload,
        ActionRight::AgentPrompt,
    ]);
    grant.history.lower_bound_ms = Nullable::some(TimestampMs::new(0));
    grant
}

/// A small PNG: eight pixels by eight, which the host decodes and makes a thumbnail of.
const PICTURE: [u8; 229] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x08, 0x08, 0x06, 0x00, 0x00, 0x00, 0xc4, 0x0f, 0xbe,
    0x8b, 0x00, 0x00, 0x00, 0xac, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x0d, 0xcf, 0x51, 0x0d, 0x44,
    0x31, 0x08, 0x44, 0xd1, 0xe7, 0x60, 0x1d, 0xd4, 0x01, 0x0e, 0xea, 0x00, 0x07, 0x38, 0xc0, 0x01,
    0x0e, 0x70, 0x80, 0x03, 0x1c, 0xd4, 0x41, 0x1d, 0xd4, 0x41, 0x95, 0xdc, 0xed, 0x0f, 0x99, 0x49,
    0x4e, 0x32, 0xe1, 0xfb, 0xf8, 0x18, 0xfc, 0x98, 0xef, 0x1a, 0x42, 0xbc, 0x54, 0x28, 0xeb, 0xb5,
    0x83, 0xf3, 0x7d, 0xf7, 0xc7, 0xb8, 0x83, 0x79, 0x05, 0xbb, 0x93, 0xb8, 0x4a, 0x5d, 0x63, 0x5d,
    0xe7, 0xdc, 0x78, 0x60, 0x0f, 0xc6, 0x16, 0xe6, 0x9e, 0xd8, 0x56, 0x62, 0x1b, 0xb5, 0x9d, 0xb5,
    0x83, 0xb3, 0xf3, 0x81, 0x16, 0x46, 0x4f, 0x66, 0x2b, 0xd6, 0x46, 0xb4, 0x53, 0x1d, 0xac, 0x4e,
    0x4e, 0xd7, 0x03, 0xf9, 0xd6, 0x53, 0x99, 0x69, 0x58, 0x3a, 0x91, 0x41, 0x65, 0xb2, 0xb2, 0x38,
    0xd9, 0x0f, 0xb8, 0x32, 0xdc, 0x98, 0xee, 0x98, 0x07, 0xe1, 0x49, 0x79, 0xb1, 0xbc, 0x39, 0xbe,
    0x1e, 0x50, 0x63, 0xa8, 0x33, 0x35, 0x30, 0x4d, 0x42, 0x8b, 0xd2, 0x66, 0xe9, 0xe2, 0xe8, 0x7e,
    0x40, 0x9c, 0x21, 0xef, 0x39, 0x49, 0x4c, 0x8a, 0x90, 0xa6, 0x64, 0xb1, 0x64, 0x73, 0xe4, 0xf0,
    0x07, 0xb7, 0x88, 0x99, 0xc1, 0xdf, 0x2d, 0xcd, 0xf0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

/// Waits until the phone's main connection is up.
async fn connected(phone: &support::Phone) {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let state = phone
                .companion
                .call("connection_state", json!({}))
                .expect("the connection's state");
            if state["connected"] == true {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the connection comes up");
}

/// What a case works with: a host with one session whose agent records its prompts, a phone paired
/// with the host, and the screen the phone has open on the session.
struct Scene {
    adopted: Adopted,
    phone: support::Phone,
    session: SessionId,
    instance: ApplicationInstanceId,
    upstream: Arc<Upstream>,
}

async fn scene() -> Scene {
    let adopted = Adopted::start(1).await;
    let worker = &adopted.workers[0];
    let upstream = Arc::new(Upstream::default());
    let instance = worker.register_agent(Arc::clone(&upstream));
    let session = worker.session_id;
    let phone = unpaired_phone(&adopted.host);
    pair_under(&phone, &adopted.host, &adopted.owner, pairing()).await;
    connected(&phone).await;
    phone
        .companion
        .call(
            "session_open",
            json!({ "sessionId": session.to_string(), "grantId": null, "opening": "screen" }),
        )
        .expect("the session opens");
    Scene {
        adopted,
        phone,
        session,
        instance,
        upstream,
    }
}

impl Scene {
    /// Sends the picture as the page does, with a name that says what it is, and answers its handle.
    fn handed(&self) -> Value {
        self.phone
            .companion
            .call_bytes(
                "attachment_upload_bytes",
                PICTURE.to_vec(),
                &[("kr-file-name", "picture.png")],
            )
            .expect("the picture reaches a handle")
    }

    /// Binds the published `handle` to the draft kept for the session, and answers the draft's id.
    fn bind(&self, handle: &Value) -> DraftId {
        let contribution = serde_json::to_value(kr_protocol::transfer::AttachmentContribution {
            operation_id: "attach".to_owned(),
            accepted_media_types: vec!["image/png".to_owned()],
            max_byte_len: kr_protocol::scalars::U64::new(1 << 20),
            max_count: kr_protocol::scalars::U64::new(4),
            insertion_method: kr_protocol::transfer::InsertionMethod::ManualTerminalWorkflow,
            external_destination: Nullable::null(),
            model_media_capability: false,
        })
        .expect("encodes");
        let bound = self
            .phone
            .companion
            .call(
                "draft_add_attachment",
                json!({
                    "subject": { "sessionId": self.session.to_string(), "sessionEpoch": "1" },
                    "params": {
                        "session_id": self.session.to_string(),
                        "text": "have a look at this",
                        "transfer_id": handle["transfer_id"],
                        "contribution": contribution,
                    },
                }),
            )
            .expect("the picture is bound to the draft");
        serde_json::from_value(bound["value"]["draftId"].clone()).expect("a draft id")
    }

    /// Sends the prompt that names `draft_id`, on the screen's opening, as the page does.
    fn prompted(&self, draft_id: DraftId) {
        let params = serde_json::to_value(AgentPromptParams {
            target: AgentMutationTarget {
                subject: kr_worker::broker::subject(self.session, self.instance),
                binding_revision: AgentBindingRevision::new(1),
            },
            draft_id: Nullable::some(draft_id),
            text: Nullable::null(),
        })
        .expect("encodes");
        self.phone
            .companion
            .call(
                "agent_prompt_submit",
                json!({ "params": params, "opening": "screen" }),
            )
            .expect("the prompt is applied");
    }

    /// The first page of the session's list, as the page asks for it on the screen's opening.
    fn listed(&self) -> Result<Value, Value> {
        self.phone.companion.call(
            "session_images",
            json!({
                "params": { "session_id": self.session.to_string(), "after": null },
                "opening": "screen",
            }),
        )
    }

    async fn stop(self) {
        self.adopted.stop().await;
    }
}

/// KR-REQ-13.22: a phone lists the pictures a session was sent, over a paired host that holds them:
/// a picture that was uploaded and bound to a draft is not in the list until a prompt sends it, and
/// then it is, with the thumbnail the host made when it published the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_22_a_picture_sent_in_a_prompt_is_listed_with_the_thumbnail_the_host_made() {
    let scene = scene().await;

    let none = scene
        .listed()
        .expect("a session with no pictures is listed");
    assert_eq!(none["state"], "served", "{none}");
    assert_eq!(none["list"]["images"], json!([]), "{none}");

    let handle = scene.handed();
    assert!(
        handle["preview"]["thumbnail"].is_string() || handle["preview"]["thumbnail"].is_array(),
        "the host made a thumbnail of the picture: {handle}"
    );
    let draft_id = scene.bind(&handle);
    let held_back = scene.listed().expect("the list is read");
    assert_eq!(
        held_back["list"]["images"],
        json!([]),
        "a picture no prompt has sent is not in the list: {held_back}"
    );

    scene.prompted(draft_id);
    assert_eq!(
        scene.upstream.prompts().len(),
        1,
        "the agent has the prompt"
    );
    let listed = scene.listed().expect("the list is read");
    assert_eq!(listed["state"], "served", "{listed}");
    let images = listed["list"]["images"].as_array().expect("a list");
    assert_eq!(images.len(), 1, "{listed}");
    assert_eq!(
        images[0]["handle"]["transfer_id"], handle["transfer_id"],
        "the picture that was sent"
    );
    assert_eq!(
        images[0]["handle"]["preview"]["thumbnail"], handle["preview"]["thumbnail"],
        "the thumbnail's bytes are the ones the host made"
    );
    assert!(
        images[0]["sent_at_ms"].is_string() || images[0]["sent_at_ms"].is_number(),
        "the moment the first prompt carried it: {listed}"
    );
    assert!(
        listed["list"]["next"].is_null(),
        "one page holds it: {listed}"
    );
    scene.stop().await;
}

/// KR-REQ-13.22: a device that is not paired with a host reads no list: the command is refused in
/// words before any host is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_22_a_phone_with_no_paired_host_is_refused_in_words() {
    let phone = hostless_phone();
    let refused = phone
        .companion
        .call(
            "session_images",
            json!({
                "params": {
                    "session_id": SessionId::new(kr_ipc::new_uuid()).to_string(),
                    "after": null,
                },
                "opening": null,
            }),
        )
        .expect_err("no host is paired");
    assert_eq!(refused["code"], "INVALID_ARGUMENT", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .is_some_and(|words| words.contains("paired")),
        "the refusal says a paired host is needed: {refused}"
    );
}
