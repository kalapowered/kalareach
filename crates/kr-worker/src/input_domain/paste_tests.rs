//! The domain's side of pasting a path: what is checked in the one hold that enters the batch,
//! what the caller's own stream looks like around it, and where the batch's outcome goes.
//!
//! A test plays the terminal's writer by taking what the domain has queued, as the lane's tests do.

use std::time::Instant;

use kr_protocol::ids::{AttachmentId, ConnectionId, SessionId};
use kr_protocol::paste::PasteReason;
use kr_protocol::session::SessionState;
use tokio::sync::oneshot::error::TryRecvError;

use super::*;
use crate::input_room::{Carried, Delivered, ROOM};
use crate::paste_path::PastePath;

const NO_AUTHORITY: InputAuthority = InputAuthority {
    boot_ms: None,
    utc_ms: None,
};

/// A running session with one holder of the keys, who is at the stream's position `sequence`.
struct Rig {
    input: InputDomain,
    now: Instant,
    attachment: AttachmentId,
    epoch: u64,
    sequence: u64,
}

impl Rig {
    /// A session whose application has asked for bracketed paste.
    fn new() -> Self {
        let mut rig = Self::without_paste_mode();
        let _ = rig.input.set_bracketed_paste(true);
        rig
    }

    fn without_paste_mode() -> Self {
        let mut input = InputDomain::new(SessionId::new(kr_ipc::new_uuid()));
        input.set_state(SessionState::Live);
        let attachment = AttachmentId::new(kr_ipc::new_uuid());
        input.close_framing_for_takeover();
        input.acquire(attachment, ConnectionId::new(kr_ipc::new_uuid()));
        input.end_lease(0);
        input.settle_ending(0);
        let epoch = input.epoch();
        Self {
            input,
            now: Instant::now(),
            attachment,
            epoch,
            sequence: 0,
        }
    }

    /// One frame of the holder's keys, which takes its number.
    fn key(&mut self, bytes: &[u8]) -> Result<Accepted> {
        let accepted = self.input.accept(
            self.attachment,
            self.epoch,
            self.sequence,
            bytes,
            NO_AUTHORITY,
            self.now,
        )?;
        self.sequence += 1;
        Ok(accepted)
    }

    /// A paste of `path` with the position the caller says is next.
    fn paste_at(&mut self, next_sequence: u64, path: &str) -> Result<PasteAccepted> {
        self.paste_under(NO_AUTHORITY, next_sequence, path)
    }

    fn paste_under(
        &mut self,
        authority: InputAuthority,
        next_sequence: u64,
        path: &str,
    ) -> Result<PasteAccepted> {
        let path = PastePath::new(path).expect("a path of these cases can be quoted");
        self.input.paste_path(
            self.attachment,
            self.epoch,
            next_sequence,
            &path,
            authority,
            self.now,
        )
    }

    /// A paste at the position the holder is at.
    fn paste(&mut self, path: &str) -> Result<PasteAccepted> {
        self.paste_at(self.sequence, path)
    }

    /// What the domain has queued for the writer, without the notices of a lease that changed.
    fn queued(&mut self) -> Vec<Carried> {
        self.input
            .take_pending()
            .into_iter()
            .filter(|entry| !matches!(entry.batch, InputBatch::LeaseChanged))
            .collect()
    }

    /// The bytes of each queued batch, in the order the writer would take them.
    fn queued_bytes(&mut self) -> Vec<Vec<u8>> {
        self.queued()
            .into_iter()
            .map(|entry| match entry.batch {
                InputBatch::Lease { bytes, .. } | InputBatch::Reply { bytes, .. } => bytes,
                InputBatch::LeaseChanged => Vec::new(),
            })
            .collect()
    }
}

fn refusal(result: Result<PasteAccepted>) -> PasteReason {
    match result {
        Err(WorkerError::Paste(reason)) => reason,
        Err(other) => panic!("the paste was refused with something else: {other:?}"),
        Ok(_) => panic!("the paste was accepted"),
    }
}

fn the_path_batch(path: &str) -> Vec<u8> {
    PastePath::new(path)
        .expect("a path of these cases can be quoted")
        .bytes()
        .to_vec()
}

