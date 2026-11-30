//! A transfer service on a disposable host tree, with the chunk arithmetic each test would
//! otherwise repeat.
//!
//! Every test here drives the real store, the real staging area and the real authorised
//! directories. Nothing is mocked: the point of these tests is what the filesystem and SQLite
//! actually do.

// Each test binary uses a different part of this module.
#![allow(dead_code)]

use std::sync::Arc;

use kr_ipc::testing::TempHost;
use kr_protocol::ids::{
    ActionId, ActorId, AgentBindingRevision, ApplicationInstanceId, DraftId, EnvironmentId,
    SessionId, TransferId,
};
use kr_protocol::insertion::{InsertionBegin, InsertionClaim, InsertionReport, ReportedOutcome};
use kr_protocol::scalars::{Bytes, Digest256, Nullable, U64, Uuid};
use kr_protocol::transfer::InsertionState;
use kr_protocol::transfer::{
    AttachmentHandle, ChunkDescriptor, ChunkLayout, UploadBeginParams, UploadBeginResult,
    UploadChunkParams, UploadFinishParams, UploadFinishResult,
};
use kr_transfer::store::Limits;
use kr_transfer::{ManualClock, Result, TransferService};

/// Opens `file` with a handle that shares reading and writing but not its deletion, as a program
/// that reads each file as it is written holds it.
#[cfg(windows)]
pub fn hold(file: &std::path::Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(file)
        .expect("the file is held")
}

/// Counts the renames refused as held on this thread while the guard stands. At the first of them,
/// `meanwhile` is given the hold, and lets go of it when it drops it.
#[cfg(windows)]
pub fn at_the_first_refusal(
    holding: std::fs::File,
    meanwhile: impl FnOnce(std::fs::File) + 'static,
) -> (
    std::rc::Rc<std::cell::Cell<u32>>,
    kr_flush::testing::AfterHeldRefusal,
) {
    let refusals = std::rc::Rc::new(std::cell::Cell::new(0));
    let counted = std::rc::Rc::clone(&refusals);
    let mut first = Some((holding, meanwhile));
    let hook = kr_flush::testing::after_held_refusal(move || {
        counted.set(counted.get() + 1);
        if let Some((holding, meanwhile)) = first.take() {
            meanwhile(holding);
        }
    });
    (refusals, hook)
}

/// Where the clock starts, so an expiry window is easy to read in a test.
pub const START_MS: u64 = 1_700_000_000_000;

/// The machine's boot clock as a claim is made at, in milliseconds.
pub const BOOT_NOW_MS: u64 = 1_000;

/// A boot clock that reads `milliseconds`.
pub fn boot_clock_at(milliseconds: u64) -> kr_ipc::clock::ManualSharedClock {
    let clock = kr_ipc::clock::ManualSharedClock::new();
    clock.advance(std::time::Duration::from_millis(milliseconds));
    clock
}

/// One environment's transfer service, its clock and its host tree.
pub struct Harness {
    /// The service under test.
    pub service: TransferService,
    /// The clock the service reads expiries from.
    pub clock: Arc<ManualClock>,
    /// The principal every call in a test is made as.
    pub actor: ActorId,
    // Declared last: the directory is removed after every field above has let go of its files.
    /// The disposable host tree. Dropped last, so it outlives the service.
    pub host: TempHost,
}

impl Harness {
    /// Creates a service on a fresh host tree.
    #[must_use]
    pub fn create() -> Self {
        let host = TempHost::create();
        let clock = Arc::new(ManualClock::new(START_MS));
        let service =
            TransferService::with_clock(&host.environment(), Arc::clone(&clock) as Arc<_>)
                .expect("a transfer service");
        Self {
            host,
            service,
            clock,
            actor: ActorId::new("local:transfer-test").expect("a valid principal"),
        }
    }

    /// Returns the environment this service owns.
    #[must_use]
    pub fn environment_id(&self) -> EnvironmentId {
        self.service.environment_id()
    }

    /// Replaces the environment's configured limits.
    pub fn set_limits(&self, limits: Limits) {
        self.service.set_limits(limits).expect("writes the limits");
    }

    /// Reserves an upload for exactly these bytes.
    pub fn begin(
        &self,
        bytes: &[u8],
        media_type: &str,
        original_file_name: &str,
    ) -> Result<UploadBeginResult> {
        self.begin_for(bytes, media_type, original_file_name, Nullable::null())
    }

    /// Reserves an upload bound to a session.
    pub fn begin_for(
        &self,
        bytes: &[u8],
        media_type: &str,
        original_file_name: &str,
        session_id: Nullable<SessionId>,
    ) -> Result<UploadBeginResult> {
        self.service.upload_begin(
            &self.actor,
            &UploadBeginParams {
                environment_id: self.environment_id(),
                session_id,
                device_id: Nullable::null(),
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest(bytes),
                declared_media_type: media_type.to_owned(),
                original_file_name: original_file_name.to_owned(),
            },
            None,
            None,
        )
    }

    /// Sends one chunk of a byte sequence.
    pub fn send(&self, transfer_id: TransferId, bytes: &[u8], index: u64) -> Result<()> {
        let (chunk, payload) = chunk_of(bytes, index);
        self.service
            .upload_chunk(
                &self.actor,
                &UploadChunkParams {
                    transfer_id,
                    chunk,
                    bytes: payload,
                },
                None,
            )
            .map(|_| ())
    }

    /// Sends every chunk of a byte sequence, in order.
    pub fn send_all(&self, transfer_id: TransferId, bytes: &[u8]) -> Result<()> {
        let layout = ChunkLayout::for_length(bytes.len() as u64);
        for index in 0..layout.chunk_count.get() {
            self.send(transfer_id, bytes, index)?;
        }
        Ok(())
    }

