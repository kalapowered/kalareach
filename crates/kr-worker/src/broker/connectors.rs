//! The connectors this worker may launch and serve, read from their installed packages.
//!
//! A connector is a catalogue package that carries a `connector.json`: the table that says how an
//! application's protocol frames, routes and classifies, and how a pending approval is answered.
//! The worker takes one from the installed package and from nowhere else. The installation hands
//! the worker what it installed (the package's hash, where its extracted copy is, the native
//! bridge the recipe put in place and the capabilities the installation granted), and
//! [`InstalledConnector::read`] reads the table and the command integration out of that copy and
//! checks them before anything uses them.
//!
//! # What is checked, and what is not
//!
//! The package is checked with the SDK's own package check, the one a publisher's build and the
//! catalogue pipeline run, so a package this reads is one they would accept. Its hash is its
//! manifest's digest, and the manifest names every other file by digest, so the manifest that
//! hashes to the installed hash vouches for every byte of the table. A signature over that hash is
//! verified once, where the package is installed; the worker does not link the catalogue and
//! verifies the chain the signature covers.
//!
//! A table is never taken from what the installation says about it: only the file in the package
//! directory, checked against the installed hash, is read. The same holds for the command
//! integration: the command, the flags it adds and the variables it sets are the verified
//! manifest's own, which the owner confirmed with the release, and they apply only while the
//! installation holds `command_integration.launch`.
//!
//! # Replacing the set
//!
//! The installation's view is whole each time it is handed over, so [`ConnectorSources::replace`]
//! replaces the whole set at once. A backend already established keeps the connector it was
//! established with: an upgrade affects new launches.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::connector::{
    BrokerTransport, ConnectorManifest, FieldPath, FieldSegment, ResponseCorrelation,
    RouteDirection,
};
use kr_plugin_sdk::effect::{ActionImplementation, ParameterKind};
use kr_plugin_sdk::launch_probe::LaunchProbe;
use kr_plugin_sdk::plugin::PluginManifest;
use kr_protocol::broker::{DecodingTrust, OfferedDecision};
use kr_protocol::gateway::{
    DeclarativeEntry, DeclarativeTable, MAX_TABLE_METHODS, NativeFraming, RichMethodTable,
};
use kr_protocol::ids::{MethodTableVersion, PluginId, PublisherId, UpstreamMethod};
use kr_protocol::root::{LaunchCommand, LaunchOffer};
use kr_protocol::scalars::{CanonicalSet, Digest256, Nullable, TimestampMs, U64};
use kr_protocol::session::EnvironmentVariable;
pub use kr_shell_integration::host::command::lookup_name;

use crate::broker::PackageIdentity;
use crate::broker::bridge::{BridgeSurface, InstalledBridge};
use crate::broker::framing::Framing;
use crate::broker::gateway::native_class;
use crate::broker::reading::Reading;

/// The command an integration resolves, the flags it adds to an invocation of it and the variables
/// it sets for that invocation, as the verified manifest declares them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectorCommand {
    /// The command name a person types, with no directory.
    pub command: String,
    /// The flags the integration adds, each one element of the argument vector, in order.
    pub flags: Vec<String>,
    /// The variables the integration sets for the invocation, in order.
    pub variables: Vec<EnvironmentVariable>,
    /// The backend the integration starts for the invocation, where it declares one.
    pub backend: Option<kr_plugin_sdk::integration::IntegrationBackend>,
}

/// The native bridge an installation put in place for a connector's application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeFacts {
    /// The application name the installed registration invokes the forwarder for.
    pub application: String,
    /// The registrations the installed recipe wrote.
    pub surfaces: BTreeSet<BridgeSurface>,
    /// The forwarder executable the installed registration starts.
    pub forwarder: PathBuf,
}

/// One executable a signed qualification record of the connector names: its digest and the
/// version it is.
///
/// The version of an application is taken from here and nowhere else: a record that names the
/// digest of the exact bytes says what those bytes are, and a file beside the executable says
/// nothing that ties it to them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QualifiedExecutable {
    /// The SHA-256 digest of the executable the record names.
    pub digest: Digest256,
    /// The version the record says it is.
    pub version: String,
}

/// What an installation hands the worker for one installed package that carries a connector.
///
/// It says nothing about the package's command integration: the worker reads that from the package
/// itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectorSource {
    /// The installed package's hash, which is the digest of its manifest.
    pub package_digest: Digest256,
    /// Where the package's extracted copy is.
    pub package_dir: PathBuf,
    /// The native bridge the installation put in place, where it put one.
    pub bridge: Option<BridgeFacts>,
    /// The capabilities the installation granted, which bound what the package may do here.
    pub granted: BTreeSet<PluginCapability>,
    /// The executables the connector's signed qualification records name.
    pub qualified: Vec<QualifiedExecutable>,
}

/// Why a connector source was not read into a connector.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{detail}")]
pub struct ConnectorRefusal {
    /// What was wrong, for the doctor and the log.
    pub detail: String,
}

impl ConnectorRefusal {
    fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

/// A connector's table in the form the gateway interprets, and how a connection over it frames.
#[derive(Clone, Debug)]
pub struct NativeTables {
    /// The declarative table the core classifies frames by.
    pub table: DeclarativeTable,
    /// The closed table of rich methods, which lists none for a connector that declares no rich
    /// method of its own.
    pub rich: RichMethodTable,
    /// What the core reads out of the stream and how it answers an approval, compiled from the
    /// same table.
    pub reading: Arc<Reading>,
    /// The upstream protocol version both tables are pinned to: the version a signed
    /// qualification record names for the executable.
    pub protocol_version: String,
    /// How a connection over these tables frames, with the bound the package declares held to
    /// what the host carries.
    pub framing: Framing,
}

/// A connector read from its installed package, and checked.
#[derive(Clone, Debug)]
pub struct InstalledConnector {
    source: ConnectorSource,
    manifest: PluginManifest,
    table: ConnectorManifest,
    package: PackageIdentity,
    integration: Option<ConnectorCommand>,
    launch_probe: Option<LaunchProbe>,
}

impl InstalledConnector {
    /// Reads one connector out of its installed package and checks it.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectorRefusal`] naming the first thing that does not hold: the package fails
    /// the SDK's package check (a file that is not the bytes the manifest names, a table for
    /// another package, or a command integration the contract does not permit, among them), its
    /// manifest does not hash to the installed hash, it carries no table, the installation
    /// describes a native bridge the package does not declare, was not granted or that is another
    /// application's, or its publisher is not one this host can record.
    pub fn read(source: ConnectorSource) -> Result<Self, ConnectorRefusal> {
        let package = Self::check(&source.package_dir, source.package_digest)?;
        Self::assemble(source, package)
    }

    /// Checks one installed package's copy with the SDK's package check, and that its manifest
    /// hashes to the installed hash: what the hash names, and nothing an installation grants.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectorRefusal`] when the package fails the check, has no manifest, or its
    /// manifest does not hash to `package_digest`.
    pub fn check(
        package_dir: &std::path::Path,
        package_digest: Digest256,
    ) -> Result<kr_plugin_sdk::package::Package, ConnectorRefusal> {
        let validated = kr_plugin_sdk::validate::validate_package_directory(package_dir);
        if !validated.report.is_valid() {
            let findings: Vec<String> = validated
                .report
                .findings
                .iter()
                .map(ToString::to_string)
                .collect();
            return Err(ConnectorRefusal::new(format!(
                "the package in {} does not pass the package check: {}",
                package_dir.display(),
                findings.join("; ")
            )));
        }
        let package = validated.package.ok_or_else(|| {
            ConnectorRefusal::new(format!(
                "the package in {} could not be read",
                package_dir.display()
            ))
        })?;
        let manifest_file = package
            .files
            .iter()
            .find(|file| file.path.as_str() == kr_plugin_sdk::package::MANIFEST_FILE)
            .ok_or_else(|| {
                ConnectorRefusal::new(format!(
                    "the package in {} has no manifest",
                    package_dir.display()
                ))
            })?;
        if manifest_file.digest.as_bytes() != package_digest.as_bytes() {
            return Err(ConnectorRefusal::new(format!(
                "the package in {} is not the installed one: its manifest does not hash to {}",
                package_dir.display(),
                kr_plugin_sdk::digest::PayloadDigest::from_bytes(*package_digest.as_bytes())
            )));
        }
        Ok(package)
    }

    /// Builds one connector from a package [`Self::check`] checked and what its installation
    /// hands over now: its grants, its native bridge and its signed builds.
    ///
    /// What an installation grants is read here each time, never kept from an earlier hand-over,
    /// so a withdrawn capability or a removed bridge reaches the connector with the next one.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectorRefusal`] naming the first thing that does not hold: the package carries
    /// no table, the installation describes a native bridge the package does not declare or was not
    /// granted, or its publisher is not one this host can record.
    pub fn assemble(
        source: ConnectorSource,
        package: kr_plugin_sdk::package::Package,
    ) -> Result<Self, ConnectorRefusal> {
        // The package check has already refused a table that names another package.
        let plugin_id = package.manifest.plugin_id();
        let table = package.connector.ok_or_else(|| {
            ConnectorRefusal::new(format!("{plugin_id} carries no connector table"))
        })?;
        // The package check has already refused a map the readers could not read. It is checked
        // again here, as the forwarder checks it again when it reads the map this worker publishes.
        if let Some(events) = &table.hook_events {
            events.check().map_err(|error| {
                ConnectorRefusal::new(format!("{plugin_id}'s hook events are refused: {error}"))
            })?;
        }
        if let Some(bridge) = source.bridge.as_ref() {
            if package.manifest.native_bridge.as_ref().is_none() {
                return Err(ConnectorRefusal::new(format!(
                    "the installation describes a native bridge for {plugin_id}, which declares \
                     none"
                )));
            }
            if !source
                .granted
                .contains(&PluginCapability::NativeBridgeInstall)
            {
                return Err(ConnectorRefusal::new(format!(
                    "the installation describes a native bridge for {plugin_id} and was not \
                     granted {}",
                    PluginCapability::NativeBridgeInstall.as_str()
                )));
            }
            if bridge.application.is_empty()
                || bridge.surfaces.is_empty()
                || !bridge.forwarder.is_absolute()
            {
                return Err(ConnectorRefusal::new(format!(
                    "the native bridge installed for {plugin_id} names no application, no \
                     registration or no absolute forwarder"
                )));
            }
        }
        let publisher_id =
            PublisherId::new(package.manifest.publisher_id.as_str()).map_err(|error| {
                ConnectorRefusal::new(format!(
                    "{plugin_id}'s publisher is not one this host can record: {error}"
                ))
            })?;
        let identity = PackageIdentity {
            plugin_id,
            publisher_id,
            package_digest: source.package_digest,
        };
        // The package check has already held the declaration to the contract. It applies only
        // while the installation holds the capability the owner confirmed it under.
        let integration = package
            .manifest
            .command_integration
            .as_ref()
            .filter(|_| {
                source
                    .granted
                    .contains(&PluginCapability::CommandIntegrationLaunch)
            })
            .map(|declared| ConnectorCommand {
                command: declared.command.clone(),
                flags: declared.flags.clone(),
                variables: declared
                    .variables
                    .iter()
                    .map(|variable| EnvironmentVariable {
                        name: variable.name.clone(),
                        value: variable.value.clone(),
                    })
                    .collect(),
                backend: declared.backend.clone(),
            });
        // As the integration: declared by the verified manifest, and run only while the
        // installation holds the capability the owner confirmed it under.
        let launch_probe = package
            .manifest
            .launch_probe
            .clone()
            .filter(|_| source.granted.contains(&PluginCapability::LaunchProbe));
        Ok(Self {
            source,
            manifest: package.manifest,
            table,
            package: identity,
            integration,
            launch_probe,
        })
    }