/// A paste takes no number of the caller's stream: the caller's next frame carries the number the
/// paste was checked against, and a frame that skips it is the one that is refused.
#[test]
fn the_next_key_is_accepted_after_a_paste() {
    let mut rig = Rig::new();
    rig.paste("/a/b").expect("the paste is accepted");
    assert!(
        matches!(
            rig.input.accept(
                rig.attachment,
                rig.epoch,
                rig.sequence + 1,
                b"k",
                NO_AUTHORITY,
                rig.now
            ),
            Err(WorkerError::InvalidArgument(_))
        ),
        "the paste took a number: the frame after it is not the one at the same position"
    );
    rig.key(b"k").expect("the key after the paste is accepted");
    rig.paste("/c/d").expect("a second paste is accepted");
    rig.key(b"l").expect("and so is the key after it");
    assert_eq!(
        rig.sequence, 2,
        "two keys took two numbers, the pastes none"
    );
}

/// A frame sent before the paste is queued ahead of the path, and a frame sent after it behind it.
#[test]
fn a_frame_sent_before_the_paste_lands_before_the_path() {
    let mut rig = Rig::new();
    rig.key(b"ab").expect("the first frame");
    rig.paste("/a/b").expect("the paste");
    rig.key(b"cd").expect("the frame after");
    assert_eq!(
        rig.queued_bytes(),
        [b"ab".to_vec(), the_path_batch("/a/b"), b"cd".to_vec()],
        "the writer takes the keys and the path in the order they were accepted"
    );
}

/// The paste is one batch, entered whole: the whole of its bytes are forwarded, none is held, and
/// the framer ends in the state it began in.
#[test]
fn the_paste_is_one_batch_that_leaves_the_framing_as_it_was() {
    let mut rig = Rig::new();
    let accepted = rig.paste("/a b/c").expect("the paste").accepted;
    assert_eq!(
        accepted.accepted.forwarded_bytes as usize,
        the_path_batch("/a b/c").len()
    );
    assert_eq!(accepted.accepted.held_prefix_bytes, 0);
    assert!(!rig.input.paste_open());
    let queued = rig.queued();
    assert_eq!(queued.len(), 1, "one batch");
    assert!(
        matches!(&queued[0].batch, InputBatch::Lease { epoch, .. } if *epoch == rig.epoch),
        "it is the holder's batch, under the holder's epoch"
    );
}

/// The action's accepted deadline goes with the batch on both clocks, so the writer can stop
/// waiting for room at it.
#[test]
fn the_batch_carries_the_deadline_of_the_action() {
    let mut rig = Rig::new();
    rig.paste_under(
        InputAuthority {
            boot_ms: Some(1_234),
            utc_ms: Some(5_678),
        },
        0,
        "/a/b",
    )
    .expect("the paste");
    let queued = rig.queued();
    let [entry] = queued.as_slice() else {
        panic!("one batch is queued");
    };
    assert!(
        matches!(
            entry.batch,
            InputBatch::Lease {
                authority_deadline_boot_ms: Some(1_234),
                authority_utc_deadline_ms: Some(5_678),
                ..
            }
        ),
        "{:?}",
        entry.batch
    );
}

/// What the case leaves queued, and where the caller's stream stands, after a paste that was
/// refused: a refusal enters nothing and takes no number.
fn assert_nothing_entered(rig: &mut Rig, queued_before: usize) {
    assert_eq!(
        rig.queued().len(),
        queued_before,
        "the refusal queued a batch"
    );
}

