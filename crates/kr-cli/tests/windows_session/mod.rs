//! A real daemon and a real worker on Windows, in a tree of a test's own, and a terminal attached
//! to a session of the worker's.
//!
//! The daemon runs in this process and starts each worker through the environment's scheduled
//! task, so a session's worker is a process of its own outside the test's job, as it is in an
//! installation. A test types into the session's root shell through the terminal it attaches, and
//! reads what the session writes.

#![allow(dead_code)]

use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use kr_ipc::client::LocalClient;
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::ids::BuildId;
use kr_protocol::local::LocalClientKind;
use kr_protocol::scalars::Nullable;

use crate::support::kr;
use crate::teardown;

/// How long a wait for the daemon or the session is given before the test calls it a failure.
pub const LIVENESS_DEADLINE: Duration = Duration::from_secs(120);

/// How long a terminal gives the worker to answer one call it makes beside a wait: a worker that
/// holds its session answers nothing, and the failure's words must still come.
pub const EXCHANGE_DEADLINE: Duration = Duration::from_secs(30);

/// The answer to `exchange`, or the words of why there is none: the worker did not answer `what`
/// within `bound`, or was not asked it. An exchange that is given up is dropped, so a connection
/// that carried one is not asked anything more.
///
/// A bound under one millisecond starts no exchange, and the words say that the worker was not
/// asked. A timeout reads its future before its timer, so an answer that is there when the waiting
/// task runs again beats any bound, zero included, and on a busy machine a worker answers within
/// that time. The timer rounds a deadline up to the next millisecond tick, so a bound of less than
/// a millisecond is not shorter than one.
async fn within<T>(
    bound: Duration,
    what: &str,
    exchange: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    if bound < Duration::from_millis(1) {
        return Err(format!(
            "the worker was not asked {what}, since the bound of {bound:?} leaves no time to \
             answer"
        ));
    }
    tokio::time::timeout(bound, exchange)
        .await
        .map_err(|_| format!("the worker did not answer {what} within {bound:?}"))
}

/// The build identity `kr` and a test present to the daemon.
pub fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// Why a session could not be read from its worker.
#[derive(Debug)]
pub enum WorkerReadError {
    /// The session has no published descriptor that reads and checks: the worker never published
    /// one, or the daemon has withdrawn it (a file that is pending deletion or does not read is
    /// not told from that).
    NoDescriptor,
    /// The connection to the worker could not be made, or ended before the worker had answered: a
    /// socket that failed or a peer that closed, at any step of the exchange. It is what a worker
    /// that ends while it is read looks like from here, and it says nothing of what the worker
    /// would have answered.
    Gone(String),
    /// Anything else: the runtime directory is not read, or the worker, reached, refuses a step,
    /// answers one in a shape that is not the protocol's, names another identity than its
    /// descriptor's, or gives an answer that does not decode.
    Failed(String),
}

/// Whether an error of a connection is the connection failing, as opposed to the peer answering
/// wrongly or this side being refused: a pipe that is not there, a pipe that is broken or reset, a
/// peer that closed, a frame the stream ended in the middle of. A pipe that refuses the connection
/// (access denied, which a live worker's pipe can answer) or stays busy past the deadline is not
/// this: the Windows connect gives a socket error for every failure to open a pipe, and only the
/// kind of the underlying error tells these apart.
fn the_connection_failed(error: &kr_ipc::IpcError) -> bool {
    use std::io::ErrorKind::{
        BrokenPipe, ConnectionAborted, ConnectionReset, NotFound, UnexpectedEof,
    };
    /// ERROR_NO_DATA and ERROR_PIPE_NOT_CONNECTED, which a pipe whose far end has gone gives.
    const PIPE_ENDED: [i32; 2] = [232, 233];
    match error {
        kr_ipc::IpcError::Socket { source, .. } => {
            matches!(
                source.kind(),
                NotFound | BrokenPipe | ConnectionReset | ConnectionAborted | UnexpectedEof
            ) || source
                .raw_os_error()
                .is_some_and(|code| PIPE_ENDED.contains(&code))
        }
        kr_ipc::IpcError::PeerClosed | kr_ipc::IpcError::TruncatedFrame { .. } => true,
        _ => false,
    }
}

/// What an error of `step` of the exchange with a worker says: the connection ending, or the worker
/// answering wrongly.
pub fn at_step(step: &str, error: &kr_ipc::IpcError) -> WorkerReadError {
    let said = format!("{step}: {error:?}");
    if the_connection_failed(error) {
        WorkerReadError::Gone(said)
    } else {
        WorkerReadError::Failed(said)
    }
}

/// The identity of the worker process the session's descriptor names, which the kernel can say is
/// running or gone.
///
/// # Panics
///
/// Panics when the runtime directory is not read or no descriptor of the session is published.
pub fn worker_of(
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: kr_protocol::ids::SessionId,
) -> kr_protocol::identity::ProcessStartIdentity {
    kr_ipc::descriptor::read_all(environment)
        .expect("reads the runtime directory")
        .into_iter()
        .filter_map(|entry| entry.descriptor.ok())
        .find(|descriptor| descriptor.session_id == session_id)
        .expect("the session's descriptor is published")
        .process_start_identity
}

