//! The world the plugin observation suite shares: a real daemon, a real worker service with a real
//! broker, journal and pseudo-terminal session, a real plugin host started by the daemon, and the
//! worker's own link and pump registering and feeding the components of several bindings.
//!
//! What the world replaces, which a shipped worker gets another way:
//!
//! * the worker's program: this test process is the worker the daemon started, and an empty file
//!   stands in for the worker's program where the daemon looks for the plugin host beside it;
//! * the binding: the test sets the instances, the bindings and their grants and streams, the
//!   installed tables and what the connector spells, the declared actions of a binding that
//!   answers, the decoding trust a binding is given, and the component each ships, where a package
//!   a person installed is bound from the catalogue. Of the calls that set them, `bind_descriptor`,
//!   `grant_streams`, `pin_reading` and `ship_component` exist only under the `testing` feature;
//!   the others are every build's;
//! * the connection: the broker takes a native connection (`open_native_connection`, which exists
//!   only under the `testing` feature) and a dispatch over in-process pipes that the test makes,
//!   where a gateway run admits a launched program's connection and binds the dispatch;
//! * the plugin host's epoch: a start holds it still with `--hold-epoch`, a flag that exists only
//!   under the `testing` feature, so that a loaded machine cannot end a call at its deadline; a
//!   case that needs the host's deadline lets the epoch run;
//! * the upstream: a scripted peer behind the production gateway transport, which records what the
//!   worker writes, answers a request of the native terminal, and sends whatever frame a case asks
//!   it to; and the native terminal at the other end of that transport, which reads every frame
//!   the worker forwards to it, all the time, and writes a request on demand.
//!
//! Between them stand the product's broker, the observation lane, the link and its pump, and the
//! plugin service protocol.
//!
//! The components are `recording`, which keeps an account of what it was offered and returns it as
//! its checkpoint, so that a case reads what a component received through the link's own client;
//! or any other fixture a case names.

#![allow(
    dead_code,
    reason = "each suite that includes this world uses the part of it that it needs"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kr_plugin_service::vocabulary::BindingId;
use kr_protocol::broker::{BrokerGrant, BrokerGrants, DecodingTrust, IntegrationMode};
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::{
    ActionId, ApplicationInstanceId, BrokerBindingId, PendingResourceId, PluginId, PublisherId,
    QuestionId, UpstreamMethod,
};
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, U64, Uuid};
use kr_worker::broker::binder::Streams;
use kr_worker::broker::{
    BrokerTransport, Credential, ManagedProcess, TransportHandle, UpstreamDispatch,
};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

use super::acting::{installed, rich};
use super::{Epoch, Hosted, PATIENCE, Runtime, Wire, component, hosted_running, until, wire};

/// The plugin host's compile gate and the file it makes beside it when a compile is queued behind
/// the closed gate (`COMPILE_GATE` and `COMPILE_GATE_REACHED` in `kr-plugin-runtime`'s
/// `service::host`, which a host built with the `testing` feature reads).
const COMPILE_GATE: &str = "hold-compiles";
const COMPILE_GATE_REACHED: &str = "hold-compiles.reached";

/// The plugin host's decode gate and the file it makes beside it when a component's decode is
/// holding at the gate (`DECODE_GATE` and `DECODE_GATE_REACHED` in `kr-plugin-runtime`'s
/// `runtime::host`, which a host built with the `testing` feature reads).
const DECODE_GATE: &str = "hold-decodes";
const DECODE_GATE_REACHED: &str = "hold-decodes.reached";

/// The instance every binding here observes.
pub fn instance() -> ApplicationInstanceId {
    ApplicationInstanceId::new(Uuid::from_bytes([2; 16]))
}

/// The second instance of the package, for the cases that need one.
pub fn second_instance() -> ApplicationInstanceId {
    ApplicationInstanceId::new(Uuid::from_bytes([3; 16]))
}

/// The package whose table the connection reads.
pub fn package() -> PluginId {
    PluginId::new("kalareach.codex").expect("a plugin identifier")
}

/// Another package, whose bindings are on the same instance and are not offered this connection's
/// frames.
pub fn other_package() -> PluginId {
    PluginId::new("kalareach.other").expect("a plugin identifier")
}

/// The binding made with `number`.
pub fn binding(number: u8) -> BrokerBindingId {
    BrokerBindingId::new(Uuid::from_bytes([100 + number; 16]))
}

/// The runtime's name for it.
pub fn service_id(number: u8) -> BindingId {
    BindingId::new(binding(number).get())
}

/// One binding to make.
#[derive(Clone, Debug)]
pub struct Spec {
    /// Its number, which names it.
    pub number: u8,
    /// The package it runs: the connection's own, or another.
    pub own_package: bool,
    /// The streams its installation lets its component be offered.
    pub streams: Streams,
    /// Whether it holds the `Observation` grant.
    pub observation: bool,
    /// The component it ships, where it ships one.
    pub component: Option<&'static str>,
    /// Whether it holds the approval interpreter's grant and the trust to decode the connector's
    /// approval request.
    pub interpreting: bool,
    /// Whether its package declares an action that answers an approval.
    pub answering: bool,
    /// Whether it is bound to the world's second instance, which has a connection of its own.
    pub second_instance: bool,
}

impl Spec {
    /// A binding of the connection's own package granted both streams, with the recording
    /// component.
    pub fn observer(number: u8) -> Self {
        Self {
            number,
            own_package: true,
            streams: Streams {
                semantic: true,
                terminal: true,
            },
            observation: true,
            component: Some("recording"),
            interpreting: false,
            answering: false,
            second_instance: false,
        }
    }

    /// A binding of the connection's own package that reads the connector's approval request into
    /// an approval a person answers, and ships no component.
    pub fn interpreter(number: u8) -> Self {
        Self {
            number,
            own_package: true,
            streams: Streams {
                semantic: false,
                terminal: false,
            },
            observation: false,
            component: None,
            interpreting: true,
            answering: false,
            second_instance: false,
        }
    }

    /// A binding of the connection's own package that reads the connector's approval request
    /// through the component it ships, and observes nothing.
    pub fn decoder(number: u8, component: &'static str) -> Self {
        Self {
            component: Some(component),
            ..Self::interpreter(number)
        }
    }

    /// The same, granted the connector's own frames only.
    pub fn semantic_only(number: u8) -> Self {
        Self {
            streams: Streams {
                semantic: true,
                terminal: false,
            },
            ..Self::observer(number)
        }
    }

    /// The same, granted the terminal's output only.
    pub fn terminal_only(number: u8) -> Self {
        Self {
            streams: Streams {
                semantic: false,
                terminal: true,
            },
            ..Self::observer(number)
        }
    }

