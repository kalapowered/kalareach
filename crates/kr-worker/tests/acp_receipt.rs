//! What the worker takes from a launcher's connection: the two descriptors of the hand-over, and
//! the first frame that names a launcher.
//!
//! The cases here start no process, signal none and remove nothing outside the folder one of them
//! makes. They use sockets, pipes and a terminal pair of the test process, and every one takes the
//! lock below, because several of them count the descriptors the process holds.
//!
//! Two of them are about the platform and not the product: what the largest message a socket
//! carries is, and what a terminal answers to `poll`. They run before any code depends on the
//! answer, and each fails by a panic, an inconclusive trial included.

#![cfg(unix)]

use std::any::Any;
use std::future::Future;
use std::io::{IoSlice, IoSliceMut, Read as _};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::Duration;

use kr_worker::testing::{
    HELPER_ROOM, Helper, Refusal, Rooms, ThreadFault, helper, receive_descriptors,
};
use rustix::io::Errno;
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};

/// How long a case waits for something that has to happen before it says it did not. It decides
/// nothing but how long a wrong product takes to be told so.
const BOUND: Duration = Duration::from_secs(5);

/// The descriptors the receipt's control buffer holds. The platform's largest message has to be
/// well under it.
const ROOM: usize = 1024;

/// The cases take turns, because several count the descriptors this process holds.
static TURN: Mutex<()> = Mutex::new(());