/// Each check of the paste refuses on its own words when it is the only one that fails, and a
/// refused paste enters nothing.
#[test]
fn each_check_refuses_alone_with_its_own_words() {
    // The lease: another epoch, and a caller that does not hold the keys.
    let mut rig = Rig::new();
    rig.epoch += 1;
    assert_eq!(
        refusal(rig.paste("/a")),
        PasteReason::TerminalControlChanged
    );
    assert_nothing_entered(&mut rig, 0);
    let mut rig = Rig::new();
    rig.attachment = AttachmentId::new(kr_ipc::new_uuid());
    assert_eq!(
        refusal(rig.paste("/a")),
        PasteReason::TerminalControlChanged
    );
    assert_nothing_entered(&mut rig, 0);

    // The sequence, in either direction.
    let mut rig = Rig::new();
    assert_eq!(
        refusal(rig.paste_at(1, "/a")),
        PasteReason::KeySequenceChanged,
        "a paste ahead of the stream"
    );
    rig.key(b"k").expect("a key");
    assert_eq!(
        refusal(rig.paste_at(0, "/a")),
        PasteReason::KeySequenceChanged,
        "a paste behind it"
    );
    assert_nothing_entered(&mut rig, 1);

    // The application's paste mode.
    let mut rig = Rig::without_paste_mode();
    assert_eq!(refusal(rig.paste("/a")), PasteReason::PasteModeOff);
    assert_nothing_entered(&mut rig, 0);
    let mut rig = Rig::new();
    let _ = rig.input.set_bracketed_paste(false);
    assert_eq!(refusal(rig.paste("/a")), PasteReason::PasteModeOff);

    // A frame of the caller's keys that is not finished: the first byte of a delimiter is held.
    let mut rig = Rig::new();
    rig.key(b"\x1b").expect("the first byte of a frame");
    assert!(rig.input.lane_gate().human_frame_open, "the case's setup");
    assert_eq!(refusal(rig.paste("/a")), PasteReason::KeyUnfinished);
    assert_nothing_entered(&mut rig, 0);

    // A paste of the caller's own that is not closed.
    let mut rig = Rig::new();
    rig.key(b"\x1b[200~abc").expect("the start of a paste");
    assert!(rig.input.paste_open(), "the case's setup");
    assert_eq!(refusal(rig.paste("/a")), PasteReason::KeyUnfinished);
    assert!(
        rig.input.paste_open(),
        "the paste of the caller is still open"
    );
    assert_nothing_entered(&mut rig, 1);

    // No room for the batch.
    let mut rig = Rig::new();
    for _ in 0..ROOM.frames {
        rig.input.queue_input(InputBatch::Reply {
            bytes: b"x".to_vec(),
            expires_at_ms: None,
        });
    }
    assert_eq!(refusal(rig.paste("/a")), PasteReason::ProgramNotReading);
    assert!(
        !rig.input.paste_open(),
        "a refused frame leaves the framing as it was"
    );
    assert!(!rig.input.lane_gate().human_frame_open);
}

/// A check that passes does not stand in for another: with every other check in order, a paste is
/// accepted, whatever the checks that are not its own would have said of other state.
#[test]
fn a_paste_with_every_check_in_order_is_accepted() {
    let mut rig = Rig::new();
    rig.key(b"typed").expect("keys before");
    rig.paste("/a/b").expect("the paste");
    assert_eq!(
        rig.queued_bytes(),
        [b"typed".to_vec(), the_path_batch("/a/b")]
    );
}

/// The writer's word on the batch reaches the one who waits, once, and the sender moves with the
/// batch to the writer.
#[test]
fn the_writers_word_on_the_batch_reaches_the_one_who_waits() {
    let mut rig = Rig::new();
    let mut pasted = rig.paste("/a/b").expect("the paste");
    assert_eq!(pasted.settled.try_recv(), Err(TryRecvError::Empty));
    let mut queued = rig.queued();
    let [entry] = queued.as_mut_slice() else {
        panic!("one batch is queued");
    };
    assert!(entry.settled.is_some(), "the batch carries its sender");
    entry.settle(Delivered::Complete);
    assert_eq!(pasted.settled.try_recv(), Ok(Delivered::Complete));
    entry.settle(Delivered::Gone);
    assert!(entry.settled.is_none(), "a batch tells its maker once");
}

/// A batch that is dropped with no word says nothing, and that is not a word: the receiver reads
/// a closed channel, which the one who waits must read as not known.
#[test]
fn a_batch_dropped_with_no_word_proves_nothing() {
    let mut rig = Rig::new();
    let mut pasted = rig.paste("/a/b").expect("the paste");
    drop(rig.queued());
    assert_eq!(pasted.settled.try_recv(), Err(TryRecvError::Closed));
}

/// A key frame carries no sender: only the batch of a paste has an outcome to tell.
#[test]
fn a_key_frame_carries_no_sender() {
    let mut rig = Rig::new();
    rig.key(b"k").expect("a key");
    let queued = rig.queued();
    assert!(queued.iter().all(|entry| entry.settled.is_none()));
}