    /// Declaring the action that answers an approval, `approval.answer`.
    #[must_use]
    pub const fn answering(mut self) -> Self {
        self.answering = true;
        self
    }

    /// With another component.
    #[must_use]
    pub const fn shipping(mut self, component: &'static str) -> Self {
        self.component = Some(component);
        self
    }

    /// Bound to the second instance of the package.
    #[must_use]
    pub const fn on_the_second_instance(mut self) -> Self {
        self.second_instance = true;
        self
    }

    /// Of another package.
    #[must_use]
    pub const fn of_another_package(mut self) -> Self {
        self.own_package = false;
        self
    }

    /// Holding the grant and no stream.
    #[must_use]
    pub const fn without_a_stream(mut self) -> Self {
        self.streams = Streams {
            semantic: false,
            terminal: false,
        };
        self
    }
}

/// What a case starts the world with.
#[derive(Clone, Debug)]
pub struct Options {
    /// Whether the plugin host's epoch runs or is held.
    pub epoch: Epoch,
    /// The command the session runs.
    pub shell: String,
    /// The bindings to make.
    pub bindings: Vec<Spec>,
    /// Whether the plugin host queues every compile behind a hold until
    /// [`Observing::let_the_compiles_go`] is called.
    pub holding_compiles: bool,
    /// What the plugin host speaks and writes. Where its writer is open, the world tells the
    /// worker's lane the same, so that the session can replay.
    pub runtime: Runtime,
    /// Whether the connector's table routes the agent's own words at the notification it lists
    /// (`item/updated`), so that the frames of that notification are the words' route's.
    pub routing_the_words: bool,
}

impl Options {
    /// Held epoch, a shell that waits, a shipped runtime, no route of the agent's words, and these
    /// bindings.
    pub fn with(bindings: Vec<Spec>) -> Self {
        Self {
            epoch: Epoch::Held,
            shell: "exec cat".to_owned(),
            bindings,
            holding_compiles: false,
            runtime: Runtime::Shipped,
            routing_the_words: false,
        }
    }
}

/// A decode that the plugin host holds at its gate, as the host says of it: the process that holds
/// it, the binding whose component is deciding, and the native request the component was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldDecode {
    /// The plugin host's process number.
    pub host: u64,
    /// The binding, as the plugin service names it.
    pub binding: String,
    /// The native request identifier, as the upstream spelled it.
    pub request: String,
}

/// What a `recording` component says it was offered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Account {
    /// Times `bind` ran.
    pub binds: u64,
    /// Events observed.
    pub observes: u64,
    /// Snapshots taken.
    pub snapshots: u64,
    /// Restores.
    pub restores: u64,
    /// Checkpoints taken, this read of the account among them.
    pub checkpoints: u64,
    /// The last eight events, oldest first.
    pub seen: Vec<Seen>,
    /// The identifiers of the last thirty-two requests offered, oldest first.
    pub requests: Vec<String>,
}

/// One event a component observed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    /// Where it came from, in the SDK's words.
    pub provenance: String,
    /// The request identifier it carried, or `-`.
    pub request: String,
    /// How many bytes it held.
    pub len: usize,
    /// The digest of its bytes (FNV-1a, 64 bits).
    pub digest: u64,
}

impl Account {
    fn parse(text: &str) -> Self {
        let mut account = Self::default();
        for part in text.split(';') {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            let count = || value.parse::<u64>().unwrap_or(0);
            match key {
                "bind" => account.binds = count(),
                "observe" => account.observes = count(),
                "snapshot" => account.snapshots = count(),
                "restore" => account.restores = count(),
                "checkpoint" => account.checkpoints = count(),
                "seen" => {
                    account.seen = value
                        .split('|')
                        .filter(|item| !item.is_empty())
                        .filter_map(|item| {
                            let mut fields = item.split('/');
                            Some(Seen {
                                provenance: fields.next()?.to_owned(),
                                request: fields.next()?.to_owned(),
                                len: fields.next()?.parse().ok()?,
                                digest: u64::from_str_radix(fields.next()?, 16).ok()?,
                            })
                        })
                        .collect();
                }
                "requests" => {
                    account.requests = value
                        .split('|')
                        .filter(|item| !item.is_empty())
                        .map(str::to_owned)
                        .collect();
                }
                _ => {}
            }
        }
        account
    }
}

/// The digest `recording` computes of an event's bytes.
pub fn digest(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// The native terminal's end of the production transport.
pub struct Terminal {
    lines: Mutex<Vec<String>>,
    arrived: tokio::sync::Notify,
    writes: tokio::sync::Mutex<tokio::io::WriteHalf<Wire>>,
}

impl Terminal {
    /// Every line the worker has forwarded to the terminal, in order.
    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("not poisoned").clone()
    }

    /// How many lines the worker has forwarded to the terminal.
    pub fn count(&self) -> usize {
        self.lines.lock().expect("not poisoned").len()
    }

    /// Writes one frame as the native terminal, which a response to the upstream's request is.
    ///
    /// # Panics
    ///
    /// Panics when the frame cannot be written.
    pub async fn write(&self, frame: &serde_json::Value) {
        self.writes
            .lock()
            .await
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .expect("the terminal writes its frame");
    }

    /// Writes one request of the terminal's own and waits for the reply to it.
    ///
    /// # Panics
    ///
    /// Panics when the reply does not come back.
    pub async fn round_trip(&self, id: u64) {
        let request = format!("{{\"id\":{id},\"method\":\"session/prompt\",\"params\":{{}}}}\n");
        self.writes
            .lock()
            .await
            .write_all(request.as_bytes())
            .await
            .expect("the terminal writes its request");
        let wanted = format!("\"id\":{id},\"result\"");
        until("the reply to the terminal's request", || async {
            self.lines()
                .iter()
                .any(|line| line.contains(&wanted))
                .then_some(())
        })
        .await;
    }
}