fn turn() -> MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until `condition` holds, and says by `what` that it did not within `bound`.
fn until(mut condition: impl FnMut() -> bool, bound: Duration, what: &str) {
    let end = std::time::Instant::now() + bound;
    while !condition() {
        assert!(
            std::time::Instant::now() < end,
            "{what}: not so after {bound:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `future` on a runtime of its own, which the case ends with.
fn run<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(future)
}

/// How many descriptors this process holds. The directory that lists them is one of them, in
/// every count alike.
fn open_descriptors() -> usize {
    std::fs::read_dir("/dev/fd")
        .expect("the process's descriptors are listed")
        .count()
}

/// The soft limit on descriptors, raised for the case and put back when it ends, however it ends.
struct RaisedLimit(rustix::process::Rlimit);

impl RaisedLimit {
    fn raise() -> Self {
        let before = rustix::process::getrlimit(rustix::process::Resource::Nofile);
        let wanted = before.maximum.map_or(10_240, |maximum| maximum.min(10_240));
        let raised = rustix::process::Rlimit {
            current: Some(before.current.map_or(wanted, |current| current.max(wanted))),
            maximum: before.maximum,
        };
        rustix::process::setrlimit(rustix::process::Resource::Nofile, raised)
            .expect("the limit on descriptors is raised");
        Self(before)
    }
}

impl Drop for RaisedLimit {
    fn drop(&mut self) {
        let put_back = rustix::process::setrlimit(rustix::process::Resource::Nofile, self.0);
        if !std::thread::panicking() {
            put_back.expect("the limit on descriptors is put back");
        }
    }
}

/// A connected pair of sockets that never block: a call that cannot finish is an error the case
/// reads.
fn pair() -> (UnixStream, UnixStream) {
    let (one, other) = UnixStream::pair().expect("a socket pair");
    one.set_nonblocking(true).expect("non-blocking");
    other.set_nonblocking(true).expect("non-blocking");
    (one, other)
}

/// Sends one byte and `descriptors`, in `parts` control messages, the way a launcher does.
fn send_parts(
    sender: &UnixStream,
    descriptors: &[BorrowedFd<'_>],
    parts: usize,
) -> rustix::io::Result<usize> {
    let mut space = vec![
        MaybeUninit::<u8>::uninit();
        rustix::cmsg_space!(ScmRights(descriptors.len())) + parts * 64
    ];
    let mut control = SendAncillaryBuffer::new(&mut space);
    for part in descriptors.chunks(descriptors.len().div_ceil(parts).max(1)) {
        assert!(
            control.push(SendAncillaryMessage::ScmRights(part)),
            "the control buffer holds every part"
        );
    }
    sendmsg(
        sender,
        &[IoSlice::new(b"x")],
        &mut control,
        SendFlags::empty(),
    )
}

/// What one receive of `receiver` took: the bytes, the flags and the descriptors.
fn take_one_message(receiver: &UnixStream) -> (usize, ReturnFlags, Vec<OwnedFd>) {
    let mut data = [0_u8; 1];
    let mut space = vec![MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(ROOM))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let message = recvmsg(
        receiver,
        &mut [IoSliceMut::new(&mut data)],
        &mut control,
        RecvFlags::empty(),
    )
    .expect("inconclusive: the message did not arrive");
    let taken = control
        .drain()
        .filter_map(|message| match message {
            RecvAncillaryMessage::ScmRights(descriptors) => Some(descriptors.collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect();
    (message.bytes, message.flags, taken)
}

/// The most descriptors one message of `parts` control messages carries on this platform: the
/// count before the first that the kernel refuses as invalid. Each trial is received and closed.
/// Any other refusal leaves the question open, which is a failure.
fn largest_message(sender: &UnixStream, receiver: &UnixStream, parts: usize) -> usize {
    let (carried, _kept) = UnixStream::pair().expect("a socket pair to send");
    for count in 1..=ROOM + 1 {
        let descriptors = vec![carried.as_fd(); count];
        match send_parts(sender, &descriptors, parts) {
            Ok(_) => {
                let (bytes, flags, taken) = take_one_message(receiver);
                assert_eq!(bytes, 1, "one byte travels with the descriptors");
                assert!(
                    !flags.contains(ReturnFlags::CTRUNC),
                    "the control data of {count} descriptors was cut short by a buffer of {ROOM}"
                );
                assert_eq!(taken.len(), count, "every descriptor sent arrives");
            }
            Err(error) if error == Errno::INVAL || error == Errno::MSGSIZE => return count - 1,
            Err(error) => panic!("inconclusive: sending {count} descriptors failed with {error}"),
        }
    }
    panic!("the platform carried more than {ROOM} descriptors in one message")
}

/// KR-REQ-12.27: no message the platform carries has more descriptors than the receipt's control
/// buffer holds, so the kernel cannot cut one short.
///
/// This tests the platform and not the product. It sends ever more descriptors in one message,
/// in one control message and in several, until the kernel refuses a count as invalid, and the
/// last count that passed is the limit; each trial is received and closed. Two messages of that
/// size sent before one receive arrive one at a time, whole, and the process holds as many
/// descriptors at the end as it did at the start.
#[test]
fn kr_req_12_27_no_message_carries_more_descriptors_than_the_receipts_buffer_holds() {
    let _turn = turn();
    let _limit = RaisedLimit::raise();
    let (sender, receiver) = pair();
    let before = open_descriptors();
    let mut largest = 0;
    for parts in [1, 3] {
        let limit = largest_message(&sender, &receiver, parts);
        assert!(
            parts > 1 || limit >= 2,
            "{limit} descriptors in one control message: not even the hand-over's own two"
        );
        assert!(
            limit < ROOM,
            "{limit} descriptors in {parts} control messages fill the receipt's buffer of {ROOM}"
        );
        println!("the platform carries at most {limit} descriptors in {parts} control messages");
        largest = largest.max(limit);
    }
    let (carried, kept) = UnixStream::pair().expect("a socket pair to send");
    let descriptors = vec![carried.as_fd(); largest];
    for _ in 0..2 {
        send_parts(&sender, &descriptors, 1).expect("a message of the largest size is sent");
    }
    for round in ["first", "second"] {
        let (bytes, flags, taken) = take_one_message(&receiver);
        assert_eq!(bytes, 1, "the {round} message's byte arrives");
        assert!(
            !flags.contains(ReturnFlags::CTRUNC),
            "the {round} message was cut short"
        );
        assert_eq!(
            taken.len(),
            largest,
            "one receive takes the descriptors of the {round} message only"
        );
    }
    drop(descriptors);
    drop(carried);
    drop(kept);
    assert_eq!(
        open_descriptors(),
        before,
        "every descriptor that arrived was closed"
    );
}

/// KR-REQ-11.26: what a terminal answers on the platform the launcher's first read leans on.
///
/// This tests the platform and not the product, on a terminal pair of the test process. A read of
/// the slave with no minimum returns no bytes when nothing was typed; `poll` on the slave answers
/// that typed input can be read, or answers that it cannot poll a terminal at all, and then the
/// read finds the input; and once the master is closed the slave reads as hung up, or its read
/// fails with an input and output error.
#[test]
fn kr_req_11_26_a_terminal_pair_answers_poll_and_a_read_with_no_minimum_as_the_launcher_expects() {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::fs::{Mode, OFlags};
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    use rustix::termios::{OptionalActions, SpecialCodeIndex, tcgetattr, tcsetattr};

    let _turn = turn();
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("a terminal master");
    grantpt(&master).expect("the slave is granted");
    unlockpt(&master).expect("the slave is unlocked");
    let name = ptsname(&master, Vec::new()).expect("the slave's name");
    let slave = rustix::fs::open(
        name.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY,
        Mode::empty(),
    )
    .expect("the slave opens");
    let mut modes = tcgetattr(&slave).expect("the slave's modes");
    modes.make_raw();
    modes.special_codes[SpecialCodeIndex::VMIN] = 0;
    modes.special_codes[SpecialCodeIndex::VTIME] = 0;
    tcsetattr(&slave, OptionalActions::Now, &modes).expect("the slave's modes are set");

    let mut byte = [0_u8; 1];
    assert_eq!(
        rustix::io::read(&slave, &mut byte).expect("a read of no input"),
        0,
        "a read with no minimum returns no bytes when nothing was typed"
    );

    rustix::io::write(&master, b"a").expect("a byte is typed");
    let mut watched = [PollFd::new(&slave, PollFlags::IN)];
    let waited = Timespec {
        tv_sec: 5,
        tv_nsec: 0,
    };
    poll(&mut watched, Some(&waited)).expect("poll answers");
    let answer = watched[0].revents();
    println!("poll on the slave answered {answer:?} for typed input");
    if !answer.contains(PollFlags::NVAL) {
        assert!(
            answer.contains(PollFlags::IN),
            "poll on the slave answered {answer:?} for typed input"
        );
    }
    until(
        || rustix::io::read(&slave, &mut byte).is_ok_and(|read| read == 1),
        BOUND,
        "the typed byte is read from the slave",
    );
    assert_eq!(&byte, b"a", "the byte read is the byte typed");

    drop(master);
    let mut watched = [PollFd::new(&slave, PollFlags::IN)];
    poll(&mut watched, Some(&waited)).expect("poll answers after the master is closed");
    let answer = watched[0].revents();
    let read = rustix::io::read(&slave, &mut byte);
    println!("after the master closed, poll answered {answer:?} and a read answered {read:?}");
    assert!(
        answer.contains(PollFlags::HUP) || read == Err(Errno::IO),
        "after the master closed, poll answered {answer:?} and a read answered {read:?}"
    );
}

/// A connection the worker receives on, and the launcher's end of it.
fn connection() -> (UnixStream, tokio::net::UnixStream) {
    let (launcher, worker) = pair();
    let worker =
        tokio::net::UnixStream::from_std(worker).expect("the worker's end joins the runtime");
    (launcher, worker)
}

/// A descriptor to hand over, and what the sender keeps to see that it has ended.
enum Witness {
    /// The other end of a stream socket: it reads end of file once every copy is closed.
    Peer(UnixStream),
    /// The write end of a pipe: a write fails once every read end is closed.
    Writer(std::io::PipeWriter),
    /// The read end of a pipe: it reads end of file once every write end is closed.
    Reader(std::io::PipeReader),
    /// Nothing: the process's count of descriptors is the witness.
    Count,
}

impl Witness {
    fn ended(&mut self) -> bool {
        let mut byte = [0_u8; 1];
        match self {
            Self::Peer(peer) => peer.read(&mut byte).is_ok_and(|read| read == 0),
            Self::Writer(writer) => rustix::io::write(&*writer, b"x") == Err(Errno::PIPE),
            Self::Reader(reader) => reader.read(&mut byte).is_ok_and(|read| read == 0),
            Self::Count => true,
        }
    }
}

/// A stream socket to hand over.
fn stream_socket() -> (OwnedFd, Witness) {
    let (handed, kept) = UnixStream::pair().expect("a socket pair");
    kept.set_nonblocking(true).expect("non-blocking");
    (handed.into(), Witness::Peer(kept))
}

/// A datagram socket to hand over.
fn datagram_socket() -> (OwnedFd, Witness) {
    let (handed, _kept) = std::os::unix::net::UnixDatagram::pair().expect("a datagram pair");
    (handed.into(), Witness::Count)
}

/// A stream socket of the Internet family to hand over. It is never bound or connected, so the case
/// needs no network.
fn internet_stream_socket() -> (OwnedFd, Witness) {
    let socket = rustix::net::socket(
        rustix::net::AddressFamily::INET,
        rustix::net::SocketType::STREAM,
        None,
    )
    .expect("a stream socket of the Internet family");
    (socket, Witness::Count)
}

/// A device opened for reading to hand over: readable, and no pipe.
fn device_read_only() -> (OwnedFd, Witness) {
    let device = std::fs::File::open("/dev/null").expect("the null device opens for reading");
    (device.into(), Witness::Count)
}

/// The read end of a pipe to hand over.
fn pipe_read_end() -> (OwnedFd, Witness) {
    let (reader, writer) = std::io::pipe().expect("a pipe");
    (reader.into(), Witness::Writer(writer))
}

/// The write end of a pipe to hand over.
fn pipe_write_end() -> (OwnedFd, Witness) {
    let (reader, writer) = std::io::pipe().expect("a pipe");
    rustix::fs::fcntl_setfl(&reader, rustix::fs::OFlags::NONBLOCK).expect("non-blocking");
    (writer.into(), Witness::Reader(reader))
}

/// Hands `set` over in one message and closes the sender's own copies, as the launcher does, so
/// that what is left of each descriptor is the copy in the message.
fn hand_over(sender: &UnixStream, set: Vec<(OwnedFd, Witness)>) -> Vec<Witness> {
    let (handed, witnesses): (Vec<_>, Vec<_>) = set.into_iter().unzip();
    let borrowed: Vec<_> = handed.iter().map(AsFd::as_fd).collect();
    send_parts(sender, &borrowed, 1).expect("the hand-over is sent");
    drop(handed);
    witnesses
}

/// The two descriptors a launcher hands over.
fn good_set() -> Vec<(OwnedFd, Witness)> {
    vec![stream_socket(), pipe_read_end()]
}

/// How long a refused hand-over's descriptors may take to be closed.
fn every_end_is_seen(witnesses: &mut [Witness], what: &str) {
    until(|| witnesses.iter_mut().all(Witness::ended), BOUND, what);
}

/// KR-REQ-12.27: the receipt reads the largest message the platform carries without the kernel
/// cutting it short, closes what it took, and leaves the process with the descriptors it had.
///
/// A message of the right two descriptors is accepted first, so that a receipt that reads nothing
/// does not pass for one that refuses what it should.
#[test]
fn kr_req_12_27_the_receipt_reads_the_largest_message_and_closes_what_it_took() {
    let _turn = turn();
    let _limit = RaisedLimit::raise();
    run(async {
        let (launcher, worker) = connection();
        let helper = helper();
        let deadline = tokio::time::Instant::now() + BOUND;
        let mut good = hand_over(&launcher, good_set());
        let received =
            receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM)
                .await
                .expect("the right two descriptors are accepted");
        drop(received);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let (scratch_sender, scratch_receiver) = pair();
        let largest = largest_message(&scratch_sender, &scratch_receiver, 1);
        let (carried, _kept) = UnixStream::pair().expect("a socket pair to send");
        let before = open_descriptors();
        send_parts(&launcher, &vec![carried.as_fd(); largest], 1)
            .expect("the largest message is sent");
        let refused =
            receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM).await;
        assert_eq!(
            refused.err(),
            Some(Refusal::Count),
            "{largest} descriptors are a refusal for their count, not for a cut message"
        );
        until(
            || open_descriptors() == before,
            BOUND,
            "every descriptor of the largest message is closed",
        );
    });
}

/// KR-REQ-12.27: three descriptors are refused for their count, and every one is closed.
///
/// The receiving socket stays open while the witnesses are read, because a closed socket closes
/// the descriptors still in flight and would make the refusal look like the receipt's work.
#[test]
fn kr_req_12_27_a_message_of_three_descriptors_is_refused_and_every_one_is_closed() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let helper = helper();
        let deadline = tokio::time::Instant::now() + BOUND;
        let mut good = hand_over(&launcher, good_set());
        let accepted =
            receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM)
                .await
                .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let mut witnesses = hand_over(
            &launcher,
            vec![stream_socket(), stream_socket(), stream_socket()],
        );
        let refused =
            receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM).await;
        assert_eq!(
            refused.err(),
            Some(Refusal::Count),
            "three descriptors are refused for their count"
        );
        every_end_is_seen(
            &mut witnesses,
            "every descriptor of the refused message is closed",
        );
    });
}

