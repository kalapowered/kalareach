//! `session.images` as a paired device is served it.
//!
//! The list is made from the transfer service's record of the prompts a session carried, for a
//! device whose decision over that session holds `session.view` and `files.read` and whose grant's
//! history reaches attachments. Each case plays the session's real registry entry and the transfer
//! service's own stores on a wall clock the case moves by hand, so a moment is exact.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Request, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::grant::{Grant, GrantExpiry, SessionSelector};
use kr_protocol::ids::{
    ActorId, AgentBindingRevision, ApplicationInstanceId, RequestId, SessionId, TransferId,
};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Bytes, Digest256, Nullable, TimestampMs, U64};
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AttachmentContribution, ChunkDescriptor, DraftCreateParams,
    InsertionMethod, MAX_TRANSFER_RESULT_BYTES, SessionImagesCursor, SessionImagesParams,
    SessionImagesResult, UploadBeginParams, UploadChunkParams, UploadFinishParams,
    UploadStatusParams,
};
use kr_worker::privacy::PrivacyGeneration;

use super::a_share_that_names_a_current_decision::holding_grant;
use super::decision::Answered;
use super::write_boundary::Recording;
use crate::grants::GrantRecord;
use crate::privacy::Published;
use crate::service::a_close_a_worker_never_answers::{self as fake, Silent};
use crate::service::a_read_that_meets_a_worker_on_its_way_out::closure_of;

/// The two rights the list asks for.
const BOTH: [ActionRight; 2] = [ActionRight::SessionView, ActionRight::FilesRead];

/// A daemon whose wall clock the case moves, with a session held open in its registry.
struct Fixture {
    world: Silent,
    wall: Arc<AtomicU64>,
    /// The wall clock when the daemon had started: a moment of a case is an offset from it.
    base: u64,
    /// Who uploads and prompts: a principal that is no device's.
    uploader: ActorId,
}

async fn fixture() -> Fixture {
    let (_continuous, wall, clocks) = crate::service::net::tests::manual_clocks();
    let world = fake::silent_world_open_on(clocks).await;
    let base = wall.load(Ordering::SeqCst);
    Fixture {
        world,
        wall,
        base,
        uploader: ActorId::new("local:test").expect("a principal"),
    }
}

impl Fixture {
    /// Sets the wall clock to the moment `offset` after the start, and returns that moment.
    fn at(&self, offset: u64) -> u64 {
        self.wall.store(self.base + offset, Ordering::SeqCst);
        self.base + offset
    }

    fn session(&self) -> SessionId {
        self.world.session_id
    }

    fn application() -> ApplicationInstanceId {
        ApplicationInstanceId::new(kr_protocol::scalars::Uuid::from_bytes([10; 16]))
    }

    /// A picture no earlier call returned, as bytes.
    fn a_picture() -> Vec<u8> {
        static NEXT: AtomicU32 = AtomicU32::new(2);
        let width = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut image = image::RgbaImage::new(width, 2);
        for (index, pixel) in image.pixels_mut().enumerate() {
            let shade = u8::try_from(index % 251).unwrap_or(0);
            *pixel = image::Rgba([shade, 255 - shade, shade / 2, 255]);
        }
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encodes a PNG");
        out.into_inner()
    }

    /// Publishes a new picture as the uploader, and returns its transfer.
    fn published(&self) -> TransferId {
        let bytes = Self::a_picture();
        let length = U64::new(bytes.len() as u64);
        let digest = Digest256::from_bytes(kr_cbor::sha256(&bytes));
        let service = self.world.controller.transfer().service();
        let begun = service
            .upload_begin(
                &self.uploader,
                &UploadBeginParams {
                    environment_id: self.world.environment_id,
                    session_id: Nullable::null(),
                    device_id: Nullable::null(),
                    declared_byte_len: length,
                    declared_digest: digest,
                    declared_media_type: "image/png".to_owned(),
                    original_file_name: "picture.png".to_owned(),
                },
                None,
                None,
            )
            .expect("reserves the upload");
        service
            .upload_chunk(
                &self.uploader,
                &UploadChunkParams {
                    transfer_id: begun.transfer_id,
                    chunk: ChunkDescriptor {
                        index: U64::new(0),
                        byte_len: length,
                        digest,
                    },
                    bytes: Bytes::new(bytes),
                },
                None,
            )
            .expect("takes the chunk");
        service
            .upload_finish(
                &self.uploader,
                &UploadFinishParams {
                    transfer_id: begun.transfer_id,
                    declared_byte_len: length,
                    declared_digest: digest,
                },
                None,
            )
            .expect("publishes the picture")
            .handle
            .transfer_id
    }