    /// Returns the package this connector is.
    #[must_use]
    pub fn plugin_id(&self) -> PluginId {
        self.manifest.plugin_id()
    }

    /// Returns the installed package's hash.
    #[must_use]
    pub const fn package_digest(&self) -> Digest256 {
        self.source.package_digest
    }

    /// Returns the installed package: its identifier, its publisher and its hash.
    ///
    /// This is what the package's tables are pinned with, and what a binding of it runs.
    #[must_use]
    pub const fn package(&self) -> &PackageIdentity {
        &self.package
    }

    /// Returns the package's manifest, as the installed hash names it.
    #[must_use]
    pub const fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    /// Returns the connector's table, read from the installed package.
    #[must_use]
    pub const fn table(&self) -> &ConnectorManifest {
        &self.table
    }

    /// Returns the hook events the package's table declares, where it declares any.
    ///
    /// A package that declares none has its forwarder read the hook payload as Claude Code writes
    /// it, and a launch of it publishes no map.
    #[must_use]
    pub const fn hook_events(&self) -> Option<&kr_plugin_sdk::hook_events::HookEvents> {
        self.table.hook_events.as_ref()
    }

    /// Returns the command a person starts this agent with, where the package gives one.
    ///
    /// It is the command the manifest declares as its command integration, whether or not the
    /// installation holds the capability that lets the integration run, and otherwise the file stem
    /// of the first match rule that names no directory. A rule that names the directory an
    /// application installs into recognises a file there; it is not the name a person types.
    #[must_use]
    pub fn offered_command(&self) -> Option<String> {
        if let Some(declared) = &self.manifest.command_integration {
            return Some(declared.command.clone());
        }
        self.manifest
            .match_rules
            .iter()
            .find(|rule| rule.executable.path_suffix.is_empty())
            .map(|rule| rule.executable.file_stem.clone())
    }

    /// Says why the gateway serves no launch of this connector, when its table declares no tested
    /// volatile forwarding mode.
    ///
    /// Section 11: a connector without a safe, tested volatile forwarding mode cannot be advertised
    /// as a resilient managed gateway, and its unchanged terminal integration remains the supported
    /// path. A launch served by the gateway is what advertises a connector as one, and a terminal
    /// started against the gateway cannot return to its unchanged integration while it runs, so the
    /// refusal is made when the launch is admitted, and the invocation then runs as typed.
    #[must_use]
    pub fn volatile_forwarding_refusal(&self) -> Option<ConnectorRefusal> {
        (!self.table.volatile_forwarding).then(|| {
            ConnectorRefusal::new(
                "the connector's table declares no tested volatile forwarding mode \
                 (volatile_forwarding), so the gateway serves none of its launches and the \
                 unchanged terminal integration is the supported path",
            )
        })
    }

    /// Compiles the connector's table into the form the gateway interprets, for the executable
    /// that runs.
    ///
    /// The channel reads the package's table directly; the gateway reads the core's declarative
    /// table, and this makes it. Removal condition: when the channel and the gateway read a
    /// connector's table through one reader, that reader replaces this compile and the core form
    /// it makes.
    ///
    /// The tables are pinned to the version a signed qualification record names for the
    /// executable's digest, and only when the table's qualified range admits it. Every method the
    /// table lists is named as the wire spells it and classified as the table classifies it; a
    /// frame with no identifier creates no resource, so every listed method is one that may
    /// expect a response. The core writes no answer to an approval from this table: an approval
    /// is held as an opaque pending resource until a person answers it. The host's bound on a
    /// frame holds over any larger one the package declares.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectorRefusal`] when the table declares no tested volatile forwarding mode,
    /// when no signed record names the executable, when the table is
    /// not qualified for the version it names, when the table is not one the gateway reads (its
    /// framing is not one JSON document per line, it correlates responses by order, it reads a
    /// member by a path other than one top-level member, or it names no message members), when a
    /// classified method has no route to name it by, or when the result is not a table the core
    /// interprets.
    pub fn native_tables(&self, executable: &Digest256) -> Result<NativeTables, ConnectorRefusal> {
        let table = &self.table;
        let version = qualified_build(table, self.qualified_version(executable))
            .map_err(|refusal| ConnectorRefusal::new(refusal.to_string()))?;
        if table.transport != BrokerTransport::Stdio {
            return Err(ConnectorRefusal::new(
                "the gateway reads a backend over its standard streams, and the table's transport \
                 is another",
            ));
        }
        let kr_plugin_sdk::connector::Framing::LineDelimitedJson { max_message_bytes } =
            &table.framing
        else {
            return Err(ConnectorRefusal::new(
                "the gateway reads one JSON document per line, and the table frames messages \
                 another way",
            ));
        };
        let ResponseCorrelation::MatchingId { id_path } = &table.response_correlation else {
            return Err(ConnectorRefusal::new(
                "the gateway matches a response to its request by the identifier the response \
                 repeats, and the table correlates them by order",
            ));
        };
        let member = |path: &FieldPath, what: &str| match path.segments.as_slice() {
            [FieldSegment::Member { name }] => Ok(name.clone()),
            _ => Err(ConnectorRefusal::new(format!(
                "the gateway reads {what} as one top-level member, and the table's path is another"
            ))),
        };
        let request_id_field = member(&table.request_id_path, "a request's identifier")?;
        let method_field = member(&table.method_path, "a message's method")?;
        let response_id_field = member(id_path, "a response's identifier")?;
        let messages = table.messages.as_ref().ok_or_else(|| {
            ConnectorRefusal::new(
                "the table names no message members (messages), so it is not a backend's",
            )
        })?;
        if table.methods.len() > MAX_TABLE_METHODS {
            return Err(ConnectorRefusal::new(format!(
                "the gateway interprets at most {MAX_TABLE_METHODS} methods, and the table \
                 classifies {}",
                table.methods.len()
            )));
        }
        // Everything except the per-method routes is judged first, so a table the gateway cannot
        // read is refused for that; a table that reads is served only when it declares a tested
        // volatile forwarding mode. Either refusal runs the program as typed.
        if let Some(refusal) = self.volatile_forwarding_refusal() {
            return Err(refusal);
        }
        let mut entries = Vec::with_capacity(table.methods.len());
        for classified in &table.methods {
            let route = table
                .routes
                .iter()
                .find(|route| route.method == classified.method)
                .ok_or_else(|| {
                    ConnectorRefusal::new(format!(
                        "{} is classified and has no route, so the gateway cannot name it as the \
                         wire does",
                        classified.method
                    ))
                })?;
            let method = UpstreamMethod::new(route.wire_name.as_str()).map_err(|error| {
                ConnectorRefusal::new(format!(
                    "the wire name {:?} of {} is not a method name the gateway can hold: {error}",
                    route.wire_name, route.method
                ))
            })?;
            // The member of an answer's result that carries the decision, for a request the table
            // answers as a response; no other method is one the core writes an answer for.
            let answer_member = table
                .decision_response
                .as_ref()
                .filter(|response| response.answers.contains(&classified.method))
                .map(|response| response.result_member.clone());
            entries.push(DeclarativeEntry {
                method,
                class: native_class(classified.class),
                expects_response: true,
                reverse: Nullable::null(),
                approval_option_field: Nullable::from(answer_member),
            });
        }
        entries.sort_by(|first, second| first.method.cmp(&second.method));
        let mut compiled = DeclarativeTable {
            plugin_id: self.package.plugin_id.clone(),
            publisher_id: self.package.publisher_id.clone(),
            table_version: MethodTableVersion::new(1),
            upstream_protocol_version: version.to_owned(),
            digest: Digest256::from_bytes([0; 32]),
            framing: NativeFraming::JsonLines,
            request_id_field,
            response_id_field,
            method_field,
            params_field: messages.params.clone(),
            result_field: messages.result.clone(),
            error_field: messages.error.clone(),
            entries,
        };
        compiled.digest = compiled.canonical_digest().map_err(|error| {
            ConnectorRefusal::new(format!("the compiled table will not encode: {error}"))
        })?;
        compiled.qualify(version).map_err(|error| {
            ConnectorRefusal::new(format!(
                "the compiled table is not one the gateway interprets: {error}"
            ))
        })?;
        // The rich table lists exactly the operations the table spells: an operation it does not
        // declare is one this host does not send, and a table that declares none lists none.
        let reading = Reading::compile(table, self.offered_decisions());
        let rich = RichMethodTable {
            table_version: MethodTableVersion::new(1),
            upstream_protocol_version: version.to_owned(),
            entries: reading.rich_entries(),
        };
        rich.qualify(version).map_err(|error| {
            ConnectorRefusal::new(format!(
                "the compiled rich table is not one the gateway interprets: {error}"
            ))
        })?;
        let declared = max_message_bytes.get();
        Ok(NativeTables {
            table: compiled,
            rich,
            reading: Arc::new(reading),
            protocol_version: version.to_owned(),
            framing: Framing::within(
                NativeFraming::JsonLines,
                usize::try_from(declared).unwrap_or(usize::MAX),
            ),
        })
    }

    /// Returns the command integration the verified manifest declares, where it declares one and
    /// the installation holds `command_integration.launch`.
    #[must_use]
    pub const fn integration(&self) -> Option<&ConnectorCommand> {
        self.integration.as_ref()
    }