/// KR-REQ-12.27: a datagram socket in the stream's place and a read end in the pipe's are refused
/// for their kind, and both are closed.
///
/// A datagram socket has no end-of-file witness, so its witness is the process's count of
/// descriptors, equal before the message is read and after the refusal.
#[test]
fn kr_req_12_27_a_datagram_socket_is_refused_for_its_kind_and_closed() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let helper = helper();
        let deadline = tokio::time::Instant::now() + BOUND;
        let mut good = hand_over(&launcher, good_set());
        let accepted =
            receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM)
                .await
                .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let mut witnesses = hand_over(&launcher, vec![datagram_socket(), pipe_read_end()]);
        let before = open_descriptors();
        let refused =
            receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM).await;
        assert_eq!(
            refused.err(),
            Some(Refusal::Kind),
            "a datagram socket is not the agent's stream"
        );
        every_end_is_seen(
            &mut witnesses,
            "the pipe's read end of the refused message is closed",
        );
        until(
            || open_descriptors() == before,
            BOUND,
            "the datagram socket of the refused message is closed",
        );
    });
}

/// Hands `set` over and receives it with a helper that has a room count of its own, answering the
/// refusal the receipt gave and what the process held before and after.
async fn refused_set(
    launcher: &UnixStream,
    worker: &tokio::net::UnixStream,
    helper: &Helper,
    set: Vec<(OwnedFd, Witness)>,
) -> (Option<Refusal>, Vec<Witness>, usize) {
    let witnesses = hand_over(launcher, set);
    let before = open_descriptors();
    let refused = receive_descriptors(
        worker,
        helper,
        tokio::time::Instant::now() + BOUND,
        kr_worker::testing::RIGHTS_ROOM,
    )
    .await;
    (refused.err(), witnesses, before)
}

/// KR-REQ-12.27: a stream socket with a pipe's write end in the pipe's place is refused for its
/// kind, and both are closed.
///
/// The right two descriptors are accepted first, so that a receipt that refuses everything does not
/// pass.
#[test]
fn kr_req_12_27_a_pipes_write_end_is_refused_for_its_kind_and_closed() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let helper = helper();
        let mut good = hand_over(&launcher, good_set());
        let accepted = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + BOUND,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let (refused, mut witnesses, _) = refused_set(
            &launcher,
            &worker,
            &helper,
            vec![stream_socket(), pipe_write_end()],
        )
        .await;
        assert_eq!(
            refused,
            Some(Refusal::Kind),
            "a pipe's write end is not the read end of a pipe"
        );
        every_end_is_seen(
            &mut witnesses,
            "both descriptors of the refused message are closed",
        );
    });
}