    /// Publishes a new picture, binds it to a new draft of `session_id` and records a prompt of
    /// that draft at the wall clock as it stands, under the privacy generation now in force.
    fn sent_to(&self, session_id: SessionId) -> TransferId {
        let transfer_id = self.published();
        let service = self.world.controller.transfer().service();
        let draft = service
            .draft_create(
                &self.uploader,
                &DraftCreateParams {
                    environment_id: self.world.environment_id,
                    device_id: Nullable::null(),
                    session_id: Nullable::some(session_id),
                    application_instance_id: Nullable::some(Self::application()),
                    text: "have a look at this".to_owned(),
                },
                Some(AgentBindingRevision::new(1)),
                None,
                None,
            )
            .expect("creates the draft")
            .draft;
        let draft = service
            .draft_add_attachment(
                &self.uploader,
                &AgentDraftAddAttachmentParams {
                    draft_id: draft.draft_id,
                    expected_revision: draft.revision,
                    transfer_id,
                    contribution: AttachmentContribution {
                        operation_id: "attach".to_owned(),
                        accepted_media_types: vec!["image/png".to_owned()],
                        max_byte_len: U64::new(1024 * 1024),
                        max_count: U64::new(64),
                        insertion_method: InsertionMethod::TypedSubmission,
                        external_destination: Nullable::null(),
                        model_media_capability: false,
                    },
                },
                None,
                None,
            )
            .expect("binds the picture")
            .draft;
        let generation = self.world.controller.privacy.state().now().generation.get();
        service
            .record_prompt(
                &self.uploader,
                draft.draft_id,
                draft.revision,
                session_id,
                Self::application(),
                AgentBindingRevision::new(1),
                generation,
                &kr_transfer::service::Admission::none(),
            )
            .expect("records the prompt");
        transfer_id
    }

    /// A picture sent to the case's session.
    fn sent(&self) -> TransferId {
        self.sent_to(self.session())
    }

    /// Moves privacy mode to `generation`, as a change of it does once it is recorded.
    fn move_privacy_to(&self, generation: u64, private: bool) {
        self.world.controller.privacy.state().set(Published {
            generation: PrivacyGeneration::new(generation),
            private,
            ..Published::default()
        });
    }

    /// Moves privacy mode to `generation` as above, with the moment the state took effect.
    fn move_privacy_since(&self, generation: u64, private: bool, since_ms: u64) {
        self.world.controller.privacy.state().set(Published {
            generation: PrivacyGeneration::new(generation),
            private,
            since_ms,
            ..Published::default()
        });
    }

    /// A pairing grant that sees every session, holds `rights` and reaches back to `bound`.
    fn grant(&self, rights: &[ActionRight], bound: Option<u64>) -> Grant {
        let (mut grant, _) = crate::service::net::tests::granted(
            GrantExpiry::Never,
            self.world.controller.policy().authority_revision(),
        );
        grant.actions = rights.iter().copied().collect();
        grant.history.lower_bound_ms = Nullable(bound.map(TimestampMs::new));
        grant
    }

    /// A device paired under `grant`, as a connection that writes nowhere.
    fn connection(&self, byte: u8, grant: Grant) -> super::RemoteConnection {
        let device = holding_grant(&self.world.controller, byte, grant);
        super::RemoteConnection::for_test(&self.world.controller, device)
    }

    /// A device paired under `grant`, as a connection whose writes `recording` keeps.
    fn recorded(
        &self,
        byte: u8,
        grant: Grant,
        recording: &Arc<Recording>,
    ) -> super::RemoteConnection {
        let device = holding_grant(&self.world.controller, byte, grant);
        super::RemoteConnection::for_test_writing_to(
            &self.world.controller,
            device,
            Box::new(Arc::clone(recording)),
        )
    }

    /// A device whose pairing grant admits no session and reaches back to `pairing_bound`, and
    /// which holds a share of the case's session that holds `rights` and reaches back to `bound`.
    fn sharing(
        &self,
        byte: u8,
        rights: &[ActionRight],
        pairing_bound: Option<u64>,
        bound: u64,
    ) -> super::RemoteConnection {
        let mut pairing = self.grant(&[ActionRight::SessionView], pairing_bound);
        pairing.session_selector = SessionSelector::None;
        let device = holding_grant(&self.world.controller, byte, pairing);
        let (mut share, _) = crate::service::net::tests::granted(
            GrantExpiry::Never,
            self.world.controller.policy().authority_revision(),
        );
        share.issuer_device_id = self.world.controller.sharing().host_device_id();
        share.recipient_device_id = device.device_id;
        share.session_selector = SessionSelector::These {
            session_ids: [self.session()].into_iter().collect(),
        };
        share.actions = rights.iter().copied().collect();
        share.history.lower_bound_ms = Nullable::some(TimestampMs::new(bound));
        self.world
            .controller
            .sharing()
            .grants()
            .issue(
                &GrantRecord {
                    grant: share,
                    session_id: Some(self.session()),
                    issued_at_ms: 1,
                    activated_at_ms: Some(2),
                    revoked_at_ms: None,
                    revoked_by_parent: None,
                },
                || Ok(()),
            )
            .expect("the share is written");
        super::RemoteConnection::for_test(&self.world.controller, device)
    }
}