    /// Verifies and publishes an upload.
    pub fn finish(&self, transfer_id: TransferId, bytes: &[u8]) -> Result<UploadFinishResult> {
        self.finish_as(transfer_id, bytes, None)
    }

    /// Verifies and publishes an upload under one action.
    pub fn finish_as(
        &self,
        transfer_id: TransferId,
        bytes: &[u8],
        action: Option<&kr_transfer::service::Action>,
    ) -> Result<UploadFinishResult> {
        self.service.upload_finish(
            &self.actor,
            &UploadFinishParams {
                transfer_id,
                declared_byte_len: U64::new(bytes.len() as u64),
                declared_digest: digest(bytes),
            },
            action,
        )
    }

    /// Sends one chunk under one action.
    pub fn send_as(
        &self,
        transfer_id: TransferId,
        bytes: &[u8],
        index: u64,
        action: Option<&kr_transfer::service::Action>,
    ) -> Result<kr_protocol::transfer::UploadChunkResult> {
        let (chunk, payload) = chunk_of(bytes, index);
        self.service.upload_chunk(
            &self.actor,
            &UploadChunkParams {
                transfer_id,
                chunk,
                bytes: payload,
            },
            action,
        )
    }

    /// Cancels an upload under one action.
    pub fn cancel_as(
        &self,
        transfer_id: TransferId,
        action: Option<&kr_transfer::service::Action>,
    ) -> Result<kr_protocol::transfer::UploadCancelResult> {
        self.service.upload_cancel(
            &self.actor,
            &kr_protocol::transfer::UploadCancelParams { transfer_id },
            action,
        )
    }

    /// The claim a worker of `session` makes of one binding of `draft_id`, at the attempt the draft
    /// says it is at, for the offer `action` is made under.
    pub fn begin_of(
        &self,
        session: SessionId,
        draft_id: DraftId,
        transfer_id: TransferId,
        action: ActionId,
    ) -> InsertionBegin {
        let facts = self
            .service
            .insertion_facts(&self.actor, session, draft_id)
            .expect("reads the draft's facts");
        let attempt = facts
            .bindings
            .iter()
            .find(|binding| binding.transfer_id == transfer_id)
            .expect("the attachment is bound")
            .attempt;
        InsertionBegin {
            action_id: action,
            draft_id,
            transfer_id,
            attempt,
            max_count: U64::new(4),
            deadline_boot_ms: U64::new(BOOT_NOW_MS + 60_000),
            at_submission: false,
        }
    }

    /// Claims one binding for an offer, as a worker does.
    pub fn claim(
        &self,
        session: SessionId,
        draft_id: DraftId,
        transfer_id: TransferId,
        action: ActionId,
    ) -> Result<InsertionClaim> {
        self.service.insertion_begin(
            &self.actor,
            session,
            &self.begin_of(session, draft_id, transfer_id, action),
            &boot_clock_at(BOOT_NOW_MS),
        )
    }

    /// Reports what became of an offer the way its owner does.
    pub fn report(
        &self,
        session: SessionId,
        begin: &InsertionBegin,
        outcome: ReportedOutcome,
    ) -> Result<InsertionState> {
        self.service.record_insertion_outcome(
            &self.actor,
            session,
            &InsertionReport {
                action_id: begin.action_id,
                draft_id: begin.draft_id,
                transfer_id: begin.transfer_id,
                attempt: begin.attempt,
                outcome,
            },
        )
    }

    /// Runs a whole upload and returns the published handle.
    pub fn publish(
        &self,
        bytes: &[u8],
        media_type: &str,
        original_file_name: &str,
    ) -> AttachmentHandle {
        let begun = self
            .begin(bytes, media_type, original_file_name)
            .expect("reserves the upload");
        self.send_all(begun.transfer_id, bytes)
            .expect("sends every chunk");
        self.finish(begun.transfer_id, bytes)
            .expect("publishes the attachment")
            .handle
    }
}

/// Returns the SHA-256 digest of these bytes.
#[must_use]
pub fn digest(bytes: &[u8]) -> Digest256 {
    Digest256::from_bytes(kr_cbor::sha256(bytes))
}

/// The application the drafts of these suites that name one are written for.
pub fn an_application() -> ApplicationInstanceId {
    ApplicationInstanceId::new(Uuid::from_bytes([10; 16]))
}

/// The binding revision of the application that the drafts of these suites that name one are
/// written under.
pub fn a_binding() -> AgentBindingRevision {
    AgentBindingRevision::new(1)
}

/// Returns one chunk's descriptor and payload under the protocol's chunk size.
///
/// # Panics
///
/// Panics when the index is not in the layout, which in a test means the test is wrong.
#[must_use]
pub fn chunk_of(bytes: &[u8], index: u64) -> (ChunkDescriptor, Bytes) {
    let layout = ChunkLayout::for_length(bytes.len() as u64);
    let offset = layout.offset_of(index).expect("an index in the layout");
    let len = layout.length_of(index).expect("an index in the layout");
    let start = usize::try_from(offset).expect("an offset this host can address");
    let end = start + usize::try_from(len).expect("a length this host can address");
    let payload = &bytes[start..end];
    (
        ChunkDescriptor {
            index: U64::new(index),
            byte_len: U64::new(len),
            digest: digest(payload),
        },
        Bytes::new(payload.to_vec()),
    )
}

/// Returns a byte sequence of `len` bytes that no two lengths share a prefix of.
#[must_use]
pub fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| u8::try_from((index * 31 + len) % 251).unwrap_or(0))
        .collect()
}

/// Returns a small valid PNG.
#[must_use]
pub fn png(width: u32, height: u32) -> Vec<u8> {
    let mut image = image::RgbaImage::new(width, height);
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