/// KR-REQ-12.27: a stream socket with a device opened for reading in the pipe's place is refused for
/// its kind, and both are closed: reading is not enough, the descriptor has to be a pipe.
#[test]
fn kr_req_12_27_a_device_in_the_pipes_place_is_refused_for_its_kind_and_closed() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let helper = helper();
        let mut good = hand_over(&launcher, good_set());
        let accepted = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + BOUND,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let (refused, mut witnesses, before) = refused_set(
            &launcher,
            &worker,
            &helper,
            vec![stream_socket(), device_read_only()],
        )
        .await;
        assert_eq!(
            refused,
            Some(Refusal::Kind),
            "a device opened for reading is not the read end of a pipe"
        );
        every_end_is_seen(
            &mut witnesses,
            "the stream of the refused message is closed",
        );
        until(
            || open_descriptors() == before,
            BOUND,
            "the device of the refused message is closed",
        );
    });
}

/// KR-REQ-12.27: a stream socket of another family, in the stream's place, is refused for its kind,
/// and both descriptors are closed.
#[test]
fn kr_req_12_27_a_stream_socket_of_another_family_is_refused_for_its_kind_and_closed() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let helper = helper();
        let mut good = hand_over(&launcher, good_set());
        let accepted = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + BOUND,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let (refused, mut witnesses, before) = refused_set(
            &launcher,
            &worker,
            &helper,
            vec![internet_stream_socket(), pipe_read_end()],
        )
        .await;
        assert_eq!(
            refused,
            Some(Refusal::Kind),
            "a stream socket of the Internet family is not the agent's stream"
        );
        every_end_is_seen(
            &mut witnesses,
            "the pipe's read end of the refused message is closed",
        );
        until(
            || open_descriptors() == before,
            BOUND,
            "the Internet socket of the refused message is closed",
        );
    });
}

/// KR-REQ-12.27: the descriptors of an accepted hand-over come in the order the launcher sends them:
/// the stream first, then the pipe's read end.
#[test]
fn kr_req_12_27_the_accepted_pair_is_the_stream_and_then_the_pipes_read_end() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let helper = helper();
        let mut witnesses = hand_over(&launcher, good_set());
        let accepted = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + BOUND,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("the right two descriptors are accepted");
        let (stream, pipe) = accepted.into_parts();
        let kind = |descriptor: &OwnedFd| {
            rustix::fs::FileType::from_raw_mode(
                rustix::fs::fstat(descriptor)
                    .expect("the descriptor is open")
                    .st_mode,
            )
        };
        assert_eq!(
            kind(&stream),
            rustix::fs::FileType::Socket,
            "the first descriptor is not the stream"
        );
        assert_eq!(
            kind(&pipe),
            rustix::fs::FileType::Fifo,
            "the second descriptor is not the pipe"
        );
        drop((stream, pipe));
        every_end_is_seen(
            &mut witnesses,
            "the accepted descriptors are closed with the receipt's answer",
        );
    });
}

/// KR-REQ-12.27: a connection that stays silent is refused for its deadline, the room goes back, and
/// the connection is still there for a message that comes later.
///
/// The right two descriptors are accepted first, so that a receipt that refuses everything does not
/// pass. A message is sent a second and a half after the receipt starts, and the receipt's deadline
/// is a tenth of a second: a receipt with a deadline refuses at once and says so, and one that has
/// none waits for the message and refuses, if at all, a second and a half late. The case measures
/// how long the receipt took and has no timer of its own around it.
#[test]
fn kr_req_12_27_a_silent_connection_is_refused_at_the_deadline_and_its_room_goes_back() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let rooms = Rooms::new(HELPER_ROOM);
        let helper = Helper::new(&rooms);
        let mut good = hand_over(&launcher, good_set());
        let accepted = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + BOUND,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let sender = launcher.try_clone().expect("the launcher's end is cloned");
        let sending = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            hand_over(&sender, good_set())
        });
        let started = std::time::Instant::now();
        let refused = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + Duration::from_millis(100),
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await;
        let waited = started.elapsed();
        assert_eq!(
            refused.err(),
            Some(Refusal::Deadline),
            "a silent connection was not refused for its deadline"
        );
        assert!(
            waited < Duration::from_millis(1000),
            "a receipt with a deadline of a tenth of a second waited {waited:?}"
        );
        assert_eq!(rooms.free(), HELPER_ROOM, "a refusal kept its room");

        let mut later = sending
            .join()
            .expect("the thread that sends the late message");
        let accepted = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + BOUND,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("a message that comes after the refusal is received");
        drop(accepted);
        every_end_is_seen(
            &mut later,
            "the accepted descriptors are closed with the receipt's answer",
        );
    });
}

/// KR-REQ-12.27: a connection whose peer has closed is refused as closed, and the room goes back.
///
/// The right two descriptors are accepted first, so that a receipt that refuses everything does not
/// pass.
#[test]
fn kr_req_12_27_a_closed_connection_is_refused_as_closed_and_its_room_goes_back() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let rooms = Rooms::new(HELPER_ROOM);
        let helper = Helper::new(&rooms);
        let mut good = hand_over(&launcher, good_set());
        let accepted = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + BOUND,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        drop(launcher);
        let refused = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + BOUND,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await;
        assert_eq!(
            refused.err(),
            Some(Refusal::Closed),
            "a connection that ended before a message came was not refused as closed"
        );
        assert_eq!(rooms.free(), HELPER_ROOM, "a refusal kept its room");
    });
}

/// KR-REQ-12.27: a message with more descriptors than a control buffer sized for one holds is
/// refused as cut short, and every one is closed: the kernel closes the ones it did not install,
/// and the receipt the ones it did.
///
/// The size that `rustix::cmsg_space!` gives for one descriptor includes the padding that aligns
/// the control header, so the buffer is 32 bytes, and the kernel fits at most four descriptors in
/// it: a header of 16 bytes, then four bytes for each. Two or three descriptors are no cut message
/// there, and the case sends five.
///
/// Linux only: its kernel closes what it did not install, so a short buffer is safe there.
#[cfg(target_os = "linux")]
#[test]
fn kr_req_12_27_a_control_buffer_too_small_for_the_message_is_refused_and_both_are_closed() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let helper = helper();
        let deadline = tokio::time::Instant::now() + BOUND;
        let mut good = hand_over(&launcher, good_set());
        let accepted =
            receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM)
                .await
                .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let mut cut = good_set();
        for _ in 0..3 {
            cut.push(stream_socket());
        }
        let mut witnesses = hand_over(&launcher, cut);
        let refused = receive_descriptors(&worker, &helper, deadline, 1).await;
        assert_eq!(
            refused.err(),
            Some(Refusal::Truncated),
            "a control buffer sized for one descriptor cuts a message of five short"
        );
        every_end_is_seen(
            &mut witnesses,
            "every descriptor of the cut message is closed",
        );
    });
}