fn request_for(session_id: SessionId, after: Option<SessionImagesCursor>) -> Request {
    Request {
        request_id: RequestId::new(1),
        method: Method::SessionImages.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(&SessionImagesParams {
            session_id,
            after: Nullable(after),
        })
        .expect("encodes"),
    }
}

/// The page an answer carries, or the refusal.
fn page_of(answer: &ControlFrame) -> Result<SessionImagesResult, ProtocolError> {
    let ControlFrame::Response(Response { outcome, .. }) = answer else {
        panic!("a response was expected: {answer:?}");
    };
    match outcome {
        Outcome::Ok(value) => Ok(value.to_typed().expect("a page")),
        Outcome::Error(error) => Err(error.clone()),
    }
}

/// One whole page of `session_id`'s list for `connection`.
async fn list(
    connection: &super::RemoteConnection,
    session_id: SessionId,
) -> Result<SessionImagesResult, ProtocolError> {
    page_of(&connection.read(&request_for(session_id, None)).await)
}

fn ids(page: &SessionImagesResult) -> Vec<TransferId> {
    page.images
        .iter()
        .map(|image| image.handle.transfer_id)
        .collect()
}

/// How long a case waits for a read to reach a pause, for what it does there to end, and for the
/// read or the write that follows to finish.
const WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Asks `request` of `connection`, stops it at `pause`, runs `during` once it is there, lets it go
/// and returns its answer. Each wait ends at `WAIT`.
async fn stopped_at(
    connection: &super::RemoteConnection,
    request: Request,
    pause: (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ),
    during: impl std::future::Future<Output = ()>,
) -> Answered {
    let (arrived, release) = pause;
    let answering = connection.answer_now(ControlFrame::Request(request));
    tokio::pin!(answering);
    tokio::select! {
        _ = &mut answering => panic!("the read was stopped at the pause"),
        reached = tokio::time::timeout(WAIT, arrived) => reached
            .expect("the read reaches the place it is stopped at within the wait")
            .expect("the pause's end is kept until the read reaches it"),
    }
    tokio::time::timeout(WAIT, during)
        .await
        .expect("what the case does at the pause ends within the wait");
    release.send(()).expect("the read goes on");
    tokio::time::timeout(WAIT, answering)
        .await
        .expect("the read is answered within the wait")
        .expect("the read is answered")
}

/// KR-REQ-13.22: a device that holds `session.view` and `files.read` over a session, with history
/// reaching back from the start, is served the images the session's prompts carried, newest
/// first, each with its preview and the moment of its first prompt, whoever uploaded the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_with_both_rights_is_served_the_images_a_sessions_prompts_carried() {
    let fx = fixture().await;
    fx.at(10);
    let oldest = fx.sent();
    fx.at(20);
    let middle = fx.sent();
    fx.at(30);
    let newest = fx.sent();
    let connection = fx.connection(61, fx.grant(&BOTH, Some(0)));
    assert_ne!(
        connection.device.principal(),
        fx.uploader,
        "the files are another principal's"
    );
    let Ok(page) = list(&connection, fx.session()).await else {
        panic!("a device with both rights is served the list");
    };
    assert_eq!(ids(&page), [newest, middle, oldest]);
    assert!(page.next.0.is_none(), "one page holds them all");
    for (image, offset) in page.images.iter().zip([30, 20, 10]) {
        assert_eq!(image.sent_at_ms.get(), fx.base + offset);
        assert!(image.handle.preview.0.is_some(), "a preview is listed");
    }
    fx.world.serving.abort();
}