/// One instance's connection to the upstream and to the native terminal.
pub struct Connection {
    sender: tokio::sync::mpsc::UnboundedSender<String>,
    /// What the worker forwards to the native terminal.
    pub terminal: Arc<Terminal>,
    /// The frames the worker wrote to the upstream.
    pub written: Arc<Mutex<Vec<String>>>,
    owner: Arc<kr_worker::broker::Duplex>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

/// Pins an instance's table and reading, authenticates its native connection with `credential`, and
/// carries the production transport over two in-process pipes for it.
fn connect(
    hosted: &Hosted,
    instance: ApplicationInstanceId,
    process: &ProcessStartIdentity,
    credential: [u8; 32],
    connection: u64,
    routing_the_words: bool,
) -> Connection {
    let broker = hosted._service.broker();
    broker
        .pin_table(instance, installed(), table(), rich())
        .expect("the installed tables are pinned");
    broker
        .pin_reading(instance, &package(), reading(routing_the_words))
        .expect("the reading is pinned");
    broker
        .open_native_connection(instance, &credential, process, &package(), "1")
        .expect("the native connection is authenticated");
    let (here, there) = wire();
    let (upstream_reads, upstream_writes) = tokio::io::split(here);
    let (client_here, client_there) = wire();
    let (client_reads, client_writes) = tokio::io::split(client_here);
    let (owner, writes) = kr_worker::broker::Duplex::new(
        Arc::clone(broker),
        kr_protocol::ids::GatewayConnectionId::new(connection),
        kr_worker::broker::Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
        upstream_writes,
        client_writes,
        hosted.environment_id,
        "agent-user",
    );
    let carrying = owner.dispatch().expect("it carries operations") as Arc<dyn UpstreamDispatch>;
    // The transport carries the operations of the instance, and the answers to the requests
    // asked on this connection.
    broker.bind_connection_dispatch(
        kr_protocol::ids::GatewayConnectionId::new(connection),
        Arc::clone(&carrying),
    );
    broker
        .bind_dispatch(instance, carrying)
        .expect("the transport is bound");
    let written = Arc::new(Mutex::new(Vec::new()));
    let (sender, injected) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = vec![
        tokio::spawn(upstream(there, Arc::clone(&written), injected)),
        tokio::spawn(writes),
        tokio::spawn({
            let owner = Arc::clone(&owner);
            async move { owner.serve(upstream_reads, true).await }
        }),
        tokio::spawn({
            let owner = Arc::clone(&owner);
            async move { owner.serve(client_reads, false).await }
        }),
    ];
    let (reads, terminal_writes) = tokio::io::split(client_there);
    let terminal = Arc::new(Terminal {
        lines: Mutex::new(Vec::new()),
        arrived: tokio::sync::Notify::new(),
        writes: tokio::sync::Mutex::new(terminal_writes),
    });
    tasks.push(tokio::spawn({
        let terminal = Arc::clone(&terminal);
        async move {
            let mut lines = tokio::io::BufReader::new(reads).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                terminal.lines.lock().expect("not poisoned").push(line);
                terminal.arrived.notify_waiters();
            }
        }
    }));
    Connection {
        sender,
        terminal,
        written,
        owner,
        tasks,
    }
}

/// The world.
pub struct Observing {
    /// What a case sends the worker as the upstream.
    sender: tokio::sync::mpsc::UnboundedSender<String>,
    /// What the worker forwards to the native terminal.
    pub terminal: Arc<Terminal>,
    /// The frames the worker wrote to the upstream.
    pub written: Arc<Mutex<Vec<String>>>,
    _owner: Arc<kr_worker::broker::Duplex>,
    _tasks: Vec<tokio::task::JoinHandle<()>>,
    /// The second instance's connection, where a binding is bound to it.
    pub second: Option<Connection>,
    // Declared last: the directory is removed after every field above has let go of its files.
    pub hosted: Hosted,
}

impl Observing {
    /// Starts the world, or returns `None` when the test components are not built.
    pub async fn start(options: Options) -> Option<Self> {
        let mut components = Vec::new();
        for name in options.bindings.iter().filter_map(|spec| spec.component) {
            if !components.contains(&name) {
                components.push(name);
            }
        }
        let mut installed_components = Vec::new();
        let hosted = hosted_running(options.epoch, options.runtime, None, &options.shell).await;
        if options.holding_compiles {
            // The plugin host reads the gate when a registration reaches its compile, so the gate
            // is closed before the worker's link asks for the host.
            let directory = hosted.environment().state_dir().to_path_buf();
            std::fs::create_dir_all(&directory).expect("the environment's state directory");
            std::fs::write(directory.join(COMPILE_GATE), b"closed").expect("the gate is closed");
        }
        for name in &components {
            let wasm = component(name)?;
            installed_components.push((*name, install_named(&hosted, name, &wasm)));
        }
        let broker = hosted._service.broker();
        if options.runtime == Runtime::WriterOpen {
            // The worker reads the shipped gate, which is closed, where a case does not say
            // otherwise; the host it starts is told the same by its arguments.
            broker.observation().set_writer_open_for_tests(Some(true));
        }
        let process = ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900);
        broker
            .register_instance(
                instance(),
                IntegrationMode::Gateway,
                None,
                Some(ManagedProcess::new(
                    instance(),
                    process.clone(),
                    TransportHandle {
                        transport: BrokerTransport::PrivateSocket,
                        application_instance_id: instance(),
                        executable_digest: Digest256::from_bytes([3; 32]),
                        process: process.clone(),
                    },
                    Credential::from_bytes([9; 32]),
                    TimestampMs::new(1),
                )),
            )
            .expect("the instance is registered");
        let second_wanted = options.bindings.iter().any(|spec| spec.second_instance);
        let second_process =
            ProcessStartIdentity::new(42, ProcessStartSource::MacosProcBsdInfo, 901);
        if second_wanted {
            broker
                .register_instance(
                    second_instance(),
                    IntegrationMode::Gateway,
                    None,
                    Some(ManagedProcess::new(
                        second_instance(),
                        second_process.clone(),
                        TransportHandle {
                            transport: BrokerTransport::PrivateSocket,
                            application_instance_id: second_instance(),
                            executable_digest: Digest256::from_bytes([3; 32]),
                            process: second_process.clone(),
                        },
                        Credential::from_bytes([10; 32]),
                        TimestampMs::new(1),
                    )),
                )
                .expect("the second instance is registered");
        }