/// Waits until the process the identity names is gone. It fails when it is still there after the
/// liveness deadline, or when the kernel does not say.
///
/// # Panics
///
/// Panics as said.
pub async fn ended(identity: &kr_protocol::identity::ProcessStartIdentity, what: &str) {
    use kr_ipc::identity::{ProcessState, process_state};

    let started = std::time::Instant::now();
    loop {
        match process_state(identity) {
            ProcessState::Ended => return,
            ProcessState::Running => {}
            ProcessState::Unknown { detail } => {
                panic!("the kernel did not say whether {what} {identity:?} is there: {detail}")
            }
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "{what} {identity:?} was still there {:?} later",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits until the session's worker lists attachments of which `wanted` says yes, and returns them
/// in the order they joined. It fails when the worker cannot be read, and when the list is still
/// not one `wanted` accepts at the liveness deadline.
///
/// # Panics
///
/// Panics as said.
pub async fn attachments_until(
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: kr_protocol::ids::SessionId,
    wanted: impl Fn(&[kr_protocol::ids::AttachmentId]) -> bool,
    what: &str,
) -> Vec<kr_protocol::ids::AttachmentId> {
    let started = std::time::Instant::now();
    loop {
        let listed = attachments_of(environment, session_id)
            .await
            .unwrap_or_else(|why| {
                panic!("{what}: the worker is asked for its attachments: {why:?}")
            });
        if wanted(&listed) {
            return listed;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "{what}: the worker lists {listed:?} {:?} later",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// What the session's worker reports of it now: its state, its root shell and its attachments. The
/// worker is reached on a connection of its own, through its descriptor, as a command would. The
/// error says what the read met: a session with no published descriptor, and a connection that
/// could not be made or ended before it was answered (whichever step it ended at), are what a
/// worker that has ended shows; everything else is the worker or its answer being wrong.
pub async fn snapshot_of(
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: kr_protocol::ids::SessionId,
) -> Result<kr_protocol::recovery::EventsSnapshotResult, WorkerReadError> {
    use WorkerReadError::{Failed, NoDescriptor};
    let descriptor = kr_ipc::descriptor::read_all(environment)
        .map_err(|error| Failed(format!("the runtime directory is not read: {error:?}")))?
        .into_iter()
        .filter_map(|entry| entry.descriptor.ok())
        .find(|descriptor| descriptor.session_id == session_id)
        .ok_or(NoDescriptor)?;
    let endpoint = kr_ipc::paths::Endpoint::from_path(&descriptor.endpoint)
        .map_err(|error| Failed(format!("the descriptor's endpoint: {error:?}")))?;
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .map_err(|error| at_step("the connection and its hello", &error))?;
    client
        .verify_worker(&descriptor)
        .await
        .map_err(|error| at_step("the descriptor's challenge", &error))?;
    client
        .request(
            kr_protocol::method::Method::EventsSnapshot,
            &kr_protocol::recovery::EventsSnapshotParams {
                session_id,
                agent_resources_from: Nullable::null(),
            },
        )
        .await
        .map_err(|error| at_step("the snapshot call", &error))?
        .map_err(|error| Failed(format!("the worker refuses the snapshot: {error:?}")))?
        .to_typed()
        .map_err(|error| Failed(format!("the snapshot is not decoded: {error:?}")))
}

/// The session's root shell as its worker reports it now, by the identity it was started under, or
/// nothing when the worker reports none. The error is [`snapshot_of`]'s.
pub async fn root_process_of(
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: kr_protocol::ids::SessionId,
) -> Result<Option<kr_protocol::identity::ProcessStartIdentity>, WorkerReadError> {
    Ok(snapshot_of(environment, session_id)
        .await?
        .session
        .root_process
        .as_ref()
        .cloned())
}

/// The attachments the session's worker lists now, in the order they joined. The error is
/// [`snapshot_of`]'s.
pub async fn attachments_of(
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: kr_protocol::ids::SessionId,
) -> Result<Vec<kr_protocol::ids::AttachmentId>, WorkerReadError> {
    Ok(snapshot_of(environment, session_id)
        .await?
        .attachments
        .iter()
        .map(|attachment| attachment.attachment_id)
        .collect())
}

/// A terminal attached to a real worker's session, holding its keys: what it types reaches the
/// session's root shell, and what the session writes reaches it.
pub struct WorkerTerminal {
    client: LocalClient,
    environment: kr_ipc::paths::EnvironmentPaths,
    target: kr_protocol::envelope::ActionTarget,
    session_id: kr_protocol::ids::SessionId,
    attachment_id: kr_protocol::ids::AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    geometry_epoch: kr_protocol::ids::GeometryEpoch,
    sequence: u64,
    seen: String,
    taken: Taken,
    /// How long each exchange of this terminal with the worker is given.
    exchange_bound: Duration,
}

/// What a terminal has taken from its connection, for the words of a failure.
#[derive(Clone, Debug, Default)]
struct Taken {
    /// The frames by kind: an event's type, or the frame's own kind.
    frames: std::collections::BTreeMap<String, usize>,
    /// The output events whose payload was not an output event.
    undecoded: usize,
    /// The resynchronisation markers the worker sent, each with its reason and the cursors it
    /// named.
    markers: Vec<String>,
    /// The reason of each projection reset the worker sent: the terminal was moved from the
    /// session's output to a projection of its screen, which it does not read.
    projections: Vec<String>,
    /// The first exchange of the terminal with the worker that was refused, not answered in time,
    /// or not started because the terminal's bound is under one millisecond, in words. Once there
    /// is one the terminal asks the worker nothing more: an answer that comes late would be read as
    /// the answer to the next question. Under such a bound the resize, the resubscription and the
    /// snapshot are not started; the typed line and the keys the terminal takes are still sent.
    exchange: Option<String>,
}

impl WorkerTerminal {
    /// Attaches to the session's worker through its own descriptor and endpoint, at the session's
    /// own size, takes the keys and subscribes to what the session writes.
    ///
    /// At the session's size the worker streams the session's output as it is written. A terminal
    /// of another size that holds no geometry of its own is drawn a projection of the screen
    /// instead, which carries none of the session's output events.
    pub async fn attach(
        environment: &kr_ipc::paths::EnvironmentPaths,
        session_id: kr_protocol::ids::SessionId,
        dimensions: kr_protocol::session::Dimensions,
    ) -> Self {
        Self::attach_claiming(environment, session_id, dimensions, false).await
    }

    /// Attaches as [`Self::attach`] does, with a claim to the session's size, which a session that
    /// no terminal has the size of gives to the first that claims it. Panics when the worker does
    /// not make this terminal the owner.
    pub async fn attach_owning_the_size(
        environment: &kr_ipc::paths::EnvironmentPaths,
        session_id: kr_protocol::ids::SessionId,
        dimensions: kr_protocol::session::Dimensions,
    ) -> Self {
        Self::attach_claiming(environment, session_id, dimensions, true).await
    }

    async fn attach_claiming(
        environment: &kr_ipc::paths::EnvironmentPaths,
        session_id: kr_protocol::ids::SessionId,
        dimensions: kr_protocol::session::Dimensions,
        claim_geometry: bool,
    ) -> Self {
        use kr_protocol::attachment::{AttachMode, AttachmentCapability, SessionAttachParams};
        use kr_protocol::envelope::ActionTarget;
        use kr_protocol::ids::ActionId;
        use kr_protocol::method::Method;
        use kr_protocol::scalars::CanonicalSet;

        let descriptor = kr_ipc::descriptor::read_all(environment)
            .expect("reads the runtime directory")
            .into_iter()
            .filter_map(|entry| entry.descriptor.ok())
            .find(|descriptor| descriptor.session_id == session_id)
            .expect("the session's descriptor is published");
        let endpoint =
            kr_ipc::paths::Endpoint::from_path(&descriptor.endpoint).expect("an endpoint");
        let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .expect("reaches the worker");
        client
            .verify_worker(&descriptor)
            .await
            .expect("the worker answers the descriptor's challenge");
        let target = ActionTarget {
            environment_id: descriptor.environment_id,
            session_id: Nullable::some(session_id),
            session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        };
        let mut requested = CanonicalSet::new();
        requested.insert(AttachmentCapability::ObserveTerminal);
        requested.insert(AttachmentCapability::Input);
        // A claim to the session's size is held only by an attachment that was granted the right
        // to it, and the local owner is granted what it asks for.
        if claim_geometry {
            requested.insert(AttachmentCapability::Geometry);
        }
        let attached: kr_protocol::attachment::SessionAttachResult = client
            .mutate(
                Method::SessionAttach,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &SessionAttachParams {
                    session_id,
                    mode: AttachMode::Terminal,
                    claim_geometry,
                    dimensions: Nullable::some(dimensions),
                    terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                    requested,
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the worker attaches the terminal")
            .to_typed()
            .expect("decodes");
        let attachment_id = attached.attachment.attachment_id;
        if claim_geometry {
            assert_eq!(
                attached.geometry.owner,
                Nullable::some(attachment_id),
                "the terminal that claimed the session's size is not its owner: {:?}",
                attached.geometry
            );
        }
        let lease: kr_protocol::input::InputAcquireResult = client
            .mutate(
                Method::InputAcquire,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &kr_protocol::input::InputAcquireParams {
                    session_id,
                    attachment_id,
                    expected_epoch: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the worker hands this terminal the keys")
            .to_typed()
            .expect("decodes");
        let mut streams = CanonicalSet::new();
        streams.insert(kr_protocol::recovery::EventStream::Output);
        // The subscription is the last call: a client holds what arrives while it waits for an
        // answer of its own and gives it back in the order it came, and the screen the terminal is
        // drawn is queued the moment it subscribes.
        client
            .request(
                Method::EventsSubscribe,
                &kr_protocol::recovery::EventsSubscribeParams {
                    session_id,
                    attachment_id,
                    streams,
                    from_cursor: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the worker subscribes the terminal");
        Self {
            client,
            environment: environment.clone(),
            target,
            session_id,
            attachment_id,
            epoch: lease.lease.epoch,
            geometry_epoch: attached.geometry.epoch,
            sequence: 0,
            seen: String::new(),
            taken: Taken::default(),
            exchange_bound: EXCHANGE_DEADLINE,
        }
    }

    /// Gives each exchange this terminal makes with the worker from now on `bound` to be answered.
    /// A worker that holds its session answers nothing, which no case can make a real worker do,
    /// so a bound under one millisecond stands in for it: the resize, the resubscription and the
    /// snapshot are not started, and the words of each say that the worker was not asked, so no
    /// answer can come in time whatever the machine's load. [`Self::type_line`] and
    /// [`Self::take_the_keys`] are not exchanges of this kind and still send.
    pub fn gives_its_exchanges(&mut self, bound: Duration) {
        self.exchange_bound = bound;
    }

    /// Resizes the session to `dimensions`, as the terminal that owns its size. The worker then
    /// tells every terminal subscribed to the session's output that its view is no longer
    /// continuous.
    ///
    /// # Panics
    ///
    /// Panics, with what the worker holds, when the worker refuses or does not answer in time.
    pub async fn resize(&mut self, dimensions: kr_protocol::session::Dimensions) {
        let answer = within(
            self.exchange_bound,
            "the session's resize",
            self.client.mutate(
                kr_protocol::method::Method::TerminalResize,
                kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
                self.target.clone(),
                &kr_protocol::attachment::TerminalResizeParams {
                    attachment_id: self.attachment_id,
                    dimensions,
                    expected_geometry_epoch: self.geometry_epoch,
                },
            ),
        )
        .await;
        let resized = match answer {
            Ok(Ok(Ok(resized))) => resized,
            Ok(Ok(Err(refused))) => panic!(
                "the worker refuses to resize the session for the terminal that owns its size: \
                 {refused:?}"
            ),
            Ok(Err(error)) => panic!("the call to resize the session fails: {error}"),
            Err(words) => panic!("{words}: {}", self.what_the_worker_holds().await),
        };
        let resized: kr_protocol::attachment::GeometryResult = resized.to_typed().expect("decodes");
        self.geometry_epoch = resized.geometry.epoch;
    }

    /// The resynchronisation markers the worker has sent this terminal, each with its reason.
    pub fn markers(&self) -> &[String] {
        &self.taken.markers
    }

    /// Takes the keys again, as a terminal does that finds another attachment has them.
    ///
    /// A command that attaches to the session takes the keys for itself, and they do not come back
    /// when it goes: the attachment that is left asks for them.
    ///
    /// # Panics
    ///
    /// Panics when the worker does not hand this terminal the keys.
    pub async fn take_the_keys(&mut self) {
        use kr_protocol::ids::ActionId;
        use kr_protocol::method::Method;

        let lease: kr_protocol::input::InputAcquireResult = self
            .client
            .mutate(
                Method::InputAcquire,
                ActionId::new(kr_ipc::new_uuid()),
                self.target.clone(),
                &kr_protocol::input::InputAcquireParams {
                    session_id: self.session_id,
                    attachment_id: self.attachment_id,
                    expected_epoch: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the worker hands this terminal the keys again")
            .to_typed()
            .expect("decodes");
        self.epoch = lease.lease.epoch;
        self.sequence = 0;
    }

    /// The attachment this terminal holds.
    pub fn attachment_id(&self) -> kr_protocol::ids::AttachmentId {
        self.attachment_id
    }

    /// Types one line into the session's root shell, ending it with the carriage return the Enter
    /// key sends, which is what the pseudo-console takes as the end of a line.
    pub async fn type_line(&mut self, line: &str) {
        let _: kr_protocol::input::InputWriteResult = self
            .client
            .request(
                kr_protocol::method::Method::InputWrite,
                &kr_protocol::input::InputWriteParams {
                    session_id: self.session_id,
                    attachment_id: self.attachment_id,
                    epoch: self.epoch,
                    sequence: kr_protocol::ids::InputSequence::new(self.sequence),
                    input: kr_protocol::input::InputContent::Bytes {
                        bytes: kr_protocol::scalars::Bytes::new(format!("{line}\r").into_bytes()),
                    },
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the worker takes the line")
            .to_typed()
            .expect("decodes");
        self.sequence += 1;
    }

    /// The end of what the session has written so far, as it wrote it, control sequences included,
    /// for the words of a failure.
    pub fn end_of_what_was_written(&self, how_much: usize) -> &str {
        let mut start = self.seen.len().saturating_sub(how_much);
        while !self.seen.is_char_boundary(start) {
            start += 1;
        }
        &self.seen[start..]
    }

    /// What the session has written so far, with its control sequences and line breaks taken out,
    /// so text the console wrapped or redrew reads as one run.
    pub fn text(&self) -> String {
        let mut plain = String::new();
        let mut characters = self.seen.chars().peekable();
        while let Some(character) = characters.next() {
            match character {
                '\u{1b}' => {
                    // A control sequence: ESC, then `[` and parameters up to a final letter, or `]`
                    // up to BEL or ST, or one character.
                    match characters.next() {
                        Some('[') => {
                            for next in characters.by_ref() {
                                if next.is_ascii_alphabetic() || next == '~' {
                                    break;
                                }
                            }
                        }
                        Some(']') => {
                            while let Some(next) = characters.next() {
                                if next == '\u{7}' {
                                    break;
                                }
                                if next == '\u{1b}' && characters.peek() == Some(&'\\') {
                                    characters.next();
                                    break;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                '\r' | '\n' => {}
                other if other.is_control() => {}
                other => plain.push(other),
            }
        }
        plain
    }

    /// Reads what the session writes for up to `how_long`, so that [`Self::text`] is current.
    pub async fn watch(&mut self, how_long: Duration) {
        let deadline = tokio::time::Instant::now() + how_long;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return;
            }
            match tokio::time::timeout(remaining, self.client.recv()).await {
                Ok(Ok(frame)) => self.take(frame).await,
                Ok(Err(_)) | Err(_) => return,
            }
        }
    }

    /// Takes one frame from the connection: the session's output is added to what was seen, every
    /// frame is counted by kind, and a resynchronisation marker is answered.
    ///
    /// The worker sends a terminal one marker when its view of the session is no longer continuous
    /// (the session's size changed, or the screen was replaced), and then nothing more until the
    /// terminal subscribes again, which is how the attach command answers it too.
    async fn take(&mut self, frame: kr_protocol::envelope::ControlFrame) {
        use kr_protocol::envelope::ControlFrame;

        let kind = match &frame {
            ControlFrame::Notification(notification) => notification.event_type.as_str().to_owned(),
            ControlFrame::Response(_) => "response".to_owned(),
            _ => "other frame".to_owned(),
        };
        *self.taken.frames.entry(kind).or_default() += 1;
        let ControlFrame::Notification(notification) = frame else {
            return;
        };
        match notification.event_type.as_str() {
            "session.output" => {
                let Ok(event) = notification
                    .payload
                    .to_typed::<kr_protocol::recovery::OutputEvent>()
                else {
                    self.taken.undecoded += 1;
                    return;
                };
                self.seen
                    .push_str(&String::from_utf8_lossy(event.bytes.as_slice()));
            }
            "session.projection.reset" => {
                self.taken.projections.push(
                    match notification
                        .payload
                        .to_typed::<kr_protocol::projection::ProjectionReset>()
                    {
                        Ok(reset) => reset.reason.as_str().to_owned(),
                        Err(error) => format!("a reset that was not decoded ({error})"),
                    },
                );
            }
            "session.resync" => {
                self.taken.markers.push(
                    match notification
                        .payload
                        .to_typed::<kr_protocol::recovery::ResyncRequired>()
                    {
                        Ok(marker) => format!(
                            "{} (the worker's cursor {}, retained from {})",
                            marker.reason.as_str(),
                            marker.cursor.get(),
                            marker.oldest_retained_cursor.get()
                        ),
                        Err(error) => format!("a marker that was not decoded ({error})"),
                    },
                );
                if self.taken.exchange.is_none() {
                    self.subscribe_again().await;
                }
            }
            _ => {}
        }
    }

    /// Subscribes to the session's output again from where it is now, which asks the worker for a
    /// fresh screen, sent as ordinary output on the same stream.
    ///
    /// A refusal, a failed call, an answer that does not come within the terminal's bound and a
    /// call that the bound gave no time to start are kept in what the terminal has taken, for the
    /// words of the wait that ends because of them.
    async fn subscribe_again(&mut self) {
        let mut streams = kr_protocol::scalars::CanonicalSet::new();
        streams.insert(kr_protocol::recovery::EventStream::Output);
        let params = kr_protocol::recovery::EventsSubscribeParams {
            session_id: self.session_id,
            attachment_id: self.attachment_id,
            streams,
            from_cursor: Nullable::null(),
        };
        let answer = within(
            self.exchange_bound,
            "the terminal's subscription again",
            self.client
                .request(kr_protocol::method::Method::EventsSubscribe, &params),
        )
        .await;
        let failure = match answer {
            Ok(Ok(Ok(_))) => return,
            Ok(Ok(Err(refused))) => {
                format!("the worker refused the terminal's subscription again: {refused:?}")
            }
            Ok(Err(error)) => {
                format!("the call for the terminal's subscription again failed: {error}")
            }
            Err(words) => words,
        };
        self.taken.exchange = Some(failure);
    }

    /// What this terminal took and what the session's worker holds of its output, for the words of
    /// a failure: whether the worker projected the terminal and the reason it presents the terminal
    /// as it does, the frames by kind, the markers with their reasons, and the cursor the worker
    /// has reached. Each call to the worker is given the terminal's bound.
    pub async fn what_the_worker_holds(&self) -> String {
        let projected = if self.taken.projections.is_empty() {
            String::new()
        } else {
            format!(
                "the worker projected this terminal: {}; ",
                self.taken.projections.join(", ")
            )
        };
        let failed = self
            .taken
            .exchange
            .as_ref()
            .map_or_else(String::new, |failure| {
                format!("an exchange with the worker failed: {failure}; ")
            });
        let report = format!(
            "{failed}{projected}this terminal took {:?}; {} output events were not decoded; the \
             worker sent it {} resynchronisation markers: {:?}",
            self.taken.frames,
            self.taken.undecoded,
            self.taken.markers.len(),
            self.taken.markers
        );
        let snapshot = within(
            self.exchange_bound,
            "the snapshot",
            snapshot_of(&self.environment, self.session_id),
        )
        .await;
        match snapshot {
            Ok(Ok(snapshot)) => {
                // The worker reports why it shows an attachment a viewport or a projection, and
                // reports none for one that is given the session's output.
                let reason = snapshot
                    .attachments
                    .iter()
                    .find(|attachment| attachment.attachment_id == self.attachment_id)
                    .and_then(|attachment| attachment.presentation_reason)
                    .map_or(
                        "none reported",
                        kr_protocol::attachment::PresentationReason::as_str,
                    );
                format!(
                    "{report}; this terminal's presentation reason: {reason}; the worker's output \
                     cursor is {} and it retains from {}",
                    snapshot.cursor.get(),
                    snapshot.oldest_retained_cursor.get()
                )
            }
            Ok(Err(error)) => format!("{report}; the worker's snapshot: {error:?}"),
            Err(words) => format!("{report}; {words}"),
        }
    }

    /// Waits until the session has written `pattern`, as [`Self::text`] reads it, and returns it all.
    ///
    /// # Panics
    ///
    /// Panics, naming `what` the case waited for, when the session does not write it in time.
    pub async fn shown(&mut self, pattern: &str, what: &str) -> String {
        match self.written(pattern).await {
            Ok(text) => text,
            Err(why) => panic!("{what}: {why}"),
        }
    }

    /// Waits as [`Self::shown`] does, and says why in an error, with what the worker holds, when
    /// the session does not write `pattern` in time, so that a case can decide on the answer.
    ///
    /// # Errors
    ///
    /// Returns the words of the failure when the deadline passes or the connection ends.
    pub async fn written(&mut self, pattern: &str) -> Result<String, String> {
        self.written_within(pattern, LIVENESS_DEADLINE).await
    }

    /// Waits as [`Self::written`] does, for `how_long` and not the liveness deadline: a case that
    /// shows the words of a wait that is not met gives it as little as it needs.
    ///
    /// # Errors
    ///
    /// Returns the words of the failure when `how_long` passes or the connection ends.
    pub async fn written_within(
        &mut self,
        pattern: &str,
        how_long: Duration,
    ) -> Result<String, String> {
        self.waits_until(&format!("{pattern:?}"), how_long, |terminal| {
            terminal.text().contains(pattern)
        })
        .await?;
        Ok(self.text())
    }

    /// Waits until the worker has sent this terminal a projection of the screen in place of the
    /// session's output, which a terminal that reads only the output never sees the screen of.
    ///
    /// # Errors
    ///
    /// Returns the words of the failure when the deadline passes or the connection ends.
    pub async fn waits_for_projection(&mut self) -> Result<(), String> {
        self.waits_until(
            "the worker to project this terminal",
            LIVENESS_DEADLINE,
            |terminal| {
                terminal
                    .taken
                    .frames
                    .contains_key("session.projection.reset")
            },
        )
        .await
    }

    async fn waits_until(
        &mut self,
        what: &str,
        how_long: Duration,
        done: impl Fn(&Self) -> bool,
    ) -> Result<(), String> {
        let started = tokio::time::Instant::now();
        let deadline = started + how_long;
        while !done(self) {
            // A terminal the worker did not answer is sent nothing more, so waiting on would only
            // wait out the deadline.
            if self.taken.exchange.is_some() {
                return Err(self.words_of_a_wait(what, started.elapsed()).await);
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, self.client.recv()).await {
                Ok(Ok(frame)) => self.take(frame).await,
                Ok(Err(error)) => {
                    return Err(format!(
                        "waited {:?} for {what} and the connection ended ({error}): {}",
                        started.elapsed(),
                        self.text()
                    ));
                }
                Err(_) => return Err(self.words_of_a_wait(what, started.elapsed()).await),
            }
        }
        Ok(())
    }

    /// The words of a wait that ended before it was satisfied: what it waited for and for how long,
    /// what the session wrote, and what the worker holds.
    async fn words_of_a_wait(&self, what: &str, waited: Duration) -> String {
        let held = self.what_the_worker_holds().await;
        format!(
            "waited {waited:?} for {what}; the session wrote {} bytes: {:?}; {held}",
            self.seen.len(),
            self.seen
        )
    }
}

/// A daemon this test hosts for its own tree, on loopback as [`Host`]'s is, starting each worker
/// through the environment's scheduled task: the task's starter creates the worker, so a session's
/// worker is a process of its own outside this test's job.
pub struct WorkerHost {
    pub tree: teardown::Tree,
    /// Straight after the tree, so that it looks once the tree has been removed.
    _gone: TreeGone,
    _task: kr_controller::supervision::windows::testing::TestTask,
    controller: Option<std::sync::Arc<kr_controller::service::Controller>>,
    serving: Vec<tokio::task::JoinHandle<kr_controller::Result<()>>>,
    /// Last, so the programs placed beside this test's executable go once the workers have ended.
    _beside: Option<Beside>,
}

/// A tree with the environment's task registered and the programs a session needs placed on it,
/// and no daemon yet: a test puts what the daemon reads on first start there, and then starts it.
pub struct Prepared {
    pub tree: teardown::Tree,
    task: kr_controller::supervision::windows::testing::TestTask,
    worker: PathBuf,
    beside: Option<Beside>,
}

/// The worker and the forwarder placed beside this test's executable, where the daemon this process
/// hosts looks for the programs of its own release; they are taken away when this ends.
///
/// An installation runs its daemon and its workers from one release, so the forwarder a package's
/// flags name by placeholder is the same path to both. A daemon hosted in a test is the test's own
/// executable, so its release is the directory that executable is in.
struct Beside {
    placed: Vec<PathBuf>,
    /// Held while the programs are there: two cases that placed them at once would replace a
    /// program the other's worker runs.
    _only_one: std::sync::MutexGuard<'static, ()>,
}

/// Held by whoever has programs placed beside this test's executable.
static BESIDE: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Drop for Beside {
    fn drop(&mut self) {
        let mut left = Vec::new();
        for program in &self.placed {
            match std::fs::remove_file(program) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    left.push(format!("{}: {error}", program.display()));
                }
                _ => {}
            }
        }
        if left.is_empty() {
            return;
        }
        eprintln!("PROGRAMS NOT REMOVED: {}", left.join(", "));
        // A case that is already failing is not made to panic twice.
        assert!(
            std::thread::panicking(),
            "the programs placed beside this test are still there, and the next run refuses to \
             start until they are removed: {}",
            left.join(", ")
        );
    }
}

impl Prepared {
    /// Places the tree: its configuration, the environment's task, and beside the worker the
    /// programs it starts (the forwarder a launch goes through and the plugin host), each when the
    /// workspace has built it.
    pub fn new() -> Self {
        Self::placed(false)
    }

    /// As [`Self::new`], with the worker and the forwarder beside this test's executable instead of
    /// in the tree, so that the daemon and the workers it starts name the same forwarder.
    ///
    /// # Panics
    ///
    /// Panics when a program is already there and cannot be replaced.
    pub fn beside_the_test() -> Self {
        Self::placed(true)
    }

    fn placed(beside_the_test: bool) -> Self {
        use kr_controller::supervision::windows::testing::{TestTask, built_binary};

        let tree = teardown::Tree::create();
        let environment = tree.environment();
        let mut document = ConfigurationDocument::empty();
        document.revision = 1;
        document.network.enabled = Nullable::some(true);
        document.network.bind_address = Nullable::some("127.0.0.1:0".to_owned());
        let path = kr_worker::config::document_path(&environment);
        std::fs::create_dir_all(path.parent().expect("the document has a directory"))
            .expect("the state directory");
        kr_ipc::paths::write_owner_only_file(
            &path,
            kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
        )
        .expect("the configuration document");
        let starter = built_binary("kr-controller").unwrap_or_else(|missing| panic!("{missing}"));
        let task = TestTask::register(&environment, &starter)
            .unwrap_or_else(|failure| panic!("the environment's task: {failure}"));
        let (worker, beside) = if beside_the_test {
            let only_one = BESIDE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let directory = std::env::current_exe()
                .expect("this test's executable")
                .parent()
                .expect("a directory")
                .to_path_buf();
            let mut beside = Beside {
                placed: Vec::new(),
                _only_one: only_one,
            };
            for program in ["kr-worker", "kr-hook"] {
                let destination = directory.join(format!("{program}.exe"));
                assert!(
                    !destination.exists(),
                    "{} is there already, left by a run that was stopped; remove it before this \
                     case runs",
                    destination.display()
                );
                // Before the first start, so that a start that fails is cleaned up as well.
                beside.placed.push(destination.clone());
                kr_ipc::testing::place_and_start_once(
                    &built_binary(program).unwrap_or_else(|missing| panic!("{missing}")),
                    &destination,
                    &["--version"],
                );
            }
            (directory.join("kr-worker.exe"), Some(beside))
        } else {
            let worker = tree.root().join("kr-worker.exe");
            kr_ipc::testing::place_and_start_once(
                &built_binary("kr-worker").unwrap_or_else(|missing| panic!("{missing}")),
                &worker,
                &["--version"],
            );
            (worker, None)
        };
        for program in ["kr-hook", "kr-plugin-host"] {
            if let Ok(built) = built_binary(program) {
                kr_ipc::testing::place_and_start_once(
                    &built,
                    &tree.root().join(format!("{program}.exe")),
                    &["--version"],
                );
            }
        }
        Self {
            tree,
            task,
            worker,
            beside,
        }
    }

    /// Starts the daemon on this tree, reading shell packages from `packages` when it is given.
    pub async fn start(self, packages: Option<PathBuf>) -> WorkerHost {
        use kr_controller::service::{Controller, ControllerSetup};

        let Self {
            tree,
            task,
            worker,
            beside,
        } = self;
        let environment = tree.environment();
        let environment_id = environment.environment_id();
        let secrets = environment.secrets_dir();
        let gone = TreeGone(tree.root().to_path_buf());
        let controller = Controller::start(ControllerSetup {
            paths: environment.clone(),
            environment_id,
            identity: Box::new(move || {
                let store = kr_crypto::store::open_store_in(&secrets).expect("a secret store");
                Ok(kr_ipc::verify::ControllerIdentity::open(
                    store.store.as_ref(),
                    environment_id,
                    false,
                )
                .expect("an identity"))
            }),
            secret_store: kr_crypto::store::StoreSelection::File,
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            supervisor: tree.supervisor(Box::new(task.supervisor(&environment))),
            worker_program: worker,
            build_id: build(),
            release: "0".to_owned(),
            shell_packages: packages,
            terminal: Box::new(kr_controller::supervision::NoTerminal),
        })
        .await
        .expect("the daemon starts");
        let rendezvous = kr_ipc::endpoint::Listener::bind(
            &environment.rendezvous_endpoint().expect("an endpoint"),
        )
        .expect("binds the rendezvous");
        let clients = kr_ipc::endpoint::Listener::bind(
            &environment.controller_endpoint().expect("an endpoint"),
        )
        .expect("binds the client endpoint");
        let serving = vec![
            tokio::spawn(std::sync::Arc::clone(&controller).serve_rendezvous(rendezvous)),
            tokio::spawn(std::sync::Arc::clone(&controller).serve_clients(clients)),
        ];
        WorkerHost {
            tree,
            _gone: gone,
            _task: task,
            controller: Some(controller),
            serving,
            _beside: beside,
        }
    }
}

impl WorkerHost {
    /// A supervisor that starts through this host's task, as the daemon's does.
    pub fn task_supervisor(&self) -> kr_controller::supervision::windows::TaskSupervisor {
        self._task.supervisor(&self.tree.environment())
    }

    /// A launch of a headless worker, built from the fields the daemon fills, for a reservation of
    /// its own, to hand to [`Self::task_supervisor`]. The desktop it asks for is named for the
    /// reservation, so a test that holds a desktop of that name is met by the starter that takes
    /// the launch. The worker's directory is the tree's root, as no session of this launch has a
    /// directory of its own, and the program is the tree's worker; a launch that reached a started
    /// worker would need more.
    pub fn headless_launch(&self) -> kr_controller::supervision::WorkerLaunch {
        let environment = self.tree.environment();
        kr_controller::supervision::WorkerLaunch {
            reservation_id: kr_protocol::worker::ReservationId::new(kr_ipc::new_uuid()),
            session_id: kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
            environment_id: environment.environment_id(),
            display_number: kr_protocol::session::DisplayNumber::new(1),
            program: self.tree.root().join("kr-worker.exe"),
            rendezvous: environment
                .rendezvous_endpoint()
                .expect("an endpoint")
                .as_path()
                .to_path_buf(),
            runtime_directory: self.tree.paths().runtime_root().to_path_buf(),
            state_directory: self.tree.paths().state_root().to_path_buf(),
            jobs_directory: environment.jobs_dir(),
            working_directory: self.tree.root().to_path_buf(),
            desktop_environment: Vec::new(),
            profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        }
    }

    pub async fn start() -> Self {
        Prepared::new().start(None).await
    }

    /// The daemon this host runs.
    ///
    /// # Panics
    ///
    /// Panics when the daemon has been dropped.
    pub fn controller(&self) -> std::sync::Arc<kr_controller::service::Controller> {
        std::sync::Arc::clone(self.controller.as_ref().expect("the daemon is running"))
    }

    /// Seeds the catalogue from the generation compiled into this build, as the shipped daemon does
    /// at every start: the bundled agents' packages are installed and admitted.
    ///
    /// # Panics
    ///
    /// Panics when the bundle is not whole.
    pub async fn seed_bundled_agents(&self) {
        // A test build of this program has the tester feature only if its command line names it.
        let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("a whole bundle");
        let outcome = self
            .controller
            .as_ref()
            .expect("the daemon is running")
            .seed_catalogue(&bundle)
            .await;
        eprintln!("the bundled catalogue: {}", outcome.report());
        assert!(outcome.failure.is_none(), "{}", outcome.report());
    }

    /// Runs `kr` against this host's directories, on plain pipes, with `extra` set over the
    /// account's own environment, and returns what it printed and how it ended.
    pub async fn kr(&self, arguments: &[&str], extra: &[(&str, &str)]) -> std::process::Output {
        let runtime_root = self.tree.paths().runtime_root().to_path_buf();
        let state_root = self.tree.paths().state_root().to_path_buf();
        let arguments: Vec<String> = arguments.iter().map(|word| (*word).to_owned()).collect();
        let extra: Vec<(String, String)> = extra
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        tokio::task::spawn_blocking(move || {
            let mut command = std::process::Command::new(kr());
            command
                .args(&arguments)
                .env("KR_RUNTIME_DIR", runtime_root)
                .env("KR_STATE_DIR", state_root)
                .stdin(std::process::Stdio::null());
            for (name, value) in extra {
                command.env(name, value);
            }
            command.output().expect("kr runs")
        })
        .await
        .expect("kr is waited for")
    }

    /// Runs `kr new --invisible --headless` in this host's directory with `arguments` after it,
    /// through this host's daemon, and returns what it printed.
    ///
    /// The session has no desktop of its own: it is a session that is not a window, which is what
    /// most of these tests read, whatever login the account running them has.
    pub async fn kr_new(&self, arguments: &[&str]) -> Created {
        self.kr_new_as(Some("--headless"), arguments).await
    }

    /// Runs `kr new --invisible` with `profile` after it (`--headless`, `--desktop`, or nothing,
    /// which leaves the choice to the host) and `arguments` after that, and returns what it
    /// printed.
    pub async fn kr_new_as(&self, profile: Option<&str>, arguments: &[&str]) -> Created {
        let cwd = self.tree.root().display().to_string();
        let mut words = vec!["--json", "new", "--invisible"];
        words.extend(profile);
        words.extend(["--cwd", &cwd]);
        words.extend_from_slice(arguments);
        let output = self.kr(&words, &[]).await;
        let document = serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null);
        Created { output, document }
    }
}

/// What `kr new` printed and how it ended.
pub struct Created {
    pub output: std::process::Output,
    pub document: serde_json::Value,
}

impl Created {
    /// Whether the session was created.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.output.status.success()
    }

    /// What `kr` said when it did not create one, as the person reads it.
    #[must_use]
    pub fn said(&self) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&self.output.stdout),
            String::from_utf8_lossy(&self.output.stderr)
        )
    }

    /// The session that was created, with its size.
    ///
    /// # Panics
    ///
    /// Panics when no session was created.
    #[must_use]
    pub fn session(
        &self,
    ) -> (
        kr_protocol::ids::SessionId,
        kr_protocol::session::Dimensions,
    ) {
        assert!(self.succeeded(), "kr new: {}", self.said());
        let size = |axis: &str| {
            self.document["dimensions"][axis]
                .as_u64()
                .unwrap_or_else(|| panic!("the session's {axis}: {}", self.document))
        };
        (
            self.document["session_id"]
                .as_str()
                .expect("a session identifier")
                .parse()
                .expect("parses"),
            kr_protocol::session::Dimensions::new(size("columns"), size("rows")),
        )
    }
}

impl Drop for WorkerHost {
    /// Ends the daemon before the tree goes.
    ///
    /// The daemon holds `controller.lock` until the daemon value itself is gone, and that is an open
    /// file that shares nothing: the removal of the folder it is in is refused for as long as it is
    /// held, and the tree would stay in the temporary folder for good. So the tasks that serve are
    /// cancelled, the host lets go of the daemon, and the tree is let go of once the lock can be
    /// taken. A task that still holds a part of the daemon can outlive that, which `TreeGone` looks
    /// at after the tree has gone. The wait needs another thread of the runtime to cancel the
    /// aborted tasks, so a case that holds a host runs on the multi-thread runtime, and the wait
    /// ends at the liveness deadline at the latest.
    fn drop(&mut self) {
        for task in &self.serving {
            task.abort();
        }
        drop(self.controller.take());
        // A case that is already failing is not made to panic twice, and the tree is still let go
        // of below: the fields go after this.
        if let Err(held) = wait_for_the_lock(&self.tree.environment()) {
            assert!(std::thread::panicking(), "{held}");
        }
    }
}

/// Waits until the lock of `environment`'s daemon can be taken, which is when the daemon value is
/// gone, and says what it saw when the liveness deadline passes first.
///
/// The daemon holds `controller.lock` until the daemon value itself is gone, and that is an open
/// file that shares nothing. A host that lets go of its daemon calls this before it removes the
/// tree, so that the removal is not refused for it.
pub fn wait_for_the_lock(environment: &kr_ipc::paths::EnvironmentPaths) -> Result<(), String> {
    let lock = environment.singleton_lock();
    let begun = std::time::Instant::now();
    loop {
        match kr_controller::singleton::SingletonLock::hold(&lock, environment.environment_id()) {
            Ok(held) => {
                drop(held);
                return Ok(());
            }
            Err(kr_controller::error::ControllerError::AlreadyRunning { .. })
                if begun.elapsed() < LIVENESS_DEADLINE =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                return Err(format!(
                    "the daemon still held {} {:?} after it was let go of: {error}",
                    lock.display(),
                    begun.elapsed()
                ));
            }
        }
    }
}

/// What the tree's removal left, looked at once the tree has been dropped; or the removal itself,
/// for a tree that nothing else removes.
///
/// The tree's own removal gives up after a short time of refusals (`REMOVAL_PATIENCE` in kr-ipc's
/// testing module) and only says on the error output what it could not remove, so a tree whose
/// removal stays refused is left in the temporary folder and the case goes on. This removes what is
/// left, again, for as long as the refusal lasts, and fails the case when the folder is still there
/// at the liveness deadline.
///
/// Something that is not the worker may hold a file after the daemon's lock is free: on the Windows
/// test machine a host's drop takes about 33.5 s with this where a closure case itself takes 11 s,
/// the same time after the daemon starts whatever the case did, which fits the daemon's challenge
/// sweep (30 s) holding part of the daemon until its next tick; that is inferred from the times
/// and the code, not measured. The tree's own removal does not wait for that sweep, so this is what
/// waits for it. A case that is failing is left as it
/// is, and so is a tree that was kept on purpose because something it started could not be shown
/// to have ended: that one is said by the tree, with a failure of its own.
pub struct TreeGone(pub PathBuf);

impl Drop for TreeGone {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // The case's own failure is the one that is reported, and a tree the teardown kept on
            // purpose is not removed from under what it started. What is left is said all the same,
            // without a second panic.
            if self.0.exists() {
                let _ = writeln!(
                    std::io::stderr(),
                    "{} is left in the temporary folder, and the case is failing",
                    self.0.display()
                );
            }
            return;
        }
        let begun = std::time::Instant::now();
        loop {
            match std::fs::remove_dir_all(&self.0) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) if begun.elapsed() < LIVENESS_DEADLINE => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => {
                    panic!(
                        "{} is left in the temporary folder, and its removal is refused: {error}",
                        self.0.display()
                    );
                }
            }
        }
    }
}