/// KR-REQ-13.22: a file another session's prompt carried is not in this session's list, which the
/// service lists for that session, a session outside the device's selector is refused by the
/// grant, and a request whose session does not parse is refused by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_holds_only_its_own_sessions_files_and_a_session_outside_the_grant_is_refused() {
    let fx = fixture().await;
    let other = SessionId::new(kr_ipc::new_uuid());
    fx.at(10);
    let ours = fx.sent();
    fx.at(20);
    let theirs = fx.sent_to(other);
    let connection = fx.connection(62, fx.grant(&BOTH, Some(0)));
    let page = list(&connection, fx.session()).await.expect("served");
    assert_eq!(ids(&page), [ours], "the other session's file is absent");
    // The control: the service lists the other session's file for that session.
    let service = fx.world.controller.transfer().service();
    let generation = fx.world.controller.privacy.state().now().generation.get();
    let elsewhere = service
        .session_images(
            fx.world.environment_id,
            other,
            kr_transfer::prompt_markers::Carried {
                generation,
                floor_ms: 0,
            },
            None,
            MAX_TRANSFER_RESULT_BYTES,
        )
        .expect("lists");
    assert_eq!(
        elsewhere
            .images
            .iter()
            .map(|image| image.handle.transfer_id)
            .collect::<Vec<_>>(),
        [theirs]
    );

    let mut grant = fx.grant(&BOTH, Some(0));
    grant.session_selector = SessionSelector::These {
        session_ids: [fx.session()].into_iter().collect(),
    };
    let narrow = fx.connection(63, grant);
    assert_eq!(
        ids(&list(&narrow, fx.session()).await.expect("served")),
        [ours]
    );
    assert_eq!(
        list(&narrow, other)
            .await
            .expect_err("a session outside the grant's selector is refused")
            .code,
        ErrorCode::PermissionDenied
    );

    let map = vec![
        (
            "session_id".to_owned(),
            kr_cbor::CanonicalValue::Bytes(vec![1, 2, 3]),
        ),
        ("after".to_owned(), kr_cbor::CanonicalValue::Null),
    ];
    let malformed = Request {
        params: ParamsValue::new(kr_cbor::CanonicalValue::Map(
            kr_cbor::CanonicalMap::from_entries(map).expect("a map"),
        )),
        ..request_for(fx.session(), None)
    };
    let answer = connection.read(&malformed).await;
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(refused),
        ..
    }) = &answer
    else {
        panic!("a request whose session does not parse is refused: {answer:?}");
    };
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    fx.world.serving.abort();
}

/// KR-REQ-13.22 and KR-REQ-25.10: a grant with no history bound reaches no attachment and is
/// refused by name; the moment a prompt carried is held to the bound of the grant the request acts
/// under, a share's own when the pairing grant admits no session, later or earlier than the pairing
/// grant's; and a moment at the bound is served while the one before it is withheld.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_reaches_back_no_further_than_the_grant_it_is_decided_under() {
    let fx = fixture().await;
    fx.at(10);
    let first = fx.sent();
    fx.at(20);
    let second = fx.sent();
    fx.at(30);
    let third = fx.sent();
    let none = fx.connection(64, fx.grant(&BOTH, None));
    let error = list(&none, fx.session())
        .await
        .expect_err("a grant with no history bound is refused");
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert!(
        error.message.contains("attachments"),
        "the refusal names what is not reached: {}",
        error.message
    );

    let at_the_bound = fx.connection(65, fx.grant(&BOTH, Some(fx.base + 20)));
    assert_eq!(
        ids(&list(&at_the_bound, fx.session()).await.expect("served")),
        [third, second],
        "the moment at the bound is served"
    );
    let past_the_bound = fx.connection(66, fx.grant(&BOTH, Some(fx.base + 21)));
    assert_eq!(
        ids(&list(&past_the_bound, fx.session()).await.expect("served")),
        [third],
        "the moment before the bound is withheld"
    );

    let later = fx.sharing(67, &BOTH, Some(fx.base + 10), fx.base + 30);
    assert_eq!(
        ids(&list(&later, fx.session()).await.expect("served")),
        [third],
        "a share reaching back less far withholds what the pairing grant would admit"
    );
    let earlier = fx.sharing(68, &BOTH, Some(fx.base + 30), fx.base + 10);
    assert_eq!(
        ids(&list(&earlier, fx.session()).await.expect("served")),
        [third, second, first],
        "a share reaching back further admits what the pairing grant would withhold"
    );
    fx.world.serving.abort();
}