/// KR-REQ-11.26: on Linux the receipt's descriptors are marked close-on-exec as they arrive, so
/// no process the worker starts keeps the agent's stream open.
#[cfg(target_os = "linux")]
#[test]
fn kr_req_11_26_the_descriptors_the_receipt_accepts_close_on_exec() {
    use rustix::io::{FdFlags, fcntl_getfd};

    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let helper = helper();
        let deadline = tokio::time::Instant::now() + BOUND;
        let _witnesses = hand_over(&launcher, good_set());
        let (socket, pipe) =
            receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM)
                .await
                .expect("the right two descriptors are accepted")
                .into_parts();
        for (name, descriptor) in [("stream", &socket), ("pipe", &pipe)] {
            assert!(
                fcntl_getfd(descriptor)
                    .expect("the descriptor's flags")
                    .contains(FdFlags::CLOEXEC),
                "the {name} the receipt accepted is not marked close-on-exec"
            );
        }
    });
}

/// A close that waits: where the helper's thread stops with a refused message's descriptors in its
/// hands, and what it saw of them there.
#[derive(Default)]
struct HeldClose {
    state: Mutex<HeldState>,
    changed: Condvar,
}

#[derive(Default)]
struct HeldState {
    arrived: bool,
    open: bool,
    marked: Vec<bool>,
    thread: Option<ThreadId>,
}

impl HeldClose {
    /// Called on the helper's thread before it closes `payload`: records what the descriptors are
    /// like, and waits until the case lets the close go on.
    fn hold(&self, payload: &(dyn Any + Send)) {
        let descriptors = payload
            .downcast_ref::<Vec<OwnedFd>>()
            .expect("what is disposed of is the message's descriptors");
        let marked = descriptors
            .iter()
            .map(|descriptor| {
                rustix::io::fcntl_getfd(descriptor)
                    .is_ok_and(|flags| flags.contains(rustix::io::FdFlags::CLOEXEC))
            })
            .collect();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.marked = marked;
        state.thread = Some(std::thread::current().id());
        state.arrived = true;
        self.changed.notify_all();
        let _ = self
            .changed
            .wait_timeout_while(state, Duration::from_secs(30), |state| !state.open)
            .unwrap_or_else(PoisonError::into_inner);
    }

    fn arrived(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .arrived
    }

    fn release(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .open = true;
        self.changed.notify_all();
    }
}

/// KR-REQ-12.27: a refused message's descriptors are closed by the helper's thread and not by the
/// run's task, and each was marked close-on-exec before its close began.
///
/// The close is held at a seam of the helper. The receipt still returns, the descriptors are all
/// still open while it is held, the room of the refused message stays taken until the close has
/// ended, and they are closed once it is let go.
#[test]
fn kr_req_12_27_a_refused_messages_descriptors_are_closed_by_the_helpers_thread() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let held = Arc::new(HeldClose::default());
        let rooms = Rooms::new(HELPER_ROOM);
        let helper = Helper::with_disposal_seam(&rooms, {
            let held = Arc::clone(&held);
            move |payload| held.hold(payload)
        });
        let deadline = tokio::time::Instant::now() + BOUND;
        let mut good = hand_over(&launcher, good_set());
        let accepted =
            receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM)
                .await
                .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let mut witnesses = hand_over(
            &launcher,
            vec![stream_socket(), pipe_read_end(), pipe_write_end()],
        );
        let refused = tokio::time::timeout(
            BOUND,
            receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM),
        )
        .await
        .expect("the receipt returned while the close was held");
        assert_eq!(refused.err(), Some(Refusal::Count));
        // Nothing here waits: the close is held, so at every moment from the receipt's return until
        // the case lets it go, no descriptor is closed and the message's room is still taken. A
        // receipt that closes them itself, or hands them over and gives the room back, shows here.
        assert!(
            witnesses.iter_mut().all(|witness| !witness.ended()),
            "a descriptor was closed before the helper's close was let go"
        );
        assert_eq!(
            rooms.free(),
            HELPER_ROOM - 1,
            "the room of a refused message went back before its close ended"
        );
        until(
            || held.arrived(),
            BOUND,
            "the close of the refused descriptors began on the helper's thread",
        );
        {
            let state = held.state.lock().unwrap_or_else(PoisonError::into_inner);
            assert_eq!(
                state.marked,
                [true, true, true],
                "a descriptor was not marked close-on-exec"
            );
            assert_ne!(
                state.thread,
                Some(std::thread::current().id()),
                "the close ran on the run's task"
            );
        }
        assert!(
            witnesses.iter_mut().all(|witness| !witness.ended()),
            "a descriptor was closed before the helper's close was let go"
        );
        held.release();
        every_end_is_seen(
            &mut witnesses,
            "every descriptor of the refused message is closed",
        );
    });
}

/// KR-REQ-12.27: a helper whose thread cannot start refuses the hand-over before the message is
/// read, and the descriptors stay in the connection for the kernel to close with it.
#[test]
fn kr_req_12_27_a_helper_whose_thread_cannot_start_refuses_before_the_message_is_read() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let deadline = tokio::time::Instant::now() + BOUND;
        let mut good = hand_over(&launcher, good_set());
        let accepted = receive_descriptors(
            &worker,
            &helper(),
            deadline,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let rooms = Rooms::new(HELPER_ROOM);
        let refusing = Helper::with_failing_start(&rooms);
        let mut witnesses = hand_over(&launcher, good_set());
        let refused = receive_descriptors(
            &worker,
            &refusing,
            deadline,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await;
        assert_eq!(refused.err(), Some(Refusal::NoRoom));
        assert_eq!(rooms.free(), HELPER_ROOM, "a refusal kept a room");
        assert!(
            witnesses.iter_mut().all(|witness| !witness.ended()),
            "the descriptors were taken from the connection"
        );
        drop(worker);
        every_end_is_seen(
            &mut witnesses,
            "the kernel closed the descriptors with the connection",
        );
    });
}

/// KR-REQ-12.27: a disposal queued when the helper's thread fails is never closed by the run's
/// task: the descriptors stay open in the process.
#[test]
fn kr_req_12_27_a_disposal_queued_when_the_thread_fails_is_not_closed_by_the_run() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let deadline = tokio::time::Instant::now() + BOUND;
        let mut good = hand_over(&launcher, good_set());
        let accepted = receive_descriptors(
            &worker,
            &helper(),
            deadline,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("the right two descriptors are accepted");
        drop(accepted);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let fault = ThreadFault::armed();
        let failing = Helper::with_thread_fault(&Rooms::new(HELPER_ROOM), Arc::clone(&fault));
        let mut witnesses = hand_over(
            &launcher,
            vec![stream_socket(), pipe_read_end(), pipe_write_end()],
        );
        let refused =
            receive_descriptors(&worker, &failing, deadline, kr_worker::testing::RIGHTS_ROOM).await;
        assert_eq!(refused.err(), Some(Refusal::Count));
        until(|| fault.fired(), BOUND, "the helper's thread failed");
        drop(failing);
        // The failed thread still holds the helper's state until it has unwound: the fault's count
        // is back to one only after the state has dropped, and what the state does with its queue
        // is done by then.
        until(
            || Arc::strong_count(&fault) == 1,
            BOUND,
            "the failed thread let go of the helper's state",
        );
        assert!(
            witnesses.iter_mut().all(|witness| !witness.ended()),
            "a descriptor of the refused message was closed with no thread to close it"
        );
    });
}