        for spec in &options.bindings {
            let bound_to = if spec.second_instance {
                second_instance()
            } else {
                instance()
            };
            let (plugin, digest_byte) = if spec.own_package {
                (package(), 5)
            } else {
                (other_package(), 6)
            };
            let mut grants = Vec::new();
            if spec.observation {
                grants.push(BrokerGrant::Observation);
            }
            if spec.interpreting {
                grants.push(BrokerGrant::ApprovalInterpreter);
            }
            let trust = spec.interpreting.then(|| DecodingTrust {
                plugin_id: plugin.clone(),
                publisher_id: PublisherId::new("kalareach").expect("a publisher"),
                package_digest: Digest256::from_bytes([digest_byte; 32]),
                methods: [UpstreamMethod::new("session/request_permission").expect("a method")]
                    .into_iter()
                    .collect(),
                // The schemas the installation's trust covers: the connector table's, and the
                // plugin contract's where the package ships a component.
                schema_versions: std::iter::once(
                    kr_worker::broker::connectors::DECISION_SCHEMA.to_owned(),
                )
                .chain(
                    spec.component
                        .map(|_| kr_worker::broker::connectors::component_schema()),
                )
                .collect(),
                max_decisions: U64::new(4),
                may_encode_response: true,
                granted_at: TimestampMs::new(1),
            });
            broker
                .bind_descriptor(
                    binding(spec.number),
                    bound_to,
                    plugin.clone(),
                    PublisherId::new("kalareach").expect("a publisher"),
                    Digest256::from_bytes([digest_byte; 32]),
                    BrokerGrants::granted(grants),
                    trust,
                    TimestampMs::new(1),
                )
                .expect("the binding is recorded");
            broker
                .grant_streams(binding(spec.number), spec.streams)
                .expect("the streams are granted");
            if spec.answering {
                let refused = broker
                    .register_actions(binding(spec.number), &[answering_declaration()])
                    .expect("the action is registered");
                assert!(refused.is_empty(), "{refused:?}");
            }
            let Some(name) = spec.component else {
                continue;
            };
            let source = &installed_components
                .iter()
                .find(|(installed, _)| *installed == name)
                .expect("the component was installed")
                .1;
            broker
                .ship_component(
                    binding(spec.number),
                    kr_protocol::admission::LiveRelease {
                        plugin_id: plugin,
                        publisher_id: PublisherId::new("kalareach").expect("a publisher"),
                        version: "1.0.0".to_owned(),
                        package_digest: Digest256::from_bytes([digest_byte; 32]),
                        origin: kr_protocol::admission::ReleaseOrigin {
                            repository_id: "official".to_owned(),
                            enrolment_key: "test".to_owned(),
                        },
                    },
                    kr_protocol::ids::RepositoryGeneration::new(1),
                    kr_worker::broker::ledger::BoundExecutable {
                        path: "/bin/sh".to_owned(),
                        digest: Digest256::from_bytes([3; 32]),
                        version: None,
                    },
                    kr_worker::broker::component::BoundComponent {
                        path: source.path.clone(),
                        digest: Digest256::from_bytes(*source.digest.as_bytes()),
                        bytes: source.bytes,
                        refusal: None,
                    },
                )
                .expect("the binding ships its component");
        }