    /// Returns the launch probe the verified manifest declares, where it declares one and the
    /// installation holds `launch.probe`.
    ///
    /// What an installation grants is read each time a connector is assembled, so a probe whose
    /// capability was withdrawn is not run by the next launch.
    #[must_use]
    pub const fn launch_probe(&self) -> Option<&LaunchProbe> {
        self.launch_probe.as_ref()
    }

    /// Returns true when the installation granted this capability.
    #[must_use]
    pub fn granted(&self, capability: PluginCapability) -> bool {
        self.source.granted.contains(&capability)
    }

    /// Returns the native bridge installed for this connector's application, where one is.
    #[must_use]
    pub fn installed_bridge(&self) -> Option<InstalledBridge> {
        self.source.bridge.as_ref().map(|bridge| InstalledBridge {
            plugin_id: self.plugin_id(),
            application: bridge.application.clone(),
            surfaces: bridge.surfaces.clone(),
            forwarder: bridge.forwarder.clone(),
        })
    }

    /// Returns the one bridge a launch of this connector admits, decided without reading the
    /// integration's flags.
    ///
    /// A package that installs a native bridge gets the one its installation put in place, and
    /// none where the installation did not. A package that installs none gets, while its
    /// integration applies, its own hook on `forwarder`, the forwarder the installation registers
    /// (the caller falls back to the launcher's own `kr-hook` where none is): such a package's
    /// hooks come from the launch itself, as Qoder CLI's inline settings register them, naming the
    /// forwarder by the path the installation keeps current, or, in a package written before that
    /// path was written, by its own name.
    /// Whatever the flags say, a bridge is admitted only when it declares the package's own
    /// application and a surface this bridge has, and its process runs this bridge's forwarder.
    #[must_use]
    pub fn launch_bridge(&self, forwarder: &std::path::Path) -> Option<InstalledBridge> {
        if self.manifest.native_bridge.is_present() {
            return self.installed_bridge();
        }
        self.integration.as_ref()?;
        Some(InstalledBridge {
            plugin_id: self.plugin_id(),
            application: self.manifest.plugin_name.as_str().to_owned(),
            surfaces: std::iter::once(BridgeSurface::Hook).collect(),
            forwarder: forwarder.to_path_buf(),
        })
    }

    /// Returns the version a signed qualification record names for an executable with this digest,
    /// where one does.
    #[must_use]
    pub fn qualified_version(&self, digest: &Digest256) -> Option<&str> {
        self.source
            .qualified
            .iter()
            .find(|qualified| &qualified.digest == digest)
            .map(|qualified| qualified.version.as_str())
    }

    /// Returns true when one of the package's match rules recognises this executable.
    #[must_use]
    pub fn matches_executable(&self, path: &str) -> bool {
        self.manifest
            .match_rules
            .iter()
            .any(|rule| rule.executable.matches_path(path))
    }

    /// Returns true when one of the package's match rules recognises `command` in the directory
    /// the shell resolved it to, `executable` being the file it found there.
    ///
    /// A shell resolves a command name to the file of that name in a directory on its search path,
    /// so the rule's name is held to the command and its directories to where the file is: a rule
    /// that names the directory its application installs into does not recognise the same name
    /// anywhere else.
    #[must_use]
    pub fn recognises(&self, command: &str, executable: &str) -> bool {
        let executable = executable.replace('\\', "/");
        let Some((directory, file)) = executable.rsplit_once('/') else {
            return false;
        };
        // By the name a command is looked up by, by the name as it was typed, and by the file the
        // shell found where that is the same name: a rule's file stem may itself end in `.com`,
        // which the lookup name takes off, and a rule never recognises a file found for another name.
        self.matches_executable(&format!("{directory}/{}", lookup_name(command)))
            || self.matches_executable(&format!("{directory}/{command}"))
            || (lookup_name(file) == lookup_name(command) && self.matches_executable(&executable))
    }

    /// Returns the decisions a declarative interpretation offers: the ones the table's decisions
    /// map (through its decision destination or its decision response), in the table's order, each
    /// labelled as the package's answer action labels that choice, or with its own name where the
    /// action names none.
    #[must_use]
    pub fn offered_decisions(&self) -> Vec<OfferedDecision> {
        let decisions = self.table.decisions();
        if decisions.is_empty() {
            return Vec::new();
        }
        let choices =
            self.manifest
                .actions
                .iter()
                .find_map(|action| match &action.implementation {
                    ActionImplementation::DecisionDestination { decision } => action
                        .parameters
                        .parameters
                        .iter()
                        .find(|parameter| &parameter.name == decision)
                        .and_then(|parameter| match &parameter.kind {
                            ParameterKind::Choice { choices } => Some(choices),
                            _ => None,
                        }),
                    _ => None,
                });
        decisions
            .iter()
            .map(|mapped| {
                let label = choices
                    .and_then(|choices| {
                        choices
                            .iter()
                            .find(|choice| choice.id == mapped.decision)
                            .map(|choice| choice.label.to_string())
                    })
                    .unwrap_or_else(|| mapped.decision.to_string());
                OfferedDecision {
                    option_id: mapped.decision.to_string(),
                    label,
                }
            })
            .collect()
    }
}

/// The projection schema a request read from a connector's own decision destination is written
/// against.
pub const DECISION_SCHEMA: &str = "kalareach.decision/1";

/// Returns the projection schema a component's decoded request is written against.
///
/// It is the plugin contract's own, named for the WIT version this build speaks
/// (`kalareach.plugin.decoded-request/<WIT version>`): the worker writes it when it converts what a
/// component decoded, and a component cannot choose it.
#[must_use]
pub fn component_schema() -> String {
    format!(
        "kalareach.plugin.decoded-request/{}",
        kr_plugin_sdk::version::WIT_VERSION
    )
}

/// Returns the decoding trust an installation's grants give its connector's package, where they
/// give any.
///
/// The trust is derived from what the installation was granted and from the installed package's
/// own connector table, and never from anything a component reports: none unless `approval.decode`
/// is granted; the package, publisher and installed hash are the installed package's; the methods
/// are the wire names of the routes that carry, towards this host, what the table answers (the
/// request a decision destination answers, or each request a decision response answers); the
/// schemas are [`DECISION_SCHEMA`], and [`component_schema`] as well when the package ships a
/// component; at most as many decisions as the table maps; and it may encode an answer exactly
/// when `approval.respond` is granted.
///
/// The table's decisions are the one statement of which routed request asks for a decision, so a
/// package whose table answers none is given no trust here.
#[must_use]
pub fn decoding_trust(connector: &InstalledConnector, now: TimestampMs) -> Option<DecodingTrust> {
    if !connector.granted(PluginCapability::ApprovalDecode) {
        return None;
    }
    let table = connector.table();
    // The requests the table's answers resolve: the one a decision destination answers, or each one
    // a decision response answers.
    let answered = table.approval_methods();
    if answered.is_empty() {
        return None;
    }
    let methods: CanonicalSet<UpstreamMethod> = table
        .routes
        .iter()
        .filter(|route| {
            answered.contains(&&route.method) && route.direction != RouteDirection::HostToUpstream
        })
        .filter_map(|route| UpstreamMethod::new(route.wire_name.clone()).ok())
        .collect();
    if methods.is_empty() {
        return None;
    }
    let mut schema_versions: CanonicalSet<String> =
        std::iter::once(DECISION_SCHEMA.to_owned()).collect();
    if connector.manifest().has_component() {
        schema_versions.insert(component_schema());
    }
    let package = connector.package();
    Some(DecodingTrust {
        plugin_id: package.plugin_id.clone(),
        publisher_id: package.publisher_id.clone(),
        package_digest: package.package_digest,
        methods,
        schema_versions,
        max_decisions: U64::new(u64::try_from(table.decisions().len()).unwrap_or(u64::MAX)),
        may_encode_response: connector.granted(PluginCapability::ApprovalRespond),
        granted_at: now,
    })
}

/// Why a connector's table is not qualified for the build that runs.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NotQualified {
    /// No signed qualification record names the executable, so its version is unknown.
    #[error(
        "no signed qualification record names the executable running, so its version is unknown \
         and the connector's table is not qualified against it"
    )]
    UnknownBuild,
    /// The version a signed record names is outside the table's qualified range.
    #[error("the connector's table is not qualified for version {version} of {protocol}")]
    OutsideRange {
        /// The version the signed record names.
        version: String,
        /// The upstream protocol the table is qualified against.
        protocol: String,
    },
}

/// Tests whether `table` is qualified for the build whose signed record names `version`, and gives
/// the version back where it is.
///
/// This is the one test of a qualified build: the gateway's tables, a channel's opening and the
/// read of an agent's terminal commands all make it here. A build is qualified when a signed
/// record names the executable's digest, which is where `version` comes from, and that version is
/// inside the range the table was qualified for. A version that is not a version is outside it.
///
/// # Errors
///
/// Returns [`NotQualified::UnknownBuild`] where `version` is `None`, and
/// [`NotQualified::OutsideRange`] where the table's range does not admit it.
pub fn qualified_build<'a>(
    table: &kr_plugin_sdk::connector::ConnectorManifest,
    version: Option<&'a str>,
) -> Result<&'a str, NotQualified> {
    let version = version.ok_or(NotQualified::UnknownBuild)?;
    let qualified = kr_plugin_sdk::version::PackageVersion::parse(version)
        .is_ok_and(|parsed| table.protocol.qualified_range.admits(&parsed));
    if qualified {
        Ok(version)
    } else {
        Err(NotQualified::OutsideRange {
            version: version.to_owned(),
            protocol: table.protocol.name.to_string(),
        })
    }
}

/// The connectors this worker may launch and serve: every connector an installation handed over,
/// and, by the command each integration resolves, the ones that integrate a command.
#[derive(Debug, Default)]
pub struct ConnectorSources {
    held: RwLock<Held>,
}

/// One whole set, replaced at once.
#[derive(Debug, Default)]
struct Held {
    /// Every connector read and not refused, whether or not it integrates a command.
    connectors: Vec<Arc<InstalledConnector>>,
    /// The connectors whose integration applies, by the command it resolves.
    by_command: BTreeMap<String, Arc<InstalledConnector>>,
    /// The frame of the admissions snapshot these came from, where one did.
    frame: Option<kr_protocol::admission::FrameId>,
}