/// KR-REQ-12.27: a message that is readable when the deadline has passed is not read: the receipt
/// refuses for its deadline, gives its room back, takes no descriptor, and the message stays on the
/// connection for a receipt that comes in time.
///
/// A message is accepted first, so that a receipt that reads nothing does not pass for one that
/// refuses at the deadline. The connection is known to be readable before the late receipt starts,
/// because a wait that is ready is polled before its timer.
#[test]
fn kr_req_12_27_a_readable_message_is_not_read_after_the_deadline() {
    let _turn = turn();
    run(async {
        let (launcher, worker) = connection();
        let rooms = Rooms::new(HELPER_ROOM);
        let helper = Helper::new(&rooms);
        let mut good = hand_over(&launcher, good_set());
        let received = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + BOUND,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("the right two descriptors are accepted");
        drop(received);
        every_end_is_seen(
            &mut good,
            "the accepted descriptors are closed with the receipt's answer",
        );

        let mut waiting = hand_over(&launcher, good_set());
        worker.readable().await.expect("the connection is readable");
        let late = tokio::time::Instant::now();
        let refused =
            receive_descriptors(&worker, &helper, late, kr_worker::testing::RIGHTS_ROOM).await;
        assert_eq!(
            refused.err(),
            Some(Refusal::Deadline),
            "a message that was readable after the deadline was read"
        );
        assert_eq!(rooms.free(), HELPER_ROOM, "a refusal kept its room");
        assert!(
            waiting.iter_mut().all(|witness| !witness.ended()),
            "the descriptors of a message that was not read were closed"
        );

        let received = receive_descriptors(
            &worker,
            &helper,
            tokio::time::Instant::now() + BOUND,
            kr_worker::testing::RIGHTS_ROOM,
        )
        .await
        .expect("the message that was not read is still on the connection");
        drop(received);
        every_end_is_seen(
            &mut waiting,
            "the accepted descriptors are closed with the receipt's answer",
        );
    });
}

/// The first frame of a connection, as the worker reads it.
mod first_frame {
    use std::sync::Arc;

    use kr_protocol::gateway::NativeFraming;
    use kr_protocol::ids::{
        ApplicationInstanceId, EnvironmentId, LaunchProfileId, PluginId, SessionId,
    };
    use kr_protocol::scalars::Uuid;
    use kr_worker::broker::attach::Opening;
    use kr_worker::broker::{
        Accepted, Broker, Framing, NativeGateway, NativeLaunch, PeerIdentity, Stream,
    };
    use kr_worker::persistence::JournalHealth;
    use tokio::io::AsyncWriteExt as _;

    /// A directory only its owner can enter, short enough for a socket's path, removed when the
    /// case ends.
    struct Directory(std::path::PathBuf);