        // The production transport over two in-process pipes for each instance: the upstream's, which a
        // case sends frames into and which answers the terminal's requests, and the native
        // terminal's, which collects every frame the worker forwards to it.
        let Connection {
            sender,
            terminal,
            written,
            owner,
            mut tasks,
        } = connect(
            &hosted,
            instance(),
            &process,
            [9; 32],
            1,
            options.routing_the_words,
        );
        let second = second_wanted.then(|| {
            connect(
                &hosted,
                second_instance(),
                &second_process,
                [10; 32],
                2,
                options.routing_the_words,
            )
        });
        // The worker's own link asks the daemon for the plugin runtime, registers each component
        // and feeds it, as it does for a package a person installed.
        tasks.push(tokio::spawn(kr_worker::plugin_runtime::link(
            kr_worker::plugin_runtime::RuntimeRequest {
                session_id: hosted.session_id,
                rendezvous: hosted
                    .environment()
                    .rendezvous_endpoint()
                    .expect("an endpoint")
                    .as_path()
                    .to_path_buf(),
                environment: hosted.environment(),
            },
            Arc::downgrade(broker),
        )));
        Some(Self {
            hosted,
            sender,
            terminal,
            written,
            _owner: owner,
            _tasks: tasks,
            second,
        })
    }

    /// Sends the worker one frame, as the upstream of the second instance.
    pub fn send_to_the_second_instance(&self, frame: &serde_json::Value) {
        self.second
            .as_ref()
            .expect("the world has a second instance")
            .sender
            .send(frame.to_string())
            .expect("the upstream is running");
    }

    /// The broker.
    pub fn broker(&self) -> &Arc<kr_worker::broker::Broker> {
        self.hosted._service.broker()
    }

    /// Sends the worker one frame, as the upstream.
    pub fn send(&self, frame: &serde_json::Value) {
        self.sender
            .send(frame.to_string())
            .expect("the upstream is running");
    }

    /// Sends the worker one frame, as the upstream, and waits until the worker has forwarded it to
    /// the terminal.
    ///
    /// A case that sends frames in bulk sends them this way. The worker queues what it forwards to
    /// the terminal under a bound of its own ([`kr_worker::broker::MAX_QUEUED_BYTES`]) and ends
    /// the connection of an upstream that outruns a terminal that has not yet read what it was
    /// forwarded, as it does for any peer that has stopped reading. A case whose frames are
    /// sent at once leaves that to however soon its own terminal reads them; sent one after the
    /// other, the terminal never has more than one frame to take. The worker offers a frame to the
    /// lane before it forwards it, so the lane holds a frame once the terminal has been sent it.
    pub async fn send_and_wait_for_the_terminal(&self, frame: &serde_json::Value) {
        let before = self.terminal.count();
        self.send(frame);
        until(
            "the worker to forward the frame to the terminal",
            || async { (self.terminal.count() > before).then_some(()) },
        )
        .await;
    }

    /// Everything the session has retained of the terminal's output, as text.
    pub fn output(&self) -> String {
        let session = self.hosted._runtime.session();
        let mut seen = Vec::new();
        let mut cursor = 0_u64;
        while let Ok(page) = session.history_page(cursor, 1024 * 1024) {
            if page.bytes.as_slice().is_empty() {
                break;
            }
            seen.extend_from_slice(page.bytes.as_slice());
            cursor = page.next_cursor.get();
        }
        String::from_utf8_lossy(&seen).into_owned()
    }

    /// Whether the plugin host has queued a compile behind its closed gate.
    pub fn a_compile_is_held(&self) -> bool {
        self.hosted
            .environment()
            .state_dir()
            .join(COMPILE_GATE_REACHED)
            .exists()
    }

    /// Closes the gate again: the compiles the plugin host queues from now on wait for
    /// [`Self::let_the_compiles_go`], and [`Self::a_compile_is_held`] says false until one does.
    pub fn hold_the_compiles(&self) {
        let directory = self.hosted.environment().state_dir().to_path_buf();
        match std::fs::remove_file(directory.join(COMPILE_GATE_REACHED)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("the mark of a held compile is not cleared: {error}"),
        }
        std::fs::write(directory.join(COMPILE_GATE), b"closed").expect("the gate is closed");
    }

    /// Opens the gate: the compiles the plugin host queued go on.
    pub fn let_the_compiles_go(&self) {
        let gate = self.hosted.environment().state_dir().join(COMPILE_GATE);
        match std::fs::remove_file(&gate) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("the gate is not opened: {error}"),
        }
    }

    /// Closes the plugin host's decode gate: a component that is asked to decode a request waits
    /// inside its decode, after it has been given the request, until [`Self::let_the_decodes_go`]
    /// is called, and [`Self::a_decode_is_held`] says none until one does.
    pub fn hold_the_decodes(&self) {
        let directory = self.hosted.environment().state_dir().to_path_buf();
        match std::fs::remove_file(directory.join(DECODE_GATE_REACHED)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("the mark of a held decode is not cleared: {error}"),
        }
        std::fs::write(directory.join(DECODE_GATE), b"closed").expect("the gate is closed");
    }

    /// Opens the decode gate: the decodes the plugin host holds go on, and the ones it is asked
    /// for from now on are not held.
    pub fn let_the_decodes_go(&self) {
        let gate = self.hosted.environment().state_dir().join(DECODE_GATE);
        match std::fs::remove_file(&gate) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("the decode gate is not opened: {error}"),
        }
    }

    /// The decode the plugin host holds at its gate, as the host marked it, where it holds one.
    ///
    /// # Panics
    ///
    /// Panics when the mark is there and is not the host's.
    pub fn a_decode_is_held(&self) -> Option<HeldDecode> {
        let mark = self
            .hosted
            .environment()
            .state_dir()
            .join(DECODE_GATE_REACHED);
        let text = match std::fs::read_to_string(&mark) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => panic!("the mark of a held decode is not read: {error}"),
        };
        let member = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name))
                .map(str::to_owned)
        };
        Some(HeldDecode {
            host: member("host=")
                .and_then(|host| host.parse().ok())
                .unwrap_or_else(|| panic!("the mark of a held decode names no host: {text:?}")),
            binding: member("binding=")
                .unwrap_or_else(|| panic!("the mark of a held decode names no binding: {text:?}")),
            request: member("request=")
                .unwrap_or_else(|| panic!("the mark of a held decode names no request: {text:?}")),
        })
    }

    /// Waits until a binding is registered and ready to be offered observations.
    pub async fn until_ready(&self, number: u8) {
        let lane = self.broker().observation();
        until("the binding to be ready", || async {
            lane.is_ready(binding(number)).then_some(())
        })
        .await;
    }

    /// Asks a `recording` component what it was offered, through the link's own connection.
    pub async fn account(&self, number: u8) -> Option<Account> {
        let client = self.broker().component_calls().client()?;
        let registration = client.live_registration(service_id(number))?;
        let called = client
            .checkpoint(service_id(number), registration, Duration::from_secs(5))
            .await
            .ok()?
            .checked(registration)?;
        let state = called.state?;
        Some(Account::parse(&String::from_utf8_lossy(&state)))
    }

    /// Asks a component for its checkpoint, as text, through the link's own connection.
    pub async fn raw_account(&self, number: u8) -> Option<String> {
        let client = self.broker().component_calls().client()?;
        let registration = client.live_registration(service_id(number))?;
        let called = client
            .checkpoint(service_id(number), registration, Duration::from_secs(5))
            .await
            .ok()?
            .checked(registration)?;
        Some(String::from_utf8_lossy(&called.state?).into_owned())
    }

    /// Waits until a component's account satisfies `wanted`, and returns it.
    pub async fn until_account(
        &self,
        number: u8,
        what: &str,
        wanted: impl Fn(&Account) -> bool,
    ) -> Account {
        until(what, || async {
            self.account(number).await.filter(|account| wanted(account))
        })
        .await
    }

    /// What a person is told of a binding's component.
    pub fn report(&self, number: u8) -> Option<kr_protocol::admission::ComponentReport> {
        self.broker()
            .live_bindings()
            .into_iter()
            .find(|live| live.binding_id == binding(number))
            .and_then(|live| live.component.0)
    }

    /// The reason a binding's component report gives, or empty.
    pub fn reason(&self, number: u8) -> String {
        self.report(number)
            .and_then(|report| report.reason.0)
            .unwrap_or_default()
    }

    /// Waits until the reason a binding's report gives contains `part`, and returns it; none where
    /// the patience runs out first.
    async fn reason_with(&self, number: u8, part: &str) -> Option<String> {
        tokio::time::timeout(PATIENCE, async {
            loop {
                let reason = self.reason(number);
                if reason.contains(part) {
                    return reason;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .ok()
    }

    /// Waits until the reason a binding's report gives contains `part`, and returns it.
    ///
    /// # Panics
    ///
    /// Panics, saying where the binding stands, when the report never says it.
    pub async fn until_reason(&self, number: u8, part: &str) -> String {
        match self.reason_with(number, part).await {
            Some(reason) => reason,
            None => panic!(
                "waited {PATIENCE:?} for the report to say {part:?}; it says {:?}, the binding is \
                 {:?}; {}",
                self.reason(number),
                self.broker().rich_disabled(binding(number)),
                self.diagnostics(number)
            ),
        }
    }

    /// Waits as [`Self::until_reason`] does, and returns the reason as it stands where the report
    /// never says `part`, with where the binding stands. A case asserts on what it returns, so that
    /// a report that never says it fails the case at its own assertion, which a mutant that stops
    /// the words from coming is then read as killed by.
    pub async fn reason_once_it_says(&self, number: u8, part: &str) -> String {
        match self.reason_with(number, part).await {
            Some(reason) => reason,
            None => format!(
                "{:?}, the binding is {:?}; {}",
                self.reason(number),
                self.broker().rich_disabled(binding(number)),
                self.diagnostics(number)
            ),
        }
    }

    /// What a failing case needs to see of the lane, the client and the terminal.
    pub fn diagnostics(&self, number: u8) -> String {
        let lane = self.broker().observation();
        let output = self.output();
        let tail: String = output
            .chars()
            .rev()
            .take(160)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!(
            "lane: {:?}, held {} bytes, {} waiting, {} in flight; view: {:?}; client hand-off: \
             {:?} bytes; report: {:?}; output is {} bytes, highest line {:?}, ends {tail:?}",
            lane.account(),
            lane.held_bytes(),
            lane.waiting(),
            lane.in_flight(),
            lane.view(binding(number)),
            self.broker()
                .component_calls()
                .client()
                .map(|client| client.offered_bytes()),
            self.reason(number),
            output.len(),
            highest_line(&output),
        )
    }

    // -- what the worker holds live, as a person reads it ----------------------------------------

    /// The local owner, on the worker's own socket.
    pub async fn owner(&self) -> kr_ipc::client::LocalClient {
        kr_ipc::client::LocalClient::connect(
            &self.hosted.endpoint,
            kr_protocol::local::LocalClientKind::Cli,
            super::build(),
        )
        .await
        .expect("the owner connects to the worker")
    }

    /// What a call to the session is addressed to.
    pub fn target(&self) -> kr_protocol::envelope::ActionTarget {
        kr_protocol::envelope::ActionTarget {
            environment_id: self.hosted.environment_id,
            session_id: Nullable::some(self.hosted.session_id),
            session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }

    /// The owner answers the approval `resource` with `option`, as `agent.approval.respond`, and
    /// returns what the worker says of it.
    pub async fn respond(
        &self,
        window: &mut kr_ipc::client::LocalClient,
        resource: PendingResourceId,
        option: &str,
    ) -> kr_protocol::envelope::Outcome {
        let revision = self
            .broker()
            .binding_state(instance())
            .expect("the instance is bound")
            .binding_revision;
        self.respond_with(
            window,
            kr_protocol::method::Method::AgentApprovalRespond,
            ActionId::new(kr_ipc::new_uuid()),
            &kr_protocol::agent::AgentApprovalRespondParams {
                target: kr_protocol::agent::AgentMutationTarget {
                    subject: kr_worker::broker::subject(self.hosted.session_id, instance()),
                    binding_revision: revision,
                },
                resource_id: resource,
                option_id: option.to_owned(),
            },
            revision,
        )
        .await
    }

    /// The owner answers the approval `resource` with `decision`, through the action `approval.answer`
    /// of the package, as `plugin.action.invoke`, and returns what the worker says of it.
    pub async fn invoke_answer(
        &self,
        window: &mut kr_ipc::client::LocalClient,
        resource: PendingResourceId,
        decision: &str,
    ) -> kr_protocol::envelope::Outcome {
        let revision = self
            .broker()
            .binding_state(instance())
            .expect("the instance is bound")
            .binding_revision;
        self.respond_with(
            window,
            kr_protocol::method::Method::PluginActionInvoke,
            ActionId::new(kr_ipc::new_uuid()),
            &kr_protocol::agent::PluginActionInvokeParams {
                target: kr_protocol::agent::AgentMutationTarget {
                    subject: kr_worker::broker::subject(self.hosted.session_id, instance()),
                    binding_revision: revision,
                },
                plugin_id: package(),
                action: kr_protocol::broker::ActionName::new("approval.answer")
                    .expect("an action name"),
                draft_id: Nullable::null(),
                resource_id: Nullable::some(resource),
                parameters: kr_protocol::scalars::Bytes::from(
                    serde_json::json!({ "decision": decision })
                        .to_string()
                        .into_bytes(),
                ),
            },
            revision,
        )
        .await
    }

    /// Sends one mutation on the instance, at `revision`, and returns what the worker says of it.
    pub async fn respond_with<P: serde::Serialize>(
        &self,
        window: &mut kr_ipc::client::LocalClient,
        method: kr_protocol::method::Method,
        action_id: ActionId,
        params: &P,
        revision: kr_protocol::ids::AgentBindingRevision,
    ) -> kr_protocol::envelope::Outcome {
        use kr_protocol::envelope::{MutationRequest, ParamsValue};
        let mutation = MutationRequest {
            request_id: kr_protocol::ids::RequestId::new(1),
            method: method.into(),
            method_version: kr_protocol::method::MethodVersion::V1,
            action_id,
            grant_id: Nullable::null(),
            target: kr_protocol::envelope::ActionTarget {
                environment_id: self.hosted.environment_id,
                session_id: Nullable::some(self.hosted.session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::some(instance()),
                agent_binding_revision: Nullable::some(revision),
            },
            expected: ParamsValue::empty(),
            action_window_id: window.action_window().action_window_id.clone(),
            requested_ttl_ms: kr_protocol::scalars::DurationMs::new(60_000),
            params: ParamsValue::from_typed(params).expect("encodes"),
        };
        super::acting::send(window, mutation).await
    }

    /// Attaches the owner's terminal to the session, which leaves a receipt.
    pub async fn attach(&self, window: &mut kr_ipc::client::LocalClient) -> ActionId {
        let action_id = ActionId::new(kr_ipc::new_uuid());
        let params = kr_protocol::attachment::SessionAttachParams {
            session_id: self.hosted.session_id,
            mode: kr_protocol::attachment::AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(kr_protocol::session::Dimensions::new(80, 24)),
            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
            requested: [kr_protocol::attachment::AttachmentCapability::ObserveTerminal]
                .into_iter()
                .collect(),
        };
        window
            .mutate(
                kr_protocol::method::Method::SessionAttach,
                action_id,
                self.target(),
                &params,
            )
            .await
            .expect("the call reaches the worker")
            .expect("the attach is admitted");
        action_id
    }

    /// The agent in the session asks a person a question, which is pending in the worker's ledger.
    pub fn ask(&self) -> (QuestionId, kr_protocol::question::CallerToken) {
        let (asked, _) = self
            .hosted
            ._service
            .questions()
            .create(
                &asker(),
                &kr_protocol::question::QuestionCreateParams {
                    session_id: self.hosted.session_id,
                    request_id: "push-anyway".to_owned(),
                    kind: kr_protocol::question::QuestionKind::Confirm,
                    context: "Two tests are failing.".to_owned(),
                    question: "Push the branch anyway?".to_owned(),
                    choices: Vec::new(),
                    agent_name: Nullable::some("kr-test-agent".to_owned()),
                    requested_expiry_ms: Nullable::some(kr_protocol::scalars::DurationMs::new(
                        600_000,
                    )),
                    wait_ms: Nullable::null(),
                },
                now(),
                kr_worker::testing::order_stamp(0),
            )
            .expect("the agent asks");
        assert_eq!(
            asked.question.state,
            kr_protocol::question::QuestionState::Pending
        );
        (asked.question.question_id, asked.caller_token)
    }

    /// What the agent that asked reads back about its question.
    pub fn read_back(
        &self,
        question_id: QuestionId,
        caller_token: kr_protocol::question::CallerToken,
    ) -> kr_protocol::question::Question {
        self.hosted
            ._service
            .questions()
            .read_own(
                &asker(),
                &kr_protocol::question::QuestionReadOwnParams {
                    session_id: self.hosted.session_id,
                    question_id,
                    caller_token,
                    wait_ms: Nullable::null(),
                },
                now(),
            )
            .expect("the agent reads its own question")
            .0
            .question
    }

    /// The receipt, the question and the approval the worker holds, as the owner reads them.
    pub async fn live(
        &self,
        window: &mut kr_ipc::client::LocalClient,
        action_id: ActionId,
        question_id: QuestionId,
        approval: PendingResourceId,
    ) -> Live {
        use kr_protocol::method::Method;
        let receipt: kr_protocol::receipt::ActionReadResult = read(
            window,
            Method::ActionRead,
            &kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            },
        )
        .await;
        let questions: kr_protocol::question::QuestionReadResult = read(
            window,
            Method::QuestionRead,
            &kr_protocol::question::QuestionReadParams {
                session_id: self.hosted.session_id,
                question_id: Nullable::some(question_id),
                include_resolved: true,
            },
        )
        .await;
        let snapshot: kr_protocol::recovery::EventsSnapshotResult = read(
            window,
            Method::EventsSnapshot,
            &kr_protocol::recovery::EventsSnapshotParams {
                session_id: self.hosted.session_id,
                agent_resources_from: Nullable::null(),
            },
        )
        .await;
        Live {
            receipt: receipt.receipt,
            question: questions
                .questions
                .into_iter()
                .find(|question| question.question_id == question_id)
                .expect("the question is read"),
            approval: snapshot
                .agent_resources
                .resources
                .into_iter()
                .find(|resource| resource.resource_id == approval),
        }
    }

    /// The owner answers the question yes.
    pub async fn answer_yes(
        &self,
        window: &mut kr_ipc::client::LocalClient,
        question: &kr_protocol::question::Question,
    ) -> kr_protocol::question::QuestionResolveResult {
        window
            .mutate(
                kr_protocol::method::Method::QuestionAnswer,
                ActionId::new(kr_ipc::new_uuid()),
                self.target(),
                &kr_protocol::question::QuestionAnswerParams {
                    session_id: self.hosted.session_id,
                    question_id: question.question_id,
                    expected_revision: question.revision,
                    answer: kr_protocol::question::QuestionAnswer::Decision { decided: true },
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the owner answers")
            .to_typed()
            .expect("decodes")
    }

    /// Tells the session its privacy generation on the daemon's authority connection, as the
    /// daemon does, and returns once the worker has answered.
    pub async fn tell_privacy(
        &self,
        authority: &mut kr_ipc::client::BoundLink,
        generation: u64,
        enabled: bool,
    ) {
        self.hosted
            .tell_privacy(authority, generation, enabled)
            .await;
    }

    /// Waits until the plugin runtime has acknowledged being told whether privacy mode stands.
    pub async fn until_runtime_told(&self, private: bool) {
        let lane = self.broker().observation();
        until("the plugin runtime to be told", || async {
            (lane.runtime_told() == Some(private)).then_some(())
        })
        .await;
    }
}

/// Closes the plugin host's compile gate and ends the plugin runtime, and waits until it has ended.
/// The replacement's registration is then held at the gate until the case lets the compiles go.
pub async fn kill_the_runtime(world: &Observing) {
    world.hold_the_compiles();
    let host = world.hosted.published().expect("the runtime is published");
    super::kill(&host);
    until("the runtime to have ended", || async {
        (kr_ipc::identity::process_state(&host) == kr_ipc::identity::ProcessState::Ended)
            .then_some(())
    })
    .await;
}

/// Closes the plugin host's compile gate and kills the plugin runtime: the component is not
/// registered in the replacement until the case lets the compiles go, so that what the worker does
/// while the runtime is away can be done with the runtime away. Waits until the replacement's
/// registration is queued behind the gate.
pub async fn lose_the_runtime(world: &Observing) {
    kill_the_runtime(world).await;
    until_the_replacement_waits(world).await;
}

/// Waits until the registration of the component in the replacement runtime is queued behind the
/// compile gate, which [`kill_the_runtime`] closed.
pub async fn until_the_replacement_waits(world: &Observing) {
    until(
        "the replacement's registration to wait at the gate",
        || async { world.a_compile_is_held().then_some(()) },
    )
    .await;
}

/// The receipt, the question and the approval the worker holds, as the owner reads them.
#[derive(Debug, PartialEq, Eq)]
pub struct Live {
    pub receipt: kr_protocol::receipt::Receipt,
    pub question: kr_protocol::question::Question,
    /// The approval, while the snapshot still holds it.
    pub approval: Option<kr_protocol::gateway::PendingResource>,
}

/// One read of the worker, by the owner.
async fn read<T: serde::Serialize, R: kr_protocol::wire::WireMessage>(
    window: &mut kr_ipc::client::LocalClient,
    method: kr_protocol::method::Method,
    params: &T,
) -> R {
    tokio::time::timeout(PATIENCE, window.request(method, params))
        .await
        .unwrap_or_else(|_| panic!("{} is answered within {PATIENCE:?}", method.as_str()))
        .expect("the call reaches the worker")
        .unwrap_or_else(|error| panic!("{} is answered: {error:?}", method.as_str()))
        .to_typed()
        .expect("decodes")
}

/// The agent in the session that asks, as the worker binds a helper: this process.
fn asker() -> kr_worker::questions::binding::VerifiedSource {
    kr_worker::questions::binding::VerifiedSource {
        process: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        executable: Some("kr-test-agent".to_owned()),
        session_member: true,
        ancestry: true,
        launch_channel: true,
        connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([3; 16])),
    }
}

fn now() -> kr_worker::questions::Now {
    kr_worker::questions::Now {
        utc_ms: kr_ipc::now_ms(),
        boot_ms: kr_ipc::clock::boot_elapsed_ms(),
    }
}

/// Puts a component where the daemon says components are, under a directory of its own, so that
/// bindings of several components can be registered side by side.
fn install_named(
    hosted: &Hosted,
    name: &str,
    wasm: &[u8],
) -> kr_plugin_service::protocol::ComponentSource {
    let store = hosted
        .environment()
        .state_dir()
        .join("catalogue")
        .join("repositories");
    let directory = store.join(format!("enrolment-{name}"));
    std::fs::create_dir_all(&directory).expect("a store directory");
    std::fs::write(directory.join("component.wasm"), wasm).expect("the component");
    kr_plugin_service::protocol::ComponentSource {
        path: format!("enrolment-{name}/component.wasm"),
        digest: kr_plugin_sdk::digest::PayloadDigest::of(wasm),
        bytes: wasm.len() as u64,
    }
}

/// The action that answers an approval through the connector table's decision destination.
pub fn answering_declaration() -> kr_plugin_sdk::effect::ActionDeclaration {
    serde_json::from_value(serde_json::json!({
        "id": "approval.answer",
        "label": "Answer",
        "effect": "approval.respond",
        "implementation": { "type": "decision_destination", "decision": "decision" },
        "parameters": { "parameters": [{
            "name": "decision",
            "kind": { "type": "choice", "choices": [
                { "id": "allow", "label": "Allow" },
                { "id": "deny", "label": "Deny" },
            ] },
            "label": "Decision",
            "required": true,
        }] },
        "description": "Answers the approval the call names",
        "confirmation_required": false,
    }))
    .expect("a declaration the manifest format reads")
}

/// The connector table the package ships: what the upstream and the terminal may send.
pub fn table() -> kr_protocol::gateway::DeclarativeTable {
    use kr_protocol::gateway::{DeclarativeEntry, NativeMethodClass};
    let entry = |method: &str, class, expects_response| DeclarativeEntry {
        method: kr_protocol::ids::UpstreamMethod::new(method).expect("valid"),
        class,
        expects_response,
        approval_option_field: Nullable::null(),
        reverse: Nullable::null(),
    };
    let mut table = kr_protocol::gateway::DeclarativeTable {
        plugin_id: package(),
        publisher_id: PublisherId::new("kalareach").expect("a publisher"),
        table_version: kr_protocol::ids::MethodTableVersion::new(1),
        upstream_protocol_version: "1".to_owned(),
        digest: Digest256::from_bytes([1; 32]),
        framing: kr_protocol::gateway::NativeFraming::JsonLines,
        request_id_field: "id".to_owned(),
        response_id_field: "id".to_owned(),
        method_field: "method".to_owned(),
        params_field: "params".to_owned(),
        result_field: "result".to_owned(),
        error_field: "error".to_owned(),
        // In the order of the method names, which a table's digest depends on.
        entries: vec![
            entry(
                "account/login",
                NativeMethodClass::CredentialOrConfiguration,
                true,
            ),
            entry("item/updated", NativeMethodClass::Observation, false),
            entry("session/prompt", NativeMethodClass::Mutation, true),
            entry(
                "session/request_permission",
                NativeMethodClass::Mutation,
                true,
            ),
        ],
    };
    // An approval is answered in the member the table names: `{"id": ..., "result": {"outcome":
    // "allow"}}`.
    for entry in &mut table.entries {
        if entry.method.as_str() == "session/request_permission" {
            entry.approval_option_field = Nullable::some("outcome".to_owned());
        }
    }
    table.digest = table.canonical_digest().expect("encodable");
    table
}

/// How the application reads the answer to an approval: the connector's decision response, and,
/// where `routing_the_words`, the notification the table lists as the route of the agent's words.
fn reading(routing_the_words: bool) -> kr_worker::broker::reading::Reading {
    let decision = |option: &str, label: &str| kr_protocol::broker::OfferedDecision {
        option_id: option.to_owned(),
        label: label.to_owned(),
    };
    let mut reading = kr_worker::broker::reading::Reading::spelling(&rich());
    reading.answers = Some(kr_worker::broker::reading::AnswerShape {
        methods: [UpstreamMethod::new("session/request_permission").expect("a method")]
            .into_iter()
            .collect(),
        result_member: "outcome".to_owned(),
        values: [("allow", "allow"), ("deny", "deny")]
            .into_iter()
            .map(|(decision, value)| (decision.to_owned(), value.to_owned()))
            .collect(),
        offered: vec![decision("allow", "Allow"), decision("deny", "Deny")],
    });
    if routing_the_words {
        let place = |names: &[&str]| kr_plugin_sdk::connector::FieldPath {
            segments: names
                .iter()
                .map(|name| kr_plugin_sdk::connector::FieldSegment::Member {
                    name: (*name).to_owned(),
                })
                .collect(),
        };
        reading.agent_message = Some(kr_worker::broker::reading::WordsRoute {
            method: UpstreamMethod::new("item/updated").expect("a method"),
            when: Vec::new(),
            places: kr_worker::broker::semantic::WordsPlaces {
                thread: place(&["params", "threadId"]),
                message: place(&["params", "itemId"]),
                text: place(&["params", "payload"]),
            },
        });
    }
    reading
}

/// The frame of a notification the table lists, carrying `payload`.
pub fn notification(payload: &str) -> serde_json::Value {
    serde_json::json!({ "method": "item/updated", "params": { "payload": payload } })
}

/// The frame of a request the table lists, which the upstream is waiting on.
pub fn request(id: u64) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "method": "session/request_permission",
        "params": { "tool": "write" }
    })
}

/// The frame of a request the table lists, which the upstream is waiting on, with a note in its
/// parameters that a component can be made to act on.
pub fn request_noting(id: u64, note: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "method": "session/request_permission",
        "params": { "tool": "write", "note": note }
    })
}