/// KR-REQ-13.22: the list needs both `session.view` and `files.read` of the decision it is made
/// under: a pairing grant without either, and a viewer share without `files.read`, are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_needs_both_session_view_and_files_read() {
    let fx = fixture().await;
    fx.at(10);
    let sent = fx.sent();
    let both = fx.connection(69, fx.grant(&BOTH, Some(0)));
    assert_eq!(
        ids(&list(&both, fx.session()).await.expect("served")),
        [sent]
    );
    let no_view = fx.connection(70, fx.grant(&[ActionRight::FilesRead], Some(0)));
    assert_eq!(
        list(&no_view, fx.session())
            .await
            .expect_err("a grant without session.view is refused")
            .code,
        ErrorCode::PermissionDenied
    );
    let no_files = fx.connection(71, fx.grant(&[ActionRight::SessionView], Some(0)));
    assert_eq!(
        list(&no_files, fx.session())
            .await
            .expect_err("a grant without files.read is refused")
            .code,
        ErrorCode::PermissionDenied
    );
    let viewer = fx.sharing(72, &[ActionRight::SessionView], None, fx.base);
    assert_eq!(
        list(&viewer, fx.session())
            .await
            .expect_err("a viewer share without files.read is refused")
            .code,
        ErrorCode::PermissionDenied
    );
    let reader = fx.sharing(73, &BOTH, None, fx.base);
    assert_eq!(
        ids(&list(&reader, fx.session()).await.expect("served")),
        [sent]
    );
    fx.world.serving.abort();
}

/// KR-REQ-13.22 and KR-REQ-10.12: a list is refused by name while privacy mode is on; once it is
/// off again a file prompted before is absent and one prompted after is listed, and the file's
/// uploader's `upload.status` is as it was; and a page whose read
/// privacy mode moved under, between the store's read and the write, is not sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_is_held_to_the_privacy_state_it_was_read_under() {
    let fx = fixture().await;
    let controller = &fx.world.controller;
    fx.at(10);
    let before = fx.sent();
    let connection = fx.connection(74, fx.grant(&BOTH, Some(0)));
    assert_eq!(
        ids(&list(&connection, fx.session()).await.expect("served")),
        [before]
    );
    let status = |transfer_id| {
        controller
            .transfer()
            .service()
            .upload_status(&fx.uploader, &UploadStatusParams { transfer_id })
            .expect("the upload is the uploader's")
    };
    let recorded = status(before);

    fx.move_privacy_to(1, true);
    let error = list(&connection, fx.session())
        .await
        .expect_err("a list is refused while privacy mode is on");
    assert_eq!(error.code, ErrorCode::ResourceUnavailable);
    assert!(error.message.contains("privacy"), "{}", error.message);

    fx.move_privacy_to(2, false);
    fx.at(20);
    let after = fx.sent();
    assert_eq!(
        ids(&list(&connection, fx.session()).await.expect("served")),
        [after],
        "what was prompted before is absent, what is prompted after is listed"
    );
    assert_eq!(
        status(before),
        recorded,
        "the file's own record is unchanged"
    );

    // The page is made, and privacy mode turns on before it is written.
    let recording = Arc::new(Recording::default());
    let writing = fx.recorded(75, fx.grant(&BOTH, Some(0)), &recording);
    let answered = stopped_at(
        &writing,
        request_for(fx.session(), None),
        controller.pause_after_the_store_read(),
        async { fx.move_privacy_to(3, true) },
    )
    .await;
    assert_eq!(
        ids(&page_of(answered.frame()).expect("the page was read")),
        [after],
        "the page was made before the change"
    );
    assert!(writing.write_answer(writing.output(), answered).await);
    let frames = recording.frames();
    assert_eq!(frames.len(), 1);
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(replaced),
        ..
    }) = &frames[0]
    else {
        panic!(
            "a page whose privacy state moved is replaced: {:?}",
            frames[0]
        );
    };
    assert_eq!(replaced.code, ErrorCode::ResourceUnavailable);
    let words = &replaced.message;
    assert!(
        words.contains("privacy state that has since changed"),
        "the refusal says what happened to the list: {words}"
    );
    assert!(
        !words.contains("retained output"),
        "an image list is no retained output: {words}"
    );

    // The control: with nothing moving in between, the page is written whole.
    fx.move_privacy_to(4, false);
    fx.at(30);
    let latest = fx.sent();
    let recording = Arc::new(Recording::default());
    let writing = fx.recorded(76, fx.grant(&BOTH, Some(0)), &recording);
    let answered = writing
        .answer_now(ControlFrame::Request(request_for(fx.session(), None)))
        .await
        .expect("answered");
    assert!(writing.write_answer(writing.output(), answered).await);
    let frames = recording.frames();
    assert_eq!(frames.len(), 1);
    assert_eq!(ids(&page_of(&frames[0]).expect("a page")), [latest]);
    fx.world.serving.abort();
}

/// KR-REQ-13.22: the list starts after the moment privacy mode took effect: an image sent at that
/// moment is withheld and one sent a millisecond later is listed, whatever the grant's bound says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_is_withheld_from_the_moment_privacy_took_effect() {
    let fx = fixture().await;
    fx.at(10);
    let before = fx.sent();
    fx.move_privacy_since(1, false, fx.base + 20);
    fx.at(20);
    let at_the_moment = fx.sent();
    fx.at(21);
    let after = fx.sent();
    let connection = fx.connection(80, fx.grant(&BOTH, Some(0)));
    let listed = ids(&list(&connection, fx.session()).await.expect("served"));
    assert_eq!(
        listed,
        [after],
        "the control lists the image after the moment"
    );
    assert!(
        !listed.contains(&at_the_moment),
        "the moment itself is withheld"
    );
    assert!(
        !listed.contains(&before),
        "an earlier state's image is withheld"
    );
    fx.world.serving.abort();
}