impl ConnectorSources {
    /// An empty set: nothing is integrated until an installation hands one over.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns true while no connector has been handed over.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .connectors
            .is_empty()
    }

    /// Replaces the whole set with what the installation handed over now.
    ///
    /// Every source is read and checked; one that fails is left out and returned with its
    /// reason. A connector that integrates no command is held and resolves no
    /// command. Two packages that integrate one command name are both left out, because nothing
    /// here can say which of them a person meant.
    pub fn replace(
        &self,
        sources: Vec<ConnectorSource>,
    ) -> Vec<(ConnectorSource, ConnectorRefusal)> {
        let mut refused = Vec::new();
        let mut read = Vec::new();
        for source in sources {
            match InstalledConnector::read(source.clone()) {
                Ok(connector) => read.push(Arc::new(connector)),
                Err(refusal) => refused.push((source, refusal)),
            }
        }
        refused.extend(
            self.replace_read(read, None)
                .into_iter()
                .map(|(connector, refusal)| (connector.source.clone(), refusal)),
        );
        refused
    }

    /// Replaces the whole set with connectors already read and checked, from the admissions
    /// snapshot of `frame` where one handed them over.
    ///
    /// A connector that integrates no command is held and resolves no command. Two
    /// that integrate one command name are both left out and returned with the reason, because
    /// nothing here can say which of them a person meant.
    pub fn replace_read(
        &self,
        read: Vec<Arc<InstalledConnector>>,
        frame: Option<kr_protocol::admission::FrameId>,
    ) -> Vec<(Arc<InstalledConnector>, ConnectorRefusal)> {
        let mut refused = Vec::new();
        let mut connectors = Vec::new();
        let mut integrating: BTreeMap<String, Vec<Arc<InstalledConnector>>> = BTreeMap::new();
        for connector in read {
            // By the name a command is looked up by, so two packages whose commands one platform
            // reads as the same name are the conflict they are there.
            match connector
                .integration()
                .map(|integration| lookup_name(&integration.command).into_owned())
            {
                Some(command) => integrating.entry(command).or_default().push(connector),
                None => connectors.push(connector),
            }
        }
        let mut by_command = BTreeMap::new();
        for (command, mut claimed) in integrating {
            if claimed.len() == 1 {
                if let Some(connector) = claimed.pop() {
                    connectors.push(Arc::clone(&connector));
                    by_command.insert(command, connector);
                }
                continue;
            }
            let packages: Vec<String> = claimed
                .iter()
                .map(|connector| connector.plugin_id().to_string())
                .collect();
            for connector in claimed {
                refused.push((
                    connector,
                    ConnectorRefusal::new(format!(
                        "{command:?} is integrated by {}, and one command resolves to one \
                         connector",
                        packages.join(" and ")
                    )),
                ));
            }
        }
        *self
            .held
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Held {
            connectors,
            by_command,
            frame,
        };
        refused
    }

    /// Returns the connector whose integration resolves this command name, where one does, with
    /// the frame of the admissions snapshot it came from: what a binding made for its launch is
    /// decided at.
    #[must_use]
    pub fn for_command_at(
        &self,
        command: &str,
    ) -> Option<(
        Arc<InstalledConnector>,
        Option<kr_protocol::admission::FrameId>,
    )> {
        let held = self
            .held
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        held.by_command
            .get(&*lookup_name(command))
            .map(|connector| (Arc::clone(connector), held.frame))
    }

    /// Returns the connector whose integration resolves this command name, where one does.
    #[must_use]
    pub fn for_command(&self, command: &str) -> Option<Arc<InstalledConnector>> {
        self.held
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_command
            .get(&*lookup_name(command))
            .cloned()
    }

    /// Returns the connector of the package a binding runs, where this worker holds one.
    ///
    /// A package is the identifier, the publisher and the hash together, so a binding of one
    /// release finds that release's table and no other's.
    #[must_use]
    pub fn for_package(&self, package: &PackageIdentity) -> Option<Arc<InstalledConnector>> {
        self.held
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .connectors
            .iter()
            .find(|connector| connector.package() == package)
            .cloned()
    }

    /// Returns what a person could start an agent with: one offer for each distinct command among
    /// the connectors held, in the order of the command.
    ///
    /// Where connectors give one command, the one whose integration applies wins, then one that
    /// declares an integration the installation did not grant, then the one whose plugin identifier
    /// sorts first, so the answer is the same after a restart. Nothing here says the executable is
    /// installed: the shell finds out when the command runs.
    #[must_use]
    pub fn launch_offers(&self) -> Vec<LaunchOffer> {
        struct Candidate<'a> {
            rank: (bool, bool, String),
            connector: &'a Arc<InstalledConnector>,
            command: String,
        }
        let held = self
            .held
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut chosen: BTreeMap<String, Candidate<'_>> = BTreeMap::new();
        for connector in &held.connectors {
            let Some(command) = connector.offered_command() else {
                continue;
            };
            let rank = (
                connector.integration().is_none(),
                connector.manifest().command_integration.is_none(),
                connector.plugin_id().to_string(),
            );
            let candidate = Candidate {
                rank,
                connector,
                command,
            };
            match chosen.entry(lookup_name(&candidate.command).into_owned()) {
                std::collections::btree_map::Entry::Vacant(vacant) => {
                    vacant.insert(candidate);
                }
                std::collections::btree_map::Entry::Occupied(mut occupied) => {
                    if candidate.rank < occupied.get().rank {
                        occupied.insert(candidate);
                    }
                }
            }
        }
        chosen
            .into_values()
            .map(|candidate| LaunchOffer {
                plugin_id: candidate.connector.plugin_id(),
                label: candidate
                    .connector
                    .manifest()
                    .display_name
                    .as_str()
                    .to_owned(),
                command: LaunchCommand::Arguments(vec![candidate.command]),
            })
            .collect()
    }
}

/// Builds connector packages the way the catalogue's store extracts one, for this host's tests.
///
/// A `Shape` says what a package is. Claude Code's has its Channels table with the decision
/// destination that answers a relayed tool approval, and the three bridge files core pins; the
/// Gemini CLI, Qoder CLI and Codex shapes have the integration they release and, for Codex, the
/// table of its application server. Every manifest names each file by digest and declares the
/// package's command integration. A package is written under `root` as `packages/<hash>/`, and what
/// comes back is the source an installation would hand over for it. It is compiled away in every
/// shipped build.
#[cfg(feature = "testing")]
pub mod fixture {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use kr_plugin_sdk::capability::PluginCapability;
    use kr_plugin_sdk::digest::PayloadDigest;
    use kr_protocol::scalars::Digest256;

    use super::{BridgeFacts, ConnectorSource};

    /// The digest of the Claude Code executable the connector is qualified against, macOS arm64.
    pub const QUALIFIED_DIGEST: [u8; 32] = [
        0xbd, 0x24, 0x56, 0x62, 0xfb, 0x8a, 0x0e, 0x32, 0x1b, 0x3b, 0xf1, 0x33, 0xe9, 0x30, 0x37,
        0x1d, 0x65, 0x63, 0xc3, 0x87, 0x52, 0x78, 0x85, 0xf3, 0x0b, 0x26, 0x13, 0xae, 0xf3, 0xba,
        0x14, 0xd6,
    ];
    use crate::broker::bridge::BridgeSurface;

    /// The command Claude Code's released integration resolves.
    pub const COMMAND: &str = "claude";

    /// The absolute path to the forwarder that a test package's native bridge names, in the form
    /// this platform calls absolute. Nothing starts it.
    pub const FORWARDER: &str = if cfg!(windows) {
        r"C:\opt\kalareach\bin\kr-hook.exe"
    } else {
        "/opt/kalareach/bin/kr-hook"
    };

    /// The flag and value that load the package's channel, each one element, as Claude Code's
    /// released integration declares them.
    pub const FLAGS: [&str; 2] = [
        "--dangerously-load-development-channels",
        "plugin:kalareach-channels@skills-dir",
    ];

    /// The upstream version the fixture's table is qualified for.
    pub const QUALIFIED_VERSION: &str = "2.1.278";

    const HOOKS: &[u8] = include_bytes!("../../../../fixtures/bridges/claude-code/hooks.json");
    const SERVERS: &[u8] =
        include_bytes!("../../../../fixtures/bridges/claude-code/mcp-servers.json");
    const PLUGIN: &[u8] =
        include_bytes!("../../../../fixtures/bridges/claude-code/plugin-manifest.json");
    const QODER_FLAGS: &[u8] = include_bytes!("../../../../fixtures/bridges/qoder-cli/flags.json");

    /// The manifests of the released Claude Code, Gemini CLI and Qoder CLI packages, as core pins
    /// them: the test packages declare the command integrations these declare.
    const RELEASED_CLAUDE_CODE: &[u8] = include_bytes!(
        "../../../../fixtures/plugins/released/kalareach/claude-code/0.5.0/plugin.json"
    );
    const RELEASED_GEMINI_CLI: &[u8] = include_bytes!(
        "../../../../fixtures/plugins/released/kalareach/gemini-cli/0.5.0/plugin.json"
    );
    const RELEASED_QODER_CLI: &[u8] = include_bytes!(
        "../../../../fixtures/plugins/released/kalareach/qoder-cli/0.5.0/plugin.json"
    );

    /// The `command_integration` member of a released package's manifest.
    fn released_integration(manifest: &[u8]) -> serde_json::Value {
        let manifest: serde_json::Value =
            serde_json::from_slice(manifest).expect("the pinned manifest is JSON");
        manifest["command_integration"].clone()
    }

    /// The example declarative package the committed development catalogue publishes: a manifest,
    /// a presentation and two assets, and no connector table.
    const DECLARATIVE: [(&str, &[u8]); 4] = [
        (
            kr_plugin_sdk::package::MANIFEST_FILE,
            include_bytes!(
                "../../../../fixtures/plugins/catalogue/development/targets/packages/kalareach/example-declarative/0.1.0/plugin.json"
            ),
        ),
        (
            "presentation.json",
            include_bytes!(
                "../../../../fixtures/plugins/catalogue/development/targets/packages/kalareach/example-declarative/0.1.0/presentation.json"
            ),
        ),
        (
            "README.md",
            include_bytes!(
                "../../../../fixtures/plugins/catalogue/development/targets/packages/kalareach/example-declarative/0.1.0/README.md"
            ),
        ),
        (
            "fixtures/visibility.json",
            include_bytes!(
                "../../../../fixtures/plugins/catalogue/development/targets/packages/kalareach/example-declarative/0.1.0/fixtures/visibility.json"
            ),
        ),
    ];