/// The frame of a method the table lists as a credential.
pub fn credential(id: u64) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "method": "account/login",
        "params": { "token": "a-credential" }
    })
}

/// The frame of a method the table does not list.
pub fn unlisted() -> serde_json::Value {
    serde_json::json!({ "method": "thread/unlisted", "params": {} })
}

/// The scripted upstream: it records what the worker writes, answers the terminal's own requests,
/// and writes what a case sends.
async fn upstream(
    stream: Wire,
    written: Arc<Mutex<Vec<String>>>,
    mut injected: tokio::sync::mpsc::UnboundedReceiver<String>,
) {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = tokio::io::BufReader::new(reader).lines();
    loop {
        tokio::select! {
            sent = injected.recv() => {
                let Some(frame) = sent else {
                    return;
                };
                if writer.write_all(format!("{frame}\n").as_bytes()).await.is_err() {
                    return;
                }
            }
            read = lines.next_line() => {
                let Ok(Some(line)) = read else {
                    return;
                };
                let frame = serde_json::from_str::<serde_json::Value>(&line).ok();
                written.lock().expect("not poisoned").push(line);
                // A request of the terminal's own is answered; a response to the upstream's
                // request has no method and is only recorded.
                if let Some(frame) = frame
                    && frame.get("method").is_some()
                    && let Some(id) = frame.get("id")
                {
                    let reply = serde_json::json!({ "id": id, "result": { "ok": true } });
                    if writer.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

/// How long a case lets the daemon and the host settle before it gives up on a start.
pub const START_PATIENCE: Duration = PATIENCE;

/// The highest `kalareach-<n>` line in the terminal's output.
pub fn highest_line(text: &str) -> Option<u64> {
    text.match_indices("kalareach-")
        .filter_map(|(at, _)| {
            let rest = &text[at + "kalareach-".len()..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().ok()
        })
        .max()
}

/// How many questions of the shell's the terminal has answered.
pub fn answered(text: &str) -> usize {
    text.matches("answered-").count()
}