/// KR-REQ-13.22: a closed session is refused as closed and an unknown one as unknown. A closure
/// between two pages refuses the second, and one that lands while the list is read, after the
/// first look at the registry, withholds the page. A session closed before the read is refused
/// before the store is read, so the pause after that read is never reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_is_refused_for_a_session_that_closed_before_or_while_it_was_read() {
    let fx = fixture().await;
    let controller = &fx.world.controller;
    fx.at(10);
    let sent = fx.sent();
    let connection = fx.connection(77, fx.grant(&BOTH, Some(0)));
    assert_eq!(
        ids(&list(&connection, fx.session()).await.expect("served")),
        [sent]
    );
    assert_eq!(
        list(&connection, SessionId::new(kr_ipc::new_uuid()))
            .await
            .expect_err("an unknown session is refused")
            .code,
        ErrorCode::UnknownSession
    );

    // A closure while the list is read, once the registry has been looked at.
    let answered = stopped_at(
        &connection,
        request_for(fx.session(), None),
        controller.pause_after_the_first_registry_ask(),
        async {
            controller
                .retire(&closure_of(fx.session()))
                .await
                .expect("the closure is recorded");
        },
    )
    .await;
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(withheld),
        ..
    }) = answered.frame()
    else {
        panic!(
            "a closure while the list is read withholds the page: {:?}",
            answered.frame()
        );
    };
    assert_eq!(withheld.code, ErrorCode::SessionClosed);

    // The second page of a list, after the session closed.
    let second = connection
        .read(&request_for(
            fx.session(),
            Some(SessionImagesCursor {
                sent_at_ms: TimestampMs::new(fx.base + 10),
                transfer_id: TransferId::new(kr_ipc::new_uuid()),
            }),
        ))
        .await;
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(second_refused),
        ..
    }) = &second
    else {
        panic!("the second page of a closed session is refused: {second:?}");
    };
    assert_eq!(second_refused.code, ErrorCode::SessionClosed);

    // Closed before the read: the refusal comes first and the later pause is never reached.
    let (mut arrived, release) = controller.pause_after_the_store_read();
    release
        .send(())
        .expect("the pause is let go before it is reached");
    assert_eq!(
        list(&connection, fx.session())
            .await
            .expect_err("a closed session is refused")
            .code,
        ErrorCode::SessionClosed
    );
    assert!(arrived.try_recv().is_err(), "the store was not read");
    fx.world.serving.abort();
}

/// KR-REQ-09.09: a device whose registration is withdrawn while the list is read, after the
/// service has answered, is not sent the page: it is refused as the end check refuses any read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_is_refused_when_the_registration_is_withdrawn_while_the_list_is_read() {
    let fx = fixture().await;
    let controller = &fx.world.controller;
    fx.at(10);
    fx.sent();
    let connection = fx.connection(78, fx.grant(&BOTH, Some(0)));
    let connection_id = connection.connection_id;
    let answered = stopped_at(
        &connection,
        request_for(fx.session(), None),
        controller.pause_after_the_store_read(),
        async {
            controller.deregister(connection_id);
        },
    )
    .await;
    let expected = connection
        .authorised()
        .await
        .expect_err("the registration is withdrawn");
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(told),
        ..
    }) = answered.frame()
    else {
        panic!(
            "a page is refused once the registration is withdrawn: {:?}",
            answered.frame()
        );
    };
    assert_eq!(told.code, expected.code);
    assert_eq!(told.message, expected.message);
    fx.world.serving.abort();
}

/// KR-REQ-13.22: the method is served to a paired device only. Asked in process, as a local
/// caller's read is, it is refused as a method that is no read this host serves there, and the
/// local socket does not list it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_list_is_served_to_a_paired_device_and_refused_in_process_and_at_the_local_socket() {
    let fx = fixture().await;
    let controller = &fx.world.controller;
    fx.at(10);
    let sent = fx.sent();
    let connection = fx.connection(79, fx.grant(&BOTH, Some(0)));
    assert_eq!(
        ids(&list(&connection, fx.session()).await.expect("served")),
        [sent]
    );
    let request = request_for(fx.session(), None);
    let in_process = controller
        .read_method(&connection.device.principal(), &request, false)
        .await;
    let ControlFrame::Response(Response {
        outcome: Outcome::Error(refused),
        ..
    }) = &in_process
    else {
        panic!("the list is refused in process: {in_process:?}");
    };
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    let Some(at_the_socket) = crate::service::Controller::read_not_listed(&request) else {
        panic!("the local socket does not list the method");
    };
    assert!(matches!(
        at_the_socket,
        ControlFrame::Response(Response {
            outcome: Outcome::Error(_),
            ..
        })
    ));
    fx.world.serving.abort();
}