    /// Writes the example declarative package under `root` as the store extracts it, named
    /// `plugin_name` and recognising an executable named `stem` by a rule of `confidence`, and
    /// returns what an installation hands over for it, granting the three capabilities it asks
    /// for. It carries no connector table, so it reads as a package and never as a connector.
    ///
    /// # Errors
    ///
    /// Returns what writing a file returned.
    ///
    /// # Panics
    ///
    /// When the committed manifest is not the example's, which a change to the fixture would make
    /// it.
    pub fn declarative_package(
        root: &Path,
        plugin_name: &str,
        stem: &str,
        confidence: kr_plugin_sdk::matching::MatchConfidence,
    ) -> std::io::Result<ConnectorSource> {
        declarative_package_with(root, plugin_name, |manifest| {
            manifest["match_rules"][0]["executable"]["file_stem"] = serde_json::json!(stem);
            manifest["match_rules"][0]["confidence"] =
                serde_json::to_value(confidence).expect("a confidence encodes");
        })
    }

    /// Writes the example declarative package as [`declarative_package`] does, named `plugin_name`,
    /// after `edit` has changed its manifest: another publisher, another rule.
    ///
    /// # Errors
    ///
    /// Returns what writing a file returned.
    ///
    /// # Panics
    ///
    /// When the committed manifest is not the example's, which a change to the fixture would make
    /// it.
    pub fn declarative_package_with(
        root: &Path,
        plugin_name: &str,
        edit: impl FnOnce(&mut serde_json::Value),
    ) -> std::io::Result<ConnectorSource> {
        let mut manifest: serde_json::Value =
            serde_json::from_slice(DECLARATIVE[0].1).expect("the committed manifest is JSON");
        manifest["plugin_name"] = serde_json::json!(plugin_name);
        edit(&mut manifest);
        let manifest = serde_json::to_string_pretty(&manifest).expect("a manifest encodes");
        let digest = PayloadDigest::of(manifest.as_bytes());
        let directory = root.join("packages").join(digest.to_string());
        std::fs::create_dir_all(directory.join("fixtures"))?;
        std::fs::write(
            directory.join(kr_plugin_sdk::package::MANIFEST_FILE),
            manifest,
        )?;
        for (path, bytes) in &DECLARATIVE[1..] {
            std::fs::write(directory.join(path), bytes)?;
        }
        Ok(ConnectorSource {
            package_digest: Digest256::from_bytes(*digest.as_bytes()),
            package_dir: directory,
            bridge: None,
            granted: [
                PluginCapability::MetadataMatch,
                PluginCapability::DeclarativePresentation,
                PluginCapability::BrokerSemanticEvents,
            ]
            .into_iter()
            .collect(),
            qualified: Vec::new(),
        })
    }