    impl Directory {
        fn make() -> Self {
            let name: String = kr_ipc::new_uuid()
                .to_string()
                .chars()
                .filter(char::is_ascii_hexdigit)
                .take(8)
                .collect();
            let directory = std::env::temp_dir().join(format!("kr-t-{name}"));
            kr_ipc::paths::create_private_directory(&directory)
                .expect("a private directory is made");
            Self(directory)
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A gateway bound in `directory`, which has launched nothing.
    fn gateway(directory: &Directory) -> NativeGateway {
        let broker = Arc::new(
            Broker::open(
                None,
                SessionId::new(Uuid::from_bytes([1; 16])),
                JournalHealth::shared(),
            )
            .expect("the broker opens"),
        );
        let launch = NativeLaunch {
            profile_id: LaunchProfileId::new("lp-1").expect("valid"),
            expected_process: None,
            application_instance_id: ApplicationInstanceId::new(Uuid::from_bytes([2; 16])),
            plugin_id: PluginId::new("kalareach/codex").expect("valid"),
            installed_protocol_version: "1".to_owned(),
            framing: Framing::new(NativeFraming::JsonLines),
            site: EnvironmentId::new(Uuid::from_bytes([4; 16])),
            os_user: "agent-user".to_owned(),
        };
        NativeGateway::bind(Arc::clone(&broker), &directory.0, launch).expect("the endpoint binds")
    }

    /// The first frame a launcher writes: its build match, then what it presents.
    pub const FRAME: &str = concat!(
        r#"{"kr_acp":{"wire":1,"release":"0.0.0+0","hello":{"credential":"00","pid":1,"#,
        r#""start":1,"path":"/x"}}}"#,
        "\n"
    );

    /// What the worker makes of a connection whose peer wrote `bytes` and then waited.
    pub fn opened(bytes: &str) -> kr_worker::broker::error::Result<Opening> {
        let directory = Directory::make();
        let peer = PeerIdentity::from_kernel(
            kr_ipc::identity::current_process_start_identity().expect("this process's identity"),
            true,
        );
        super::run(async {
            let gateway = gateway(&directory);
            let (mut launcher, worker) = tokio::net::UnixStream::pair().expect("a socket pair");
            launcher
                .write_all(bytes.as_bytes())
                .await
                .expect("the frame is written");
            let opening = gateway
                .open(Accepted {
                    peer,
                    stream: Stream::Socket(worker),
                })
                .await;
            drop(launcher);
            opening
        })
    }

    /// What the endpoint's own bridge accept did with a connection that reached it and whose peer
    /// wrote `bytes` and then waited.
    pub struct Bridged {
        /// What it said, in words.
        pub said: String,
        /// Whether the peer's end of the connection read end of file at once after the answer: the
        /// accept closed the connection, and did not keep it open.
        pub closed: bool,
    }

    /// Offers the endpoint's bridge accept a connection whose peer wrote `bytes` and then waited.
    pub fn bridged(bytes: &str) -> Bridged {
        let directory = Directory::make();
        super::run(async {
            let gateway = gateway(&directory);
            let mut launcher = tokio::net::UnixStream::connect(gateway.address().for_diagnostics())
                .await
                .expect("the launcher connects to the endpoint");
            launcher
                .write_all(bytes.as_bytes())
                .await
                .expect("the frame is written");
            let answered = tokio::time::timeout(super::BOUND, gateway.accept_bridge()).await;
            let said = match answered {
                Err(_) => "no answer".to_owned(),
                Ok(Ok(_)) => "admitted".to_owned(),
                Ok(Err(error)) => error.to_string(),
            };
            // A plain read of the std socket: it asks the kernel and not the reactor, which has
            // not been polled since the answer. The end of file is there at once when the accept
            // closed its end, and a read of a connection left open would block.
            let mut launcher = launcher.into_std().expect("the launcher's socket");
            let closed = matches!(std::io::Read::read(&mut launcher, &mut [0_u8; 1]), Ok(0));
            Bridged { said, closed }
        })
    }
}

/// KR-REQ-11.26: a launcher's first frame with nothing after it is read and not taken for a
/// bridge's hello or an invocation's.
#[test]
fn kr_req_11_26_a_launchers_first_frame_is_read_as_neither_a_bridge_nor_an_invocation() {
    let _turn = turn();
    let opening = first_frame::opened(first_frame::FRAME);
    assert!(
        matches!(opening, Ok(kr_worker::broker::attach::Opening::Acp(_))),
        "a launcher's first frame with nothing after it did not open as a launcher"
    );
}

/// KR-REQ-11.26: a first frame with a byte after it is refused.
///
/// A clean frame is read first, so that a worker that refuses every such line does not pass for
/// one that refuses the byte.
#[test]
fn kr_req_11_26_a_launchers_first_frame_with_a_byte_after_it_is_refused() {
    let _turn = turn();
    first_frame::opened(first_frame::FRAME)
        .expect("a launcher's first frame with nothing after it is accepted");
    let with_a_byte = format!("{}x", first_frame::FRAME);
    assert!(
        first_frame::opened(&with_a_byte).is_err(),
        "a launcher's first frame with a byte after it was accepted"
    );
}

/// KR-REQ-11.26: the opening of a launcher keeps what the first frame said: the wire version, the
/// release and the hello, each as it was sent.
///
/// The frame opens as a launcher first, so that a worker that answers nothing does not pass.
#[test]
fn kr_req_11_26_a_launchers_opening_keeps_the_wire_the_release_and_the_hello() {
    let _turn = turn();
    let opening = first_frame::opened(first_frame::FRAME)
        .expect("a launcher's first frame with nothing after it is accepted");
    let presented = kr_worker::testing::presented_launcher(&opening);
    assert!(
        presented.is_some(),
        "a launcher's first frame did not open as a launcher"
    );
    let (wire, release, hello) = presented.unwrap_or_default();
    assert_eq!(wire, 1, "the wire version was not kept");
    assert_eq!(
        release.as_deref(),
        Some("0.0.0+0"),
        "the release was not kept"
    );
    assert_eq!(
        hello,
        serde_json::json!({"credential": "00", "pid": 1, "start": 1, "path": "/x"}),
        "the hello was not kept as it was sent"
    );
}

/// KR-REQ-11.26: the endpoint's bridge accept refuses a launcher's connection, says why, and closes
/// the connection, where it would admit a bridge. It does not wait for more from a connection it
/// has no use for, and does not keep it open.
///
/// The same frame opens as a launcher first, and a frame with a byte after it is refused for that
/// byte, so that an accept that refuses everything in the same words does not pass.
#[test]
fn kr_req_11_26_the_bridge_accept_refuses_a_launchers_connection() {
    let _turn = turn();
    first_frame::opened(first_frame::FRAME)
        .expect("a launcher's first frame with nothing after it is accepted");
    let with_a_byte = first_frame::bridged(&format!("{}x", first_frame::FRAME));
    assert!(
        !with_a_byte.said.contains("presents a launcher"),
        "a frame with a byte after it was refused as a launcher's: {}",
        with_a_byte.said
    );
    let launcher = first_frame::bridged(first_frame::FRAME);
    assert!(
        launcher.said.contains("presents a launcher"),
        "the bridge accept answered {:?} to a launcher's connection",
        launcher.said
    );
    assert!(
        launcher.closed,
        "the bridge accept left a launcher's connection open after it refused it"
    );
}

/// The window between the receipt's read and the last close-on-exec mark: what a start of another
/// thread does while the receipt holds the start lock. Apple only: the lock is a real lock there,
/// and a unit value on Linux, where the kernel marks each descriptor in the read itself.
///
/// The program a case starts is the system shell: it lists the descriptors it holds, says so, and
/// waits for the end of its input for as long as the shell's own bound allows.
#[cfg(target_vendor = "apple")]
mod window {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use kr_protocol::scalars::Digest256;
    use kr_worker::broker::server::{Server, ServerSpec};
    use kr_worker::testing::{
        CreationSeams, HELPER_ROOM, Helper, Pause, Refusal, Rooms, arm_receipt_pause,
        install_creation_seams, receive_descriptors, start_lock_busy,
    };
    use sha2::{Digest as _, Sha256};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    use super::{
        BOUND, HeldClose, connection, good_set, hand_over, pipe_read_end, pipe_write_end,
        stream_socket, turn, until,
    };

    /// How long the thread of a case that lets the receipt go waits for the start to be seen
    /// waiting, or to be seen creating its process, before it lets the receipt go either way.
    const RELEASE_MAX: Duration = Duration::from_secs(3);

    /// How long a fixture's runtime gives its blocking tasks when it ends.
    const GUARD_WAIT: Duration = Duration::from_secs(5);

    /// The program: lists the descriptors from 3 up that it holds, says `end`, and waits for the end
    /// of its input for at most a minute.
    const REPORT: &str = "n=3; while [ $n -lt 1024 ]; do [ -e /dev/fd/$n ] && echo \"fd $n\"; \
                          n=$((n+1)); done; echo end; read -t 60 line; exit 0";

    /// A runtime of two workers that the case owns and ends in bounded time.
    struct Fixture {
        runtime: Option<tokio::runtime::Runtime>,
    }

    impl Fixture {
        fn new() -> Self {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("a runtime");
            Self {
                runtime: Some(runtime),
            }
        }

        fn block_on<T>(&self, future: impl std::future::Future<Output = T>) -> T {
            self.runtime.as_ref().expect("the runtime").block_on(future)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some(runtime) = self.runtime.take() {
                runtime.shutdown_timeout(GUARD_WAIT);
            }
        }
    }