/// What happens to a page while it is written, at the place the write has read the feed.
#[derive(Clone, Copy, Debug)]
enum Ends {
    Nothing,
    TheRegistration,
    TheFeedRefuses,
}

/// A page answered whole, and written with `ends` landing at the pause after the feed is read:
/// whether the connection stands, what the stream was handed, the page, and whether the decision
/// the page was written under holds a bound.
async fn written_at_the_feed(
    fx: &Fixture,
    byte: u8,
    ends: Ends,
) -> (bool, Vec<ControlFrame>, ControlFrame, bool) {
    let controller = &fx.world.controller;
    let recording = Arc::new(Recording::default());
    let connection = fx.recorded(byte, fx.grant(&BOTH, Some(0)), &recording);
    let connection_id = connection.connection_id;
    let answered = connection
        .answer_now(ControlFrame::Request(request_for(fx.session(), None)))
        .await
        .expect("the read is answered");
    let page = answered.frame().clone();
    let bounded = answered
        .asked
        .as_ref()
        .is_some_and(|asked| !asked.decision.bounds().is_empty());
    let (arrived, go) = controller.pause_after_the_feed_is_read();
    let writing =
        tokio::spawn(async move { connection.write_answer(connection.output(), answered).await });
    tokio::task::spawn_blocking(move || arrived.recv_timeout(WAIT))
        .await
        .expect("the wait ends")
        .expect("the writer reaches the place it is stopped at");
    match ends {
        Ends::Nothing => {}
        Ends::TheRegistration => controller.deregister(connection_id),
        Ends::TheFeedRefuses => controller.raise_the_unverified_withdrawal_refusal().await,
    }
    go.send(()).expect("the writer goes on");
    let stood = tokio::time::timeout(WAIT, writing)
        .await
        .expect("the write ends within the wait")
        .expect("the write ends");
    (stood, recording.frames(), page, bounded)
}

/// A stream that withdraws its connection's registration as a frame is handed to it, before the
/// frame's write is asked whether it may go.
#[derive(Debug)]
struct Withdrawing {
    recording: Arc<Recording>,
    controller: Arc<crate::service::Controller>,
    connection_id: Arc<std::sync::OnceLock<kr_protocol::ids::ConnectionId>>,
}

impl super::output::FrameSink for Withdrawing {
    fn send_while<'a>(
        &'a self,
        frame: &'a ControlFrame,
        admits: kr_transport::codec::Admission<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>>
    {
        if let Some(connection_id) = self.connection_id.get() {
            self.controller.deregister(*connection_id);
        }
        super::output::FrameSink::send_while(&self.recording, frame, admits)
    }

    fn close(&self) {}
}

/// A stream that raises the authority feed's refusal as a frame is handed to it, after the write's
/// outer checks and before the attempt's first question, counts the frames it is handed, and
/// records them.
#[derive(Debug)]
struct Refusing {
    recording: Arc<Recording>,
    controller: Arc<crate::service::Controller>,
    handed: Arc<AtomicU32>,
}

impl super::output::FrameSink for Refusing {
    fn send_while<'a>(
        &'a self,
        frame: &'a ControlFrame,
        admits: kr_transport::codec::Admission<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>>
    {
        Box::pin(async move {
            self.handed.fetch_add(1, Ordering::SeqCst);
            self.controller
                .raise_the_unverified_withdrawal_refusal()
                .await;
            super::output::FrameSink::send_while(&self.recording, frame, admits).await
        })
    }

    fn close(&self) {}
}