    /// What one test package is.
    #[derive(Clone, Debug)]
    pub struct Shape {
        /// The package's name under the `kalareach` publisher, which its table names too.
        pub plugin_name: &'static str,
        /// The name a person reads.
        pub display_name: &'static str,
        /// The executable name the package's one match rule recognises.
        pub executable: &'static str,
        /// The directories that rule requires the executable to be in, innermost last.
        pub directory: &'static [&'static str],
        /// The manifest's `command_integration` member, where it carries one.
        pub integration: Option<serde_json::Value>,
        /// The manifest's `launch_probe` member, where it carries one.
        pub launch_probe: Option<serde_json::Value>,
        /// Whether the package installs Claude Code's native bridge and the installation put it
        /// in place.
        pub native_bridge: bool,
        /// Whether the package ships a component.
        pub component: bool,
        /// Whether the package ships a table the worker's gateway reads over a backend's
        /// standard streams, in place of the Channels table, and declares no action.
        pub gateway: bool,
        /// Whether that table declares a tested volatile forwarding mode, which the worker's
        /// gateway needs of a connector before it serves one.
        pub volatile_forwarding: bool,
        /// Whether the gateway table answers the approvals its application asks as a response to
        /// the request and says where its stream names the conversation and the turn, and the
        /// package asks for the approval grants and declares the action that answers.
        pub answers: bool,
        /// The hook events the package's connector table declares, as JSON, where it declares
        /// any: the package then states an `sdk_range` from the SDK version the member arrived at.
        pub hook_events: Option<serde_json::Value>,
        /// The launch variables the package's connector table declares, as JSON, where it
        /// declares any: the package then states an `sdk_range` that starts at the SDK this crate
        /// implements, which admits no SDK before the member arrived.
        pub launch_variables: Option<serde_json::Value>,
        /// The manifest's `attachments` member, where the package contributes attachments: its
        /// table's `prompt_submit` then says where those files go, and the package states an
        /// `sdk_range` that starts at this crate's own SDK, which carries that member.
        pub attachments: Option<serde_json::Value>,
    }

    impl Shape {
        /// Claude Code's package: the released integration, its channel's two flags, and its
        /// native bridge in place.
        #[must_use]
        pub fn claude_code() -> Self {
            Self {
                plugin_name: "claude-code",
                display_name: "Claude Code",
                executable: COMMAND,
                directory: &[],
                integration: Some(released_integration(RELEASED_CLAUDE_CODE)),
                launch_probe: None,
                native_bridge: true,
                component: false,
                gateway: false,
                volatile_forwarding: false,
                answers: false,
                hook_events: None,
                launch_variables: None,
                attachments: None,
            }
        }

        /// A Gemini CLI package written for launch variables: its connector table declares
        /// `GEMINI_CLI_NO_RELAUNCH` set to `1`, which its integration sets, under a range that
        /// admits no SDK before the member arrived. `1` is not the pair the compiled list holds, so
        /// only the declaration permits it.
        #[must_use]
        pub fn gemini_cli_declaring() -> Self {
            let mut integration = released_integration(RELEASED_GEMINI_CLI);
            integration["variables"] =
                serde_json::json!([{ "name": "GEMINI_CLI_NO_RELAUNCH", "value": "1" }]);
            Self {
                integration: Some(integration),
                launch_variables: Some(serde_json::json!([{
                    "name": "GEMINI_CLI_NO_RELAUNCH",
                    "value": "1",
                    "reason": "Keeps the session in the process that was launched"
                }])),
                ..Self::gemini_cli(&[])
            }
        }

        /// A Gemini CLI package whose integration is the released one, which sets
        /// `GEMINI_CLI_NO_RELAUNCH=true`, with `flags` in place of the flags it declares (none),
        /// and no bridge in place.
        #[must_use]
        pub fn gemini_cli(flags: &[&str]) -> Self {
            let mut integration = released_integration(RELEASED_GEMINI_CLI);
            integration["flags"] = serde_json::json!(flags);
            Self {
                plugin_name: "gemini-cli",
                display_name: "Gemini CLI",
                executable: "gemini",
                directory: &[],
                integration: Some(integration),
                launch_probe: None,
                native_bridge: false,
                component: false,
                gateway: false,
                volatile_forwarding: false,
                answers: false,
                hook_events: None,
                launch_variables: None,
                attachments: None,
            }
        }

        /// A Codex-shaped package: the terminal is pointed at the worker's gateway by `--remote
        /// {gateway}`, the application's server is the backend the worker starts, and the table is
        /// the one the gateway reads over that server's standard streams. It declares no action.
        #[must_use]
        pub fn codex_backend() -> Self {
            Self {
                plugin_name: "codex",
                display_name: "Codex CLI",
                executable: "codex",
                directory: &[],
                integration: Some(serde_json::json!({
                    "command": "codex",
                    "flags": ["--remote", "{gateway}"],
                    "variables": [],
                    "grant_statement": "Starts the Codex app server as the session's backend and points the terminal at it.",
                    "backend": {
                        "arguments": ["app-server", "--listen", "stdio://"],
                        "launching_words": ["resume", "fork"]
                    }
                })),
                launch_probe: None,
                native_bridge: false,
                component: false,
                gateway: true,
                volatile_forwarding: true,
                answers: false,
                hook_events: None,
                launch_variables: None,
                attachments: None,
            }
        }

        /// The same Codex-shaped package, whose table answers an approval as the response to the
        /// request it asks and reads the thread and turn out of the application's stream.
        #[must_use]
        pub fn codex_backend_answering() -> Self {
            Self {
                answers: true,
                hook_events: None,
                ..Self::codex_backend()
            }
        }

        /// The same Codex-shaped package, which contributes attachments: its manifest declares an
        /// upload to the upstream of `application/octet-stream` files of at most 1,024 bytes, two
        /// to a draft, that stay in this environment, and its table's `prompt_submit` appends one
        /// `localImage` item with the file's path to the prompt's `input`.
        #[must_use]
        pub fn codex_backend_attaching() -> Self {
            Self {
                attachments: Some(serde_json::json!({
                    "accepted_media_types": ["application/octet-stream"],
                    "max_bytes": "1024",
                    "max_count": 2,
                    "insertion": "upstream_upload",
                    "external_destination": null
                })),
                ..Self::codex_backend_answering()
            }
        }

        /// A Qoder CLI package whose integration is the released one, which adds the two launch
        /// elements core pins to register the forwarder's hook, with no bridge in place.
        #[must_use]
        pub fn qoder_cli() -> Self {
            Self {
                plugin_name: "qoder-cli",
                display_name: "Qoder CLI",
                executable: "qodercli",
                directory: &[],
                integration: Some(released_integration(RELEASED_QODER_CLI)),
                launch_probe: None,
                native_bridge: false,
                component: false,
                gateway: false,
                volatile_forwarding: false,
                answers: false,
                hook_events: None,
                launch_variables: None,
                attachments: None,
            }
        }
    }

    /// A package of an application that declares a launch probe and no command integration, as
    /// Codex CLI's does: the application's own diagnostic, run with the launch's configuration
    /// options, and the check of what it prints that holds the sandbox it will use.
    #[must_use]
    pub fn probing(probe: serde_json::Value) -> Shape {
        Shape {
            plugin_name: "codex",
            display_name: "Codex CLI",
            executable: "codex",
            directory: &[],
            integration: None,
            launch_probe: Some(probe),
            native_bridge: false,
            component: false,
            gateway: false,
            volatile_forwarding: false,
            answers: false,
            hook_events: None,
            launch_variables: None,
            attachments: None,
        }
    }

    /// A manifest's `launch_probe` member that reads the sandbox backend from the diagnostic
    /// Codex CLI prints, as the pinned build does.
    #[must_use]
    pub fn codex_probe(arguments: &[&str]) -> serde_json::Value {
        serde_json::json!({
            "arguments": arguments,
            "carried_options": ["-c", "--config", "--enable", "--disable"],
            "mode": "/checks/sandbox.helpers/details/sandbox backend",
            "refused_in_service_session": ["elevated"],
            "grant_statement": "Reads which sandbox the application will use before a launch."
        })
    }

    /// The two launch elements core pins for Qoder CLI: `--settings`, and its inline hooks.
    ///
    /// # Panics
    ///
    /// Panics when the pinned file is not a list of text.
    #[must_use]
    pub fn qoder_flags() -> Vec<String> {
        serde_json::from_slice(QODER_FLAGS).expect("the pinned flags are a list of text")
    }

    /// A manifest's `command_integration` member.
    #[must_use]
    pub fn declaration(
        command: &str,
        flags: &[&str],
        variables: &[(&str, &str)],
    ) -> serde_json::Value {
        serde_json::json!({
            "command": command,
            "flags": flags,
            "variables": variables
                .iter()
                .map(|(name, value)| serde_json::json!({ "name": name, "value": value }))
                .collect::<Vec<_>>(),
            "grant_statement": "Starts the agent in KalaReach sessions with what its bridge needs."
        })
    }

    /// Claude Code's Channels table.
    #[must_use]
    pub fn connector_json() -> String {
        connector_json_for("kalareach/claude-code")
    }

    /// The Channels table, for the package `plugin_id`.
    fn connector_json_for(plugin_id: &str) -> String {
        let path = |names: &[&str]| {
            serde_json::json!({
                "segments": names
                    .iter()
                    .map(|name| serde_json::json!({ "type": "member", "name": name }))
                    .collect::<Vec<_>>()
            })
        };
        let table = serde_json::json!({
            "manifest_version": 1,
            "plugin_id": plugin_id,
            "protocol": {
                "name": "claude-code-channels",
                "qualified_range": format!("={QUALIFIED_VERSION}"),
                "tested_version": QUALIFIED_VERSION
            },
            "transport": "private_socket",
            "framing": { "type": "line_delimited_json", "max_message_bytes": "1048576" },
            "request_id_path": path(&["params", "request_id"]),
            "method_path": path(&["method"]),
            "response_correlation": { "type": "matching_id", "id_path": path(&["params", "request_id"]) },
            "routes": [
                { "method": "channel.event", "wire_name": "notifications/claude/channel", "direction": "host_to_upstream" },
                { "method": "channel.permission-request", "wire_name": "notifications/claude/channel/permission_request", "direction": "upstream_to_host" },
                { "method": "channel.permission", "wire_name": "notifications/claude/channel/permission", "direction": "host_to_upstream" }
            ],
            "methods": [
                { "method": "channel.event", "class": "mutation", "evidence": "Delivers a message into the session" },
                { "method": "channel.permission-request", "class": "mutation", "evidence": "A tool call the session is waiting on" },
                { "method": "channel.permission", "class": "mutation", "evidence": "Answers the pending request named by request_id" }
            ],
            "decision_destination": {
                "answers": "channel.permission-request",
                "method": "channel.permission",
                "request_id_path": path(&["params", "request_id"]),
                "decision_path": path(&["params", "behavior"]),
                "decisions": [
                    { "decision": "allow", "value": "allow" },
                    { "decision": "deny", "value": "deny" }
                ]
            },
            "volatile_forwarding": false,
            "qualification_note": "A test fixture shaped like the Claude Code connector."
        });
        serde_json::to_string_pretty(&table).expect("a literal table encodes")
    }

    /// The upstream version the gateway fixture's table is qualified for.
    pub const GATEWAY_QUALIFIED_VERSION: &str = "0.155.1";

    /// A table the worker's gateway reads: one JSON document per line over the backend's standard
    /// streams, the members it reads a message by at the top level, and the methods a
    /// Codex-shaped application's session sends that its classes tell apart: one of each class,
    /// and a notification in each direction. It answers no approval. `volatile_forwarding` says
    /// whether the table declares a tested volatile forwarding mode.
    #[must_use]
    pub fn gateway_connector_json_for(plugin_id: &str, volatile_forwarding: bool) -> String {
        let path =
            |name: &str| serde_json::json!({ "segments": [{ "type": "member", "name": name }] });
        let table = serde_json::json!({
            "manifest_version": 1,
            "plugin_id": plugin_id,
            "protocol": {
                "name": "codex-app-server",
                "qualified_range": format!("={GATEWAY_QUALIFIED_VERSION}"),
                "tested_version": GATEWAY_QUALIFIED_VERSION
            },
            "transport": "stdio",
            "framing": { "type": "line_delimited_json", "max_message_bytes": "8388608" },
            "request_id_path": path("id"),
            "method_path": path("method"),
            "response_correlation": { "type": "matching_id", "id_path": path("id") },
            "messages": { "params": "params", "result": "result", "error": "error" },
            "routes": [
                { "method": "initialize", "wire_name": "initialize", "direction": "host_to_upstream" },
                { "method": "initialized", "wire_name": "initialized", "direction": "host_to_upstream" },
                { "method": "account.read", "wire_name": "account/read", "direction": "host_to_upstream" },
                { "method": "account.login.start", "wire_name": "account/login/start", "direction": "host_to_upstream" },
                { "method": "thread.list", "wire_name": "thread/list", "direction": "host_to_upstream" },
                { "method": "turn.start", "wire_name": "turn/start", "direction": "host_to_upstream" },
                { "method": "command.exec", "wire_name": "command/exec", "direction": "host_to_upstream" },
                { "method": "remote.control.status.changed", "wire_name": "remoteControl/status/changed", "direction": "upstream_to_host" }
            ],
            "methods": [
                { "method": "initialize", "class": "mutation", "evidence": "Negotiates what the connection may call" },
                { "method": "initialized", "class": "mutation", "evidence": "Completes the handshake the connection began" },
                { "method": "account.read", "class": "observation", "evidence": "Reads the account and changes none" },
                { "method": "account.login.start", "class": "credential", "evidence": "Carries the key or token a person signs in with" },
                { "method": "thread.list", "class": "observation", "evidence": "Reads the threads and changes none" },
                { "method": "turn.start", "class": "mutation", "evidence": "Starts a turn the agent acts on" },
                { "method": "command.exec", "class": "unsupported", "evidence": "Runs a command outside the agent's own approvals" },
                { "method": "remote.control.status.changed", "class": "observation", "evidence": "Reports the remote control status and changes none" }
            ],
            "decision_destination": null,
            "volatile_forwarding": volatile_forwarding,
            "qualification_note": "A test fixture shaped like the Codex connector."
        });
        serde_json::to_string_pretty(&table).expect("a literal table encodes")
    }

    /// The Codex-shaped table that also answers its approvals as a response and reads the stream:
    /// the routes and classifications of the methods an application server of that shape sends in
    /// a session, a decision response for the two approvals it asks, and an observation naming
    /// where its messages name a thread, a turn and a cleared request.
    #[must_use]
    pub fn gateway_connector_json_answering(plugin_id: &str, volatile_forwarding: bool) -> String {
        let mut table: serde_json::Value =
            serde_json::from_str(&gateway_connector_json_for(plugin_id, volatile_forwarding))
                .expect("the fixture table reads");
        let path = |names: &[&str]| {
            serde_json::json!({
                "segments": names
                    .iter()
                    .map(|name| serde_json::json!({ "type": "member", "name": name }))
                    .collect::<Vec<_>>()
            })
        };
        let routed = [
            (
                "thread.start",
                "thread/start",
                "host_to_upstream",
                "mutation",
                "Starts a thread",
            ),
            (
                "thread.resume",
                "thread/resume",
                "host_to_upstream",
                "mutation",
                "Loads a stored thread",
            ),
            (
                "thread.unsubscribe",
                "thread/unsubscribe",
                "host_to_upstream",
                "mutation",
                "Drops the connection's subscription",
            ),
            (
                "thread.started",
                "thread/started",
                "upstream_to_host",
                "observation",
                "Reports a thread began",
            ),
            (
                "thread.closed",
                "thread/closed",
                "upstream_to_host",
                "observation",
                "Reports a thread was unloaded",
            ),
            (
                "turn.started",
                "turn/started",
                "upstream_to_host",
                "observation",
                "Reports a turn began",
            ),
            (
                "turn.completed",
                "turn/completed",
                "upstream_to_host",
                "observation",
                "Reports a turn ended",
            ),
            (
                "item.agent-message.delta",
                "item/agentMessage/delta",
                "upstream_to_host",
                "observation",
                "Streams the agent's words",
            ),
            (
                "server-request.resolved",
                "serverRequest/resolved",
                "upstream_to_host",
                "observation",
                "Reports a request was answered or cleared",
            ),
            (
                "turn.steer",
                "turn/steer",
                "host_to_upstream",
                "mutation",
                "Adds input to the turn that is running",
            ),
            (
                "turn.interrupt",
                "turn/interrupt",
                "host_to_upstream",
                "mutation",
                "Stops the turn that is running",
            ),
            (
                "item.command-execution.request-approval",
                "item/commandExecution/requestApproval",
                "upstream_to_host",
                "mutation",
                "Asks whether a command may run",
            ),
            (
                "item.file-change.request-approval",
                "item/fileChange/requestApproval",
                "upstream_to_host",
                "mutation",
                "Asks whether a file change may apply",
            ),
        ];
        for (method, wire, direction, class, evidence) in routed {
            table["routes"].as_array_mut().expect("routes").push(
                serde_json::json!({ "method": method, "wire_name": wire, "direction": direction }),
            );
            table["methods"].as_array_mut().expect("methods").push(
                serde_json::json!({ "method": method, "class": class, "evidence": evidence }),
            );
        }
        table["decision_response"] = serde_json::json!({
            "answers": [
                "item.command-execution.request-approval",
                "item.file-change.request-approval"
            ],
            "result_member": "decision",
            "decisions": [
                { "decision": "accept", "value": "accept" },
                { "decision": "accept-for-session", "value": "acceptForSession" },
                { "decision": "decline", "value": "decline" },
                { "decision": "decline-and-stop", "value": "cancel" }
            ]
        });
        // The operations the core writes, as a server of this shape reads them: a prompt starts a
        // turn, a steer names the turn it expects to be running and a cancellation names the one
        // it stops. The queue is not declared.
        let input = serde_json::json!([{ "type": "text", "text": { "$": "text" } }]);
        table["operations"] = serde_json::json!({
            "prompt_submit": {
                "method": "turn.start",
                "params": { "threadId": { "$": "thread_id" }, "input": input },
                "reply_turn": path(&["result", "turn", "id"])
            },
            "turn_steer": {
                "method": "turn.steer",
                "params": {
                    "threadId": { "$": "thread_id" },
                    "expectedTurnId": { "$": "turn_id" },
                    "input": input
                },
                "reply_turn": path(&["result", "turnId"])
            },
            "turn_cancel": {
                "method": "turn.interrupt",
                "params": { "threadId": { "$": "thread_id" }, "turnId": { "$": "turn_id" } }
            }
        });
        table["observation"] = serde_json::json!({
            "selections": [
                {
                    "method": "thread.start",
                    "thread": path(&["result", "thread", "id"]),
                    "hidden_when": [
                        { "place": path(&["params", "ephemeral"]), "values": [true] },
                        { "place": path(&["params", "threadSource"]), "values": ["system"] }
                    ]
                },
                { "method": "thread.resume", "thread": path(&["result", "thread", "id"]) }
            ],
            "leaves": [
                { "method": "thread.unsubscribe", "thread": path(&["params", "threadId"]) },
                { "method": "thread.closed", "thread": path(&["params", "threadId"]) }
            ],
            "turn_started": {
                "method": "turn.started",
                "thread": path(&["params", "threadId"]),
                "turn": path(&["params", "turn", "id"])
            },
            "turn_ended": {
                "method": "turn.completed",
                "thread": path(&["params", "threadId"]),
                "turn": path(&["params", "turn", "id"])
            },
            "request_resolved": {
                "method": "server-request.resolved",
                "request_id": path(&["params", "requestId"])
            }
        });
        serde_json::to_string_pretty(&table).expect("a literal table encodes")
    }

    /// The answering Codex-shaped table that also routes the agent's own words: the notification
    /// that reports a completed item with its whole text, the condition that picks the agent's
    /// message among the items it reports, and the places of the thread, the item's identifier and
    /// the text. It is the table a connector qualified for the agent's words declares.
    #[must_use]
    pub fn gateway_connector_json_with_words(plugin_id: &str, volatile_forwarding: bool) -> String {
        let mut table: serde_json::Value = serde_json::from_str(&gateway_connector_json_answering(
            plugin_id,
            volatile_forwarding,
        ))
        .expect("the fixture table reads");
        let path = |names: &[&str]| {
            serde_json::json!({
                "segments": names
                    .iter()
                    .map(|name| serde_json::json!({ "type": "member", "name": name }))
                    .collect::<Vec<_>>()
            })
        };
        table["routes"]
            .as_array_mut()
            .expect("routes")
            .push(serde_json::json!({
                "method": "item.completed",
                "wire_name": "item/completed",
                "direction": "upstream_to_host"
            }));
        table["methods"]
            .as_array_mut()
            .expect("methods")
            .push(serde_json::json!({
                "method": "item.completed",
                "class": "observation",
                "evidence": "Reports a finished item and changes none"
            }));
        table["observation"]["agent_message"] = serde_json::json!({
            "method": "item.completed",
            "when": [
                { "place": path(&["params", "item", "type"]), "values": ["agentMessage"] }
            ],
            "thread": path(&["params", "threadId"]),
            "message": path(&["params", "item", "id"]),
            "text": path(&["params", "item", "text"])
        });
        serde_json::to_string_pretty(&table).expect("a literal table encodes")
    }

    /// The package's presentation: a document that names no action.
    #[must_use]
    pub fn presentation_json() -> String {
        serde_json::to_string_pretty(&serde_json::json!({
            "manifest_version": 1,
            "base_revision": "1",
            "nodes": [{
                "id": "session",
                "revision": "1",
                "body": { "kind": "markdown", "source": "Claude Code, with its channel and its hooks." }
            }],
            "voice": { "status_nodes": ["session"], "choice_controls": [], "detail_nodes": ["session"] }
        }))
        .expect("a literal presentation encodes")
    }

    fn payload(role: &str, path: &str, bytes: &[u8]) -> serde_json::Value {
        serde_json::json!({
            "role": role,
            "path": path,
            "digest": PayloadDigest::of(bytes).to_string(),
            "size_bytes": bytes.len().to_string(),
        })
    }

    /// Claude Code's manifest, naming each file by the digest of `files`.
    #[must_use]
    pub fn manifest_json(files: &[(&str, &str, Vec<u8>)]) -> String {
        manifest_for(&Shape::claude_code(), files)
    }

    /// The manifest of a package of `shape`, naming each file by the digest of `files`.
    fn manifest_for(shape: &Shape, files: &[(&str, &str, Vec<u8>)]) -> String {
        let digest_of = |wanted: &str| {
            files
                .iter()
                .find(|(_, path, _)| *path == wanted)
                .map(|(_, _, bytes)| PayloadDigest::of(bytes).to_string())
                .expect("the file is in the package")
        };
        let text = |name: &str| {
            serde_json::json!({
                "parameters": [{
                    "name": name,
                    "kind": { "type": "text", "max_length": 8000, "multiline": true },
                    "label": "Message",
                    "required": true
                }]
            })
        };
        let mut capabilities = vec![
            serde_json::json!({ "capability": "metadata.match", "reason": format!("Recognise {}", shape.display_name) }),
            serde_json::json!({ "capability": "presentation.declarative", "reason": "Show the session" }),
            serde_json::json!({ "capability": "broker.semantic_events", "reason": "Read the hooks' observations" }),
        ];
        if !shape.gateway {
            capabilities.push(serde_json::json!({ "capability": "upstream.action", "reason": "Deliver a message into the session" }));
        }
        if shape.native_bridge {
            capabilities.push(serde_json::json!({ "capability": "native_bridge.install", "reason": "Register the forwarder Claude Code starts" }));
        }
        if shape.gateway && shape.answers {
            capabilities.push(serde_json::json!({ "capability": "upstream.action", "reason": "Cancel the turn that is running" }));
        }
        if !shape.gateway || shape.answers {
            capabilities.push(serde_json::json!({ "capability": "approval.decode", "reason": "Recognise a relayed tool approval" }));
            capabilities.push(serde_json::json!({ "capability": "approval.respond", "reason": "Answer a relayed tool approval" }));
        }
        if shape.integration.is_some() {
            capabilities.push(serde_json::json!({ "capability": "command_integration.launch", "reason": "Start the agent with the flags its bridge needs" }));
        }
        if shape.launch_probe.is_some() {
            capabilities.push(serde_json::json!({ "capability": "launch.probe", "reason": "Read which sandbox the application will use before a launch" }));
        }
        let actions = if shape.gateway && shape.answers {
            serde_json::json!([{
                "id": "turn.cancel",
                "label": "Cancel the turn",
                "effect": "upstream.cancel",
                "implementation": { "type": "upstream_cancel" },
                "parameters": { "parameters": [] },
                "description": "Stop the turn that is running",
                "confirmation_required": false
            }, {
                "id": "approval.answer",
                "label": "Answer",
                "effect": "approval.respond",
                "implementation": { "type": "decision_destination", "decision": "decision" },
                "parameters": {
                    "parameters": [{
                        "name": "decision",
                        "kind": { "type": "choice", "choices": [
                            { "id": "accept", "label": "Allow once" },
                            { "id": "accept-for-session", "label": "Allow for the session" },
                            { "id": "decline", "label": "Decline" },
                            { "id": "decline-and-stop", "label": "Decline and stop" }
                        ] },
                        "label": "Decision",
                        "required": true
                    }]
                },
                "description": "Answer the approval the application is waiting on",
                "confirmation_required": false
            }])
        } else if shape.gateway {
            serde_json::json!([])
        } else {
            serde_json::json!([
                {
                    "id": "prompt.send",
                    "label": "Send",
                    "effect": "upstream.prompt",
                    "implementation": {
                        "type": "upstream_method",
                        "method": "channel.event",
                        "bindings": [{
                            "parameter": "text",
                            "field": { "segments": [
                                { "type": "member", "name": "params" },
                                { "type": "member", "name": "content" }
                            ] }
                        }]
                    },
                    "parameters": text("text"),
                    "description": "Deliver a message into the session",
                    "confirmation_required": false
                },
                {
                    "id": "approval.answer",
                    "label": "Answer",
                    "effect": "approval.respond",
                    "implementation": { "type": "decision_destination", "decision": "decision" },
                    "parameters": {
                        "parameters": [{
                            "name": "decision",
                            "kind": { "type": "choice", "choices": [
                                { "id": "allow", "label": "Allow" },
                                { "id": "deny", "label": "Deny" }
                            ] },
                            "label": "Decision",
                            "required": true
                        }]
                    },
                    "description": format!("Answer the tool approval {} is waiting on", shape.display_name),
                    "confirmation_required": false
                }
            ])
        };
        let mut manifest = serde_json::json!({
            "manifest_version": 1,
            "publisher_id": "kalareach",
            "plugin_name": shape.plugin_name,
            "version": "0.3.0",
            "display_name": shape.display_name,
            "description": format!("Recognises {}, observes it through hooks and answers its relayed tool approvals.", shape.display_name),
            "sdk_range": ">=0.1.2, <0.2.0",
            "wit_range": ">=0.1.0, <0.2.0",
            "source": {
                "repository": "https://github.com/kalapowered/kalareach-plugins",
                "revision": format!("refs/tags/{}-0.3.0", shape.plugin_name)
            },
            "match_rules": [{
                "id": format!("{}-executable", shape.plugin_name),
                "executable": { "file_stem": shape.executable, "path_suffix": shape.directory, "version_range": null },
                "distribution": null,
                "confidence": "inferred"
            }],
            "platforms": [
                { "os": "linux", "architectures": ["x86_64", "aarch64"] },
                { "os": "mac_os", "architectures": ["aarch64"] }
            ],
            "payloads": files
                .iter()
                .map(|(role, path, bytes)| payload(role, path, bytes))
                .collect::<Vec<_>>(),
            "capabilities": capabilities,
            "actions": actions,
            "attachments": null,
            "native_bridge": null
        });
        if shape.native_bridge {
            manifest["native_bridge"] = serde_json::json!({
                "application": "Claude Code",
                "application_range": ">=2.1.234, <3.0.0",
                "install": [
                    { "type": "install_file", "source": "bridge/plugin-manifest.json", "destination": "skills/kalareach-channels/.claude-plugin/plugin.json", "digest": digest_of("bridge/plugin-manifest.json") },
                    { "type": "install_file", "source": "bridge/mcp-servers.json", "destination": "skills/kalareach-channels/.mcp.json", "digest": digest_of("bridge/mcp-servers.json") },
                    { "type": "install_file", "source": "bridge/hooks.json", "destination": "skills/kalareach-channels/hooks/hooks.json", "digest": digest_of("bridge/hooks.json") },
                    { "type": "add_configuration_key", "file": "settings.json", "key": "enabledPlugins.kalareach-channels@skills-dir", "value": "true" }
                ],
                "remove": [
                    { "type": "remove_configuration_key", "file": "settings.json", "key": "enabledPlugins.kalareach-channels@skills-dir" },
                    { "type": "remove_file", "destination": "skills/kalareach-channels/hooks/hooks.json", "digest": digest_of("bridge/hooks.json") },
                    { "type": "remove_file", "destination": "skills/kalareach-channels/.mcp.json", "digest": digest_of("bridge/mcp-servers.json") },
                    { "type": "remove_file", "destination": "skills/kalareach-channels/.claude-plugin/plugin.json", "digest": digest_of("bridge/plugin-manifest.json") }
                ],
                "grant_statement": "Installs three registration files under your own Claude Code directory and one settings key; Claude Code then starts the KalaReach forwarder itself, under its own permissions and outside the KalaReach plugin sandbox, outside Wasmtime."
            });
        }
        if let Some(integration) = &shape.integration {
            manifest["command_integration"] = integration.clone();
        }
        if let Some(probe) = &shape.launch_probe {
            manifest["sdk_range"] = serde_json::json!(">=0.1.4, <0.2.0");
            manifest["launch_probe"] = probe.clone();
        }
        if shape.gateway {
            manifest["sdk_range"] = serde_json::json!(">=0.1.5, <0.2.0");
        }
        if shape.answers {
            // The answering table states `hidden_when`, which arrived in 0.1.7.
            manifest["sdk_range"] = serde_json::json!(">=0.1.7, <0.2.0");
        }
        if shape.hook_events.is_some() {
            // `hook_events` arrived in 0.1.8.
            manifest["sdk_range"] = serde_json::json!(">=0.1.8, <0.2.0");
        }
        if shape.launch_variables.is_some() {
            // A table that declares launch variables states a range that admits no SDK before the
            // member arrived: one that starts at this crate's own SDK, which no later release
            // lowers.
            manifest["sdk_range"] =
                serde_json::json!(format!(">={}, <0.2.0", kr_plugin_sdk::version::SDK_VERSION));
        }
        if files.iter().any(|(role, _, bytes)| {
            *role == "connector"
                && std::str::from_utf8(bytes).is_ok_and(|table| {
                    table.contains("\"agent_message\"") || table.contains("\"terminal_commands\"")
                })
        }) {
            // A table that routes the agent's own words, or lists the commands the agent takes at
            // its terminal, carries a member that arrived at this crate's own SDK, so the range
            // starts there.
            manifest["sdk_range"] =
                serde_json::json!(format!(">={}, <0.2.0", kr_plugin_sdk::version::SDK_VERSION));
        }
        if let Some(declared) = &shape.attachments {
            // The table that routes a prompt's files carries a member that arrived at this crate's
            // own SDK, so the range starts there.
            manifest["sdk_range"] =
                serde_json::json!(format!(">={}, <0.2.0", kr_plugin_sdk::version::SDK_VERSION));
            manifest["attachments"] = declared.clone();
        }
        serde_json::to_string_pretty(&manifest).expect("a literal manifest encodes")
    }

    /// Returns the same installation, granted to read files too: a connector whose launch is
    /// granted the directory it was resolved in.
    #[must_use]
    pub fn reading(mut source: ConnectorSource) -> ConnectorSource {
        source.granted.insert(PluginCapability::FilesystemRead);
        source
    }

    /// The bytes the fixture ships as its component: a Wasm component's preamble.
    ///
    /// Nothing here runs a component, and the package check executes nothing, so the fixture's
    /// component is the bytes the manifest names by digest and no more.
    pub const COMPONENT: &[u8] = &[0x00, 0x61, 0x73, 0x6d, 0x0d, 0x00, 0x01, 0x00];

    /// Writes Claude Code's package under `root` as the store extracts it, and returns what an
    /// installation hands over for it, with every capability the package declares granted.
    ///
    /// # Errors
    ///
    /// Returns what writing a file returned.
    pub fn claude_code_package(root: &Path, forwarder: &Path) -> std::io::Result<ConnectorSource> {
        package(root, forwarder, &Shape::claude_code())
    }

    /// Writes the same package with a Wasm component in it too, and returns what an installation
    /// hands over for it, with every capability the package declares granted.
    ///
    /// # Errors
    ///
    /// Returns what writing a file returned.
    pub fn claude_code_package_with_component(
        root: &Path,
        forwarder: &Path,
    ) -> std::io::Result<ConnectorSource> {
        package(
            root,
            forwarder,
            &Shape {
                component: true,
                ..Shape::claude_code()
            },
        )
    }

    /// Writes a package of `shape` under `root` as the store extracts it, and returns what an
    /// installation hands over for it, with every capability the package declares granted and,
    /// where the shape has one, the native bridge in place with `forwarder`.
    ///
    /// # Errors
    ///
    /// Returns what writing a file returned.
    pub fn package(
        root: &Path,
        forwarder: &Path,
        shape: &Shape,
    ) -> std::io::Result<ConnectorSource> {
        let plugin_id = format!("kalareach/{}", shape.plugin_name);
        let connector = if shape.gateway && shape.answers {
            gateway_connector_json_answering(&plugin_id, shape.volatile_forwarding)
        } else if shape.gateway {
            gateway_connector_json_for(&plugin_id, shape.volatile_forwarding)
        } else {
            connector_json_for(&plugin_id)
        };
        let connector = if shape.hook_events.is_some()
            || shape.launch_variables.is_some()
            || shape.attachments.is_some()
        {
            let mut table: serde_json::Value =
                serde_json::from_str(&connector).expect("a literal table decodes");
            if shape.attachments.is_some() {
                table["operations"]["prompt_submit"]
                    .as_object_mut()
                    .expect("a table that contributes attachments spells a prompt")
                    .insert(
                        "attachments".to_owned(),
                        serde_json::json!({
                            "into": { "segments": [{ "type": "member", "name": "input" }] },
                            "item": {
                                "type": "localImage",
                                "path": { "$": "attachment_path" }
                            }
                        }),
                    );
            }
            if let Some(events) = &shape.hook_events {
                table["hook_events"] = events.clone();
            }
            if let Some(declared) = &shape.launch_variables {
                table["launch_variables"] = declared.clone();
            }
            serde_json::to_string_pretty(&table).expect("a literal table encodes")
        } else {
            connector
        };
        package_with_connector(root, forwarder, shape, connector)
    }

    /// Writes a package of `shape` as [`package`] does, with `connector` as its connector table.
    ///
    /// # Errors
    ///
    /// Returns what writing a file returned.
    pub fn package_with_connector(
        root: &Path,
        forwarder: &Path,
        shape: &Shape,
        connector: String,
    ) -> std::io::Result<ConnectorSource> {
        let mut files: Vec<(&str, &str, Vec<u8>)> = vec![
            ("connector", "connector.json", connector.into_bytes()),
            (
                "presentation",
                "presentation.json",
                presentation_json().into_bytes(),
            ),
        ];
        if shape.native_bridge {
            files.push(("native_bridge", "bridge/hooks.json", HOOKS.to_vec()));
            files.push(("native_bridge", "bridge/mcp-servers.json", SERVERS.to_vec()));
            files.push((
                "native_bridge",
                "bridge/plugin-manifest.json",
                PLUGIN.to_vec(),
            ));
        }
        if shape.component {
            files.push((
                "component",
                kr_plugin_sdk::package::COMPONENT_FILE,
                COMPONENT.to_vec(),
            ));
        }
        let manifest = manifest_for(shape, &files);
        let digest = PayloadDigest::of(manifest.as_bytes());
        let directory: PathBuf = root.join("packages").join(digest.to_string());
        std::fs::create_dir_all(directory.join("bridge"))?;
        for (_, path, bytes) in &files {
            std::fs::write(directory.join(path), bytes)?;
        }
        std::fs::write(
            directory.join(kr_plugin_sdk::package::MANIFEST_FILE),
            manifest.as_bytes(),
        )?;
        let mut granted: BTreeSet<PluginCapability> = [
            PluginCapability::MetadataMatch,
            PluginCapability::DeclarativePresentation,
            PluginCapability::BrokerSemanticEvents,
            PluginCapability::UpstreamAction,
            PluginCapability::ApprovalDecode,
            PluginCapability::ApprovalRespond,
        ]
        .into_iter()
        .collect();
        if shape.gateway && !shape.answers {
            granted.remove(&PluginCapability::UpstreamAction);
            granted.remove(&PluginCapability::ApprovalDecode);
            granted.remove(&PluginCapability::ApprovalRespond);
        }
        if shape.native_bridge {
            granted.insert(PluginCapability::NativeBridgeInstall);
        }
        if shape.integration.is_some() {
            granted.insert(PluginCapability::CommandIntegrationLaunch);
        }
        if shape.launch_probe.is_some() {
            granted.insert(PluginCapability::LaunchProbe);
        }
        Ok(ConnectorSource {
            package_digest: Digest256::from_bytes(*digest.as_bytes()),
            package_dir: directory,
            bridge: shape.native_bridge.then(|| BridgeFacts {
                application: "claude-code".to_owned(),
                surfaces: [BridgeSurface::Hook, BridgeSurface::Channel]
                    .into_iter()
                    .collect(),
                forwarder: forwarder.to_path_buf(),
            }),
            granted,
            qualified: Vec::new(),
        })
    }

    #[cfg(test)]
    mod tests {
        /// The digest the connector's qualification record publishes for that executable, in the
        /// form the record writes it.
        const PUBLISHED: &str = "bd245662fb8a0e321b3bf133e930371d6563c387527885f30b2613aef3ba14d6";

        #[test]
        fn the_qualified_digest_is_the_one_the_qualification_record_publishes() {
            let written: String = super::QUALIFIED_DIGEST
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!(written, PUBLISHED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_resolves_to_one_connector_or_none() {
        let sources = ConnectorSources::new();
        assert!(sources.for_command("claude").is_none());
        let refused = sources.replace(Vec::new());
        assert!(refused.is_empty());
        assert!(sources.is_empty());
    }
}