    /// Starts the program through `Server::start`, and answers the descriptors it listed.
    async fn started_and_listed(directory: &Path) -> Vec<u32> {
        let executable = shell();
        let digest = Digest256::from_bytes(
            Sha256::digest(std::fs::read(&executable).expect("the shell is read")).into(),
        );
        let rooms = Rooms::new(HELPER_ROOM);
        let server = Server::start(
            &ServerSpec {
                executable: &executable,
                digest: &digest,
                arguments: &["-c".to_owned(), REPORT.to_owned()],
                directory,
                presented: &[] as &[(OsString, OsString)],
            },
            tokio::time::Instant::now() + Duration::from_secs(60),
            &rooms,
        )
        .await
        .expect("the program starts");
        let (output, mut input) = server.take_pipes().expect("the program's pipes");
        let mut lines = BufReader::new(output).lines();
        let mut held = Vec::new();
        loop {
            let line = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
                .await
                .expect("the program answered in time")
                .expect("the program's output is read")
                .expect("the program said `end`");
            if line == "end" {
                break;
            }
            let number = line.strip_prefix("fd ").expect("a descriptor line");
            held.push(number.parse().expect("a descriptor number"));
        }
        // The program waits for the end of its input, and ends with it.
        input.shutdown().await.expect("the input closes");
        held
    }

    /// The shell, by the path the system gives its file.
    fn shell() -> PathBuf {
        std::fs::canonicalize("/bin/sh").expect("the shell's path")
    }

    /// What one run saw. The case that ran it says what each observation must be.
    struct Seen {
        /// Whether a start created its process while the receipt held the start lock.
        created: bool,
        /// Whether a start was seen waiting for the lock while the receipt held it.
        waiting: bool,
        /// Why the message was refused, or `None` when it was received.
        answer: Option<Refusal>,
        /// The descriptors of the message that the started program held.
        leaked: Vec<u32>,
    }

    /// One run: a message is sent and received while the receipt is held after its read, a start of
    /// a program is made meanwhile, and the program lists what it holds once the receipt is let go.
    ///
    /// A good message is received first, with nothing held, so that a receipt that reads nothing
    /// does not pass for one that holds the lock.
    fn run_window(refused: bool) -> Seen {
        let _turn = turn();
        let directory = tempfile::tempdir().expect("a directory");
        let baseline = kr_ipc::testing::descriptors_a_started_program_holds();
        let fixture = Fixture::new();
        fixture.block_on(async {
            let (launcher, worker) = connection();
            let worker = Arc::new(worker);
            let rooms = Rooms::new(HELPER_ROOM);
            let held_close = Arc::new(HeldClose::default());
            let helper = Arc::new(if refused {
                let held_close = Arc::clone(&held_close);
                Helper::with_disposal_seam(&rooms, move |payload| held_close.hold(payload))
            } else {
                Helper::new(&rooms)
            });
            let deadline = tokio::time::Instant::now() + BOUND * 4;
            // The message of the right two descriptors is accepted, with nothing held.
            let mut good = hand_over(&launcher, good_set());
            let accepted =
                receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM)
                    .await
                    .expect("the right two descriptors are accepted");
            drop(accepted);
            super::every_end_is_seen(&mut good, "the accepted descriptors are closed");

            // The receipt is held after its read, inside the lock, and so is every creation of the
            // program until the case lets it go.
            let receipt_pause = Pause::new();
            let _let_receipt_go = receipt_pause.releasing();
            let _armed = arm_receipt_pause(Arc::clone(&receipt_pause));
            let creation = Pause::new();
            let _let_creation_go = creation.releasing();
            let _seams = install_creation_seams(
                &shell(),
                CreationSeams {
                    before_spawn: Some(Arc::clone(&creation)),
                    before_identity: None,
                },
            );
            let message = if refused {
                vec![stream_socket(), pipe_read_end(), pipe_write_end()]
            } else {
                good_set()
            };
            let mut witnesses = hand_over(&launcher, message);
            let busy_before = start_lock_busy();
            let receipt = tokio::spawn({
                let worker = Arc::clone(&worker);
                let helper = Arc::clone(&helper);
                async move {
                    receive_descriptors(&worker, &helper, deadline, kr_worker::testing::RIGHTS_ROOM)
                        .await
                        .map(drop)
                }
            });
            until(
                || receipt_pause.arrived(),
                BOUND,
                "the receipt is held inside the lock",
            );

            // A plain thread lets the receipt go once the start is seen waiting, or seen creating
            // its process, and either way: a start that does not wait fails the case below, not by
            // waiting for a counter that never moves.
            let releaser = std::thread::spawn({
                let receipt_pause = Arc::clone(&receipt_pause);
                let creation = Arc::clone(&creation);
                move || {
                    let end = Instant::now() + RELEASE_MAX;
                    while Instant::now() < end
                        && start_lock_busy() == busy_before
                        && !creation.arrived()
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let created = creation.arrived();
                    let waiting = start_lock_busy() > busy_before;
                    receipt_pause.release();
                    creation.release();
                    (created, waiting)
                }
            });
            let started = tokio::spawn({
                let directory = directory.path().to_path_buf();
                async move { started_and_listed(&directory).await }
            });
            let (created, waiting) = releaser
                .join()
                .expect("the thread that lets the receipt go");
            let answer = receipt.await.expect("the receipt's task").err();
            if refused {
                until(
                    || held_close.arrived(),
                    BOUND,
                    "the refused descriptors wait on the helper's thread",
                );
            }
            let listed = started.await.expect("the start's task");
            let leaked: Vec<u32> = listed
                .into_iter()
                .filter(|number| !baseline.contains(number))
                .collect();
            held_close.release();
            super::every_end_is_seen(&mut witnesses, "every descriptor of the message is closed");
            Seen {
                created,
                waiting,
                answer,
                leaked,
            }
        })
    }

    /// KR-REQ-11.26: a start of a process that another thread makes waits while the receipt holds
    /// the start lock, and the program it starts afterwards holds no descriptor of the message.
    #[test]
    fn kr_req_11_26_a_start_waits_while_the_receipt_holds_the_lock() {
        let seen = run_window(false);
        assert!(
            !seen.created,
            "a start created its process while the receipt held the start lock"
        );
        assert!(
            seen.waiting,
            "no start was seen waiting for the lock while the receipt held it"
        );
        assert_eq!(
            seen.answer, None,
            "the message was not received as it should have been"
        );
        assert!(
            seen.leaked.is_empty(),
            "the program holds descriptors of the message: {:?}",
            seen.leaked
        );
    }

    /// KR-REQ-11.26: the same for a message that is refused: the descriptors are marked before the
    /// lock is let go, so the program holds none of them while their close waits on the helper.
    #[test]
    fn kr_req_11_26_a_start_waits_while_a_refused_messages_descriptors_are_marked() {
        let seen = run_window(true);
        assert!(
            !seen.created,
            "a start created its process while the receipt held the start lock"
        );
        assert!(
            seen.waiting,
            "no start was seen waiting for the lock while the receipt held it"
        );
        assert_eq!(
            seen.answer,
            Some(Refusal::Count),
            "the message was not refused as it should have been"
        );
        assert!(
            seen.leaked.is_empty(),
            "the program holds descriptors of the message: {:?}",
            seen.leaked
        );
    }
}