/// KR-REQ-09.09: a page is handed to the stream only while the authority behind it stands at the
/// write. The control is written whole, and the decision of a plain pairing grant holds no bound
/// of its own to run out. A registration withdrawn before the write is asked ends the connection
/// before the feed is read at all, and one withdrawn after the feed is read ends it with the
/// stream handed nothing. A refusal the feed raises after the copies leaves the connection
/// standing and hands the stream a refusal in the page's place, and one the feed raises as the
/// attempt begins stops it before the copies are taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_is_not_written_once_the_authority_behind_it_ends() {
    let fx = fixture().await;
    let controller = &fx.world.controller;
    fx.at(10);
    fx.sent();

    let (stood, frames, page, bounded) = written_at_the_feed(&fx, 80, Ends::Nothing).await;
    assert!(stood, "the connection stands");
    assert_eq!(frames, [page], "the page is written whole");
    assert!(!bounded, "a pairing grant's decision holds no bound to end");

    let (stood, frames, page, _) = written_at_the_feed(&fx, 81, Ends::TheRegistration).await;
    assert!(!stood, "the connection ends");
    assert!(
        frames.is_empty(),
        "the stream is handed nothing: {frames:?}"
    );
    assert!(matches!(
        page,
        ControlFrame::Response(Response {
            outcome: Outcome::Ok(_),
            ..
        })
    ));

    let (stood, frames, page, _) = written_at_the_feed(&fx, 82, Ends::TheFeedRefuses).await;
    assert!(stood, "the connection stands: only the page was stopped");
    assert!(
        !frames.contains(&page),
        "the page was not written: {frames:?}"
    );
    assert!(
        matches!(
            frames.as_slice(),
            [ControlFrame::Response(Response {
                outcome: Outcome::Error(_),
                ..
            })]
        ),
        "a refusal is written in its place: {frames:?}"
    );

    // The refusal stands once raised, and a read it holds is answered with a refusal: it is lifted,
    // so that the steps below read a page.
    controller
        .settle_unverified_withdrawals(None)
        .await
        .expect("the refusal is lifted");

    // Withdrawn as the write begins: nothing is read after the first fence.
    let recording = Arc::new(Recording::default());
    let connection_id = Arc::default();
    let sink = Withdrawing {
        recording: Arc::clone(&recording),
        controller: Arc::clone(controller),
        connection_id: Arc::clone(&connection_id),
    };
    let device = holding_grant(controller, 83, fx.grant(&BOTH, Some(0)));
    let connection =
        super::RemoteConnection::for_test_writing_to(controller, device, Box::new(sink));
    connection_id
        .set(connection.connection_id)
        .expect("set once");
    let answered = connection
        .answer_now(ControlFrame::Request(request_for(fx.session(), None)))
        .await
        .expect("the read is answered");
    let (arrived, go) = controller.pause_after_the_feed_is_read();
    go.send(())
        .expect("the pause is let go before it is reached");
    let stood = connection.write_answer(connection.output(), answered).await;
    assert!(!stood, "the connection ends");
    assert!(
        recording.frames().is_empty(),
        "the stream is handed nothing"
    );
    assert!(arrived.try_recv().is_err(), "the feed was never read");

    // The feed's refusal rises as the write begins: the first ask of the feed stops the page's
    // attempt before the copies are taken, and the refusal that takes the page's place is the
    // frame whose attempt reaches the pause.
    let recording = Arc::new(Recording::default());
    let handed = Arc::new(AtomicU32::new(0));
    let sink = Refusing {
        recording: Arc::clone(&recording),
        controller: Arc::clone(controller),
        handed: Arc::clone(&handed),
    };
    let device = holding_grant(controller, 84, fx.grant(&BOTH, Some(0)));
    let connection =
        super::RemoteConnection::for_test_writing_to(controller, device, Box::new(sink));
    let answered = connection
        .answer_now(ControlFrame::Request(request_for(fx.session(), None)))
        .await
        .expect("the read is answered");
    let page = answered.frame().clone();
    assert!(
        matches!(
            page,
            ControlFrame::Response(Response {
                outcome: Outcome::Ok(_),
                ..
            })
        ),
        "the read is answered with a page: {page:?}"
    );
    let (arrived, go) = controller.pause_after_the_feed_is_read();
    let writing =
        tokio::spawn(async move { connection.write_answer(connection.output(), answered).await });
    tokio::task::spawn_blocking(move || arrived.recv_timeout(WAIT))
        .await
        .expect("the wait ends")
        .expect("the refusal that takes the page's place reaches the place it is stopped at");
    assert_eq!(
        handed.load(Ordering::SeqCst),
        2,
        "the page's attempt ended at the first ask of the feed, before the copies were taken"
    );
    go.send(()).expect("the writer goes on");
    let stood = tokio::time::timeout(WAIT, writing)
        .await
        .expect("the write ends within the wait")
        .expect("the write ends");
    assert!(stood, "the connection stands: only the page was stopped");
    let frames = recording.frames();
    assert!(
        !frames.contains(&page),
        "the page was not written: {frames:?}"
    );
    assert!(
        matches!(
            frames.as_slice(),
            [ControlFrame::Response(Response {
                outcome: Outcome::Error(_),
                ..
            })]
        ),
        "a refusal is written in its place: {frames:?}"
    );
    fx.world.serving.abort();
}
