//! The bundled agents' commands, typed in a managed session of a host that has changed nothing.
//!
//! The packages are the shipped repository's own (`bundled-plugins/`), read through the package
//! check as an installation hands them over, and admitted with what the seed gives a package: the
//! repository ceiling's three passive capabilities and nothing else. No command integration is on
//! under that configuration, so the shell is answered that a typed command is not integrated and
//! runs it as typed. The stand-in for an agent is a copy of this test binary placed under the
//! agent's command name and started as the root shell starts a foreground job, with a process group
//! of its own, in the way `adoption` does; the watch then finds it running.
//!
//! The cases here say what the integration decides for each agent's name, and what the worker does
//! with the program once it is running: it is the person's own program, started with the vector
//! they typed, and the worker adopts it as a native terminal instance bound to the bundled package
//! that recognises it, or to none where two packages recognise it equally well.
//!
//! Not claimed: Windows, where the worker's adoption of a foreground program is not built.

#![cfg(unix)]

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use kr_plugin_sdk::capability::PluginCapability;
use kr_protocol::broker::{BrokerGrant, IntegrationMode};
use kr_protocol::ids::{PluginId, SessionId};
use kr_protocol::projection::AgentInstanceSummary;
use kr_protocol::root::CommandBypassReason;
use kr_protocol::scalars::{Digest256, Uuid};
use kr_shell_integration::host::command::{InvocationContext, Resolution, resolve};
use kr_worker::broker::Broker;
use kr_worker::broker::adoption::{ADOPTED_REFUSAL, Adoptions, Foreground};
use kr_worker::broker::binder::Recognition;
use kr_worker::broker::catalogue::{Admissions, testing};
use kr_worker::broker::connectors::InstalledConnector;
use kr_worker::broker::connectors::{ConnectorSource, ConnectorSources, QualifiedExecutable};
use kr_worker::persistence::JournalHealth;

/// The variable that makes a placed copy of this binary the stand-in program: it sleeps for as
/// many seconds as it names.
const STAND_IN: &str = "KR_BUNDLED_STAND_IN";

/// How long a test waits for something that should happen promptly, before it calls it a failure.
const LIVENESS: Duration = Duration::from_secs(60);

/// The six agents' command names, as the shipped adapters recognise them.
const AGENT_COMMANDS: [&str; 6] = ["claude", "codex", "gemini", "qodercli", "opencode", "kimi"];

/// What a person types after an agent's name.
const AFTER_THE_NAME: [&str; 4] = ["--exact", "the_stand_in_program", "--test-threads", "1"];

/// What the integration decides for `command` typed at a managed root shell's prompt, under the
/// configuration a seeded host starts with: no command integration is installed.
fn decided(command: &str) -> (Vec<String>, Resolution) {
    let line: Vec<String> = std::iter::once(command)
        .chain(AFTER_THE_NAME)
        .map(str::to_owned)
        .collect();
    let resolution = resolve(
        &[],
        InvocationContext {
            managed_root_shell: true,
            interactive: true,
        },
        &line,
    );
    (line, resolution)
}

/// The stand-in program's body. Run by the test harness with nothing set, it does nothing.
#[test]
fn the_stand_in_program() {
    if let Ok(seconds) = std::env::var(STAND_IN) {
        std::thread::sleep(Duration::from_secs(seconds.parse().unwrap_or(60)));
    }
}

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([1; 16]))
}

/// The directory the shipped repository keeps its packages in.
fn shipped() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bundled-plugins/targets/packages/kalareach")
}

/// The shipped packages as an installation hands them to the worker under the seed's grant: the
/// release the repository ships of each, with the ceiling's three capabilities granted, and
/// `also` besides, and no native bridge put in place and no executable qualified.
fn bundled(also: &[PluginCapability]) -> Vec<(String, ConnectorSource)> {
    let mut packages = Vec::new();
    for entry in std::fs::read_dir(shipped()).expect("the shipped repository reads") {
        let name = entry
            .expect("a package directory")
            .file_name()
            .to_string_lossy()
            .into_owned();
        let releases: Vec<_> = std::fs::read_dir(shipped().join(&name))
            .expect("the package's releases read")
            .collect::<Result<_, _>>()
            .expect("the release directories read");
        assert_eq!(
            releases.len(),
            1,
            "the shipped repository holds one release of {name}"
        );
        let release = releases[0].path();
        let manifest = std::fs::read(release.join("plugin.json")).expect("the manifest reads");
        packages.push((
            name,
            ConnectorSource {
                package_digest: Digest256::from_bytes(kr_cbor::sha256(&manifest)),
                package_dir: release,
                bridge: None,
                granted: [
                    PluginCapability::MetadataMatch,
                    PluginCapability::DeclarativePresentation,
                    PluginCapability::BrokerSemanticEvents,
                ]
                .into_iter()
                .chain(also.iter().copied())
                .collect(),
                qualified: Vec::new(),
            },
        ));
    }
    packages.sort_by(|left, right| left.0.cmp(&right.0));
    packages
}

/// The shipped packages as [`bundled`] gives them under the seed's grant, with one synthetic record
/// on each package that `pins` names: the executable with `digest`, at the version that `pins` pairs
/// with the package's name.
fn with_stand_in_records(
    digest: Digest256,
    pins: &[(&str, &str)],
) -> Vec<(String, ConnectorSource)> {
    let mut packages = bundled(&[]);
    for (name, source) in &mut packages {
        if let Some((_, version)) = pins.iter().find(|(package, _)| *package == name.as_str()) {
            source.qualified = vec![QualifiedExecutable {
                digest,
                version: (*version).to_owned(),
            }];
        }
    }
    packages
}

/// A host tree with the shipped packages admitted, and one session's adoptions on a broker of its
/// own.
struct Setup {
    broker: Arc<Broker>,
    adoptions: Adoptions,
    /// The connectors the worker installed from what it admitted: what a session's command
    /// integrations are looked up in.
    sources: ConnectorSources,
    admissions: Admissions,
    packages: Vec<(String, ConnectorSource)>,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: kr_ipc::testing::TempHost,
}

impl Setup {
    /// Admits every shipped package with the ceiling a seeded host gives it.
    fn new() -> Self {
        Self::granting(&[])
    }

    /// Admits every shipped package with the ceiling's capabilities and `also`.
    fn granting(also: &[PluginCapability]) -> Self {
        let host = kr_ipc::testing::TempHost::create();
        let broker = Arc::new(
            Broker::open(None, session(), JournalHealth::shared()).expect("the broker opens"),
        );
        let packages = bundled(also);
        let admitted: Vec<_> = packages
            .iter()
            .map(|(_, source)| testing::admitted(source))
            .collect();
        let sources = ConnectorSources::new();
        let admissions = Admissions::new();
        let _ = testing::admit(&admissions, &sources, &broker, admitted, 1);
        let adoptions = Adoptions::new(Arc::clone(&broker), host.environment_id());
        Self {
            host,
            broker,
            adoptions,
            sources,
            admissions,
            packages,
        }
    }

    /// Hands over the next snapshot, at `round`, in which the signed records of the shipped packages
    /// `named` name the program at `program` at `version`.
    fn name_the_build(&mut self, round: u64, named: &[&str], program: &Path, version: &str) {
        for (name, source) in &mut self.packages {
            if named.contains(&name.as_str()) {
                source.qualified = vec![QualifiedExecutable {
                    digest: digest_of(program),
                    version: version.to_owned(),
                }];
            }
        }
        let admitted: Vec<_> = self
            .packages
            .iter()
            .map(|(_, source)| testing::admitted(source))
            .collect();
        let _ = testing::admit(
            &self.admissions,
            &self.sources,
            &self.broker,
            admitted,
            round,
        );
    }

    /// The digest of the shipped package named `name`.
    fn digest_of(&self, name: &str) -> Digest256 {
        self.packages
            .iter()
            .find(|(package, _)| package == name)
            .unwrap_or_else(|| panic!("the shipped repository has no {name}"))
            .1
            .package_digest
    }

    /// Places the stand-in as `command` and starts it as this process's own child, in a process
    /// group of its own, with the arguments the integration decided it runs with.
    fn typed(&self, command: &str, arguments: &[String]) -> (Typed, PathBuf) {
        self.typed_at(&format!("bin/{command}"), arguments)
    }

    /// Places the stand-in at `relative` under the host's tree and starts it as [`Self::typed`]
    /// does.
    fn typed_at(&self, relative: &str, arguments: &[String]) -> (Typed, PathBuf) {
        let program = self.host.root().join(relative);
        std::fs::create_dir_all(program.parent().expect("a directory to place it in"))
            .expect("a directory for the program");
        kr_ipc::testing::place_program(
            &std::env::current_exe().expect("this test's own binary"),
            &program,
        );
        let child = Command::new(&program)
            .args(arguments)
            .env(STAND_IN, "60")
            .current_dir(self.host.root())
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the stand-in starts");
        (Typed(child), program)
    }

    /// Looks until the stand-in is adopted: a program at a new path can take a while to start.
    fn adopt(&self, foreground: &Foreground) -> Vec<AgentInstanceSummary> {
        let started = std::time::Instant::now();
        loop {
            let told = self.adoptions.look(foreground);
            if !told.is_empty() || started.elapsed() > LIVENESS {
                return told;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A running stand-in, ended when it goes out of scope.
struct Typed(Child);

impl Drop for Typed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The foreground of a session whose root shell has just started `typed`, answering its line with
/// the bypass the integration decided.
fn foreground(typed: &Typed, program: &Path, bypass: CommandBypassReason) -> Foreground {
    Foreground {
        group: i32::try_from(typed.0.id()).expect("a process identifier"),
        root_shell: kr_ipc::identity::current_process_start_identity().expect("this process"),
        answered: vec![(program.display().to_string(), Some(bypass))],
        generation: kr_worker::privacy::PrivacyGeneration::INITIAL,
        private: false,
    }
}

/// KR-REQ-01.06, KR-REQ-12.23: under the configuration a seeded host starts with, each of the six
/// agents' names typed at a managed root shell's prompt is run as it was typed, and the shipped
/// adapters that declare a command integration do not apply it.
///
/// The packages are the shipped ones, admitted with the ceiling the seed gives them. Claude Code,
/// Codex, Gemini CLI and Qoder CLI each declare an integration for their command, and it applies
/// only under the capability `command_integration.launch`, which the ceiling does not include: no
/// connector the worker installed stands for any of the six names, so the entries a session is
/// given are none. The integration's own decision (`resolve`), given the line `<name> --exact
/// the_stand_in_program --test-threads 1` and those entries, bypasses the invocation as not
/// integrated, and the command and the argument vector it will run are the ones typed, with nothing
/// added. That is the native terminal route every bundled agent has by default. The control grants
/// the capability besides: the four that declare an integration are then found by their command
/// names, and the other two are not, so the lookup above is not empty by construction.
#[test]
fn each_agent_name_typed_under_the_default_configuration_is_run_as_typed() {
    let setup = Setup::new();
    for command in AGENT_COMMANDS {
        assert!(
            setup.sources.for_command(command).is_none(),
            "{command}: no integration applies under the seed's ceiling"
        );
        let (line, resolution) = decided(command);
        assert_eq!(
            resolution,
            Resolution::Bypassed {
                command: command.to_owned(),
                arguments: line,
                reason: CommandBypassReason::NotIntegrated,
            },
            "{command}"
        );
        assert!(!resolution.establishes_backend(), "{command}");
    }

    let launching = Setup::granting(&[PluginCapability::CommandIntegrationLaunch]);
    for command in AGENT_COMMANDS {
        assert_eq!(
            launching.sources.for_command(command).is_some(),
            ["claude", "codex", "gemini", "qodercli"].contains(&command),
            "{command}: the adapters that declare an integration apply it once the capability is granted"
        );
    }
}

/// KR-REQ-12.23, KR-REQ-01.06: under the configuration a seeded host starts with, Claude Code,
/// Codex, Gemini CLI and Qoder CLI, typed by their command names, run as the person's own programs
/// with the vector they typed and are found running as native terminal instances of the bundled
/// package that recognises each.
///
/// What each is found as is the whole of what the worker does with it: the line was answered, by
/// the integration's own decision, that the command is not integrated; the instance is in the native
/// terminal mode; no backend, launch
/// record or registration stands behind it, and the refusal of its bridges is recorded for the
/// views; it is bound to the
/// bundled adapter, which holds the observation the ceiling gives it and no right to act. Nothing
/// of the adapter changes the program, its name or its arguments.
///
/// Not claimed here: OpenCode and Kimi Code CLI, whose profiles share a command name; the cases
/// below say what the worker makes of each.
#[test]
fn the_bundled_agents_with_one_adapter_that_recognises_them_run_as_typed_and_are_found_as_native_terminals()
 {
    let setup = Setup::new();
    for (command, package) in [
        ("claude", "claude-code"),
        ("codex", "codex"),
        ("gemini", "gemini-cli"),
        ("qodercli", "qoder-cli"),
    ] {
        let (line, resolution) = decided(command);
        let Resolution::Bypassed {
            arguments, reason, ..
        } = resolution
        else {
            panic!("{command} is run as typed under the default configuration");
        };
        assert_eq!(arguments, line, "{command}: the vector as typed");
        let (typed, program) = setup.typed(command, &arguments[1..]);
        let told = setup.adopt(&foreground(&typed, &program, reason));
        assert_eq!(told.len(), 1, "{command} is found running: {told:?}");
        let summary = &told[0];
        assert_eq!(
            summary.mode,
            IntegrationMode::NativeTerminal,
            "{command}: the native terminal's mode"
        );
        assert_eq!(
            summary.bypass.as_ref(),
            Some(&CommandBypassReason::NotIntegrated),
            "{command}: its line was answered that it is not integrated"
        );
        assert!(
            summary.refusal.as_ref().is_some(),
            "{command}: a refusal of its bridges is recorded"
        );
        let instance = summary.application_instance_id;
        assert_eq!(
            summary.plugin_id.as_ref().map(ToString::to_string),
            Some(format!("kalareach/{package}")),
            "{command}: the adapter that recognises it"
        );
        let process = kr_ipc::identity::process_start_identity(typed.0.id())
            .expect("the stand-in is identified");
        assert!(
            !setup.broker.holds_process(&process),
            "{command}: no launch stands behind it"
        );
        let profile = setup
            .broker
            .profile_of(instance)
            .expect("the profile it was observed running");
        assert_eq!(
            profile.mode,
            IntegrationMode::NativeTerminal,
            "{command}: recorded as the native terminal"
        );
        assert!(
            profile
                .binary
                .resolved_path
                .ends_with(&format!("/{command}")),
            "{command}: the program the person has, not another: {}",
            profile.binary.resolved_path
        );
        assert_eq!(
            profile.arguments.get(1..),
            Some(
                &[
                    "--exact".to_owned(),
                    "the_stand_in_program".to_owned(),
                    "--test-threads".to_owned(),
                    "1".to_owned()
                ][..]
            ),
            "{command}: the vector as typed, with nothing added"
        );
        let bound = setup
            .broker
            .live_bindings()
            .into_iter()
            .find(|live| live.application_instance_id == instance)
            .unwrap_or_else(|| panic!("{command} is bound to its adapter"));
        assert_eq!(
            bound.release.package_digest,
            setup.digest_of(package),
            "{command}: bound to the shipped {package}"
        );
        let grants = setup
            .broker
            .binding_record(bound.binding_id)
            .expect("the binding is live")
            .grants;
        assert!(
            grants.holds(BrokerGrant::Observation),
            "{command}: the adapter observes what the ceiling lets it"
        );
        for acting in [
            BrokerGrant::UpstreamAction,
            BrokerGrant::ApprovalInterpreter,
        ] {
            assert!(
                !grants.holds(acting),
                "{command}: no control surface the ceiling does not give: {acting:?}"
            );
        }
    }
}

/// KR-REQ-12.21, KR-REQ-12.24: two products share the command `kimi`, and the worker tells them
/// apart by where the program is installed, which is the evidence it has before it chooses a
/// protocol. The program kimi.com's installer puts in `~/.kimi-code/bin` is found running as a
/// native terminal instance of `kalareach/kimi-code-cli`; a `kimi` anywhere else is recognised by
/// the name of two profiles that name no distribution the worker establishes, and is bound to
/// neither.
///
/// Not claimed: MoonshotAI's `kimi-cli`, which a PyPI installation starts as a script under its
/// interpreter, so the program the worker finds is the interpreter and no package recognises it.
#[test]
fn the_kimi_distribution_is_told_by_its_installation_location() {
    let setup = Setup::new();
    let (line, resolution) = decided("kimi");
    let Resolution::Bypassed {
        arguments, reason, ..
    } = resolution
    else {
        panic!("kimi is run as typed under the default configuration");
    };
    assert_eq!(arguments, line, "the vector as typed");

    let (typed, program) = setup.typed_at(".kimi-code/bin/kimi", &arguments[1..]);
    let told = setup.adopt(&foreground(&typed, &program, reason));
    assert_eq!(
        told.len(),
        1,
        "the kimi.com build is found running: {told:?}"
    );
    assert_eq!(
        told[0].mode,
        IntegrationMode::NativeTerminal,
        "the native terminal is the default"
    );
    assert_eq!(
        told[0].plugin_id.as_ref().map(ToString::to_string),
        Some("kalareach/kimi-code-cli".to_owned()),
        "the profile of the distribution installed there"
    );
    let bound = setup
        .broker
        .live_bindings()
        .into_iter()
        .find(|live| live.application_instance_id == told[0].application_instance_id)
        .expect("it is bound to its profile");
    assert_eq!(
        bound.release.package_digest,
        setup.digest_of("kimi-code-cli"),
        "bound to the shipped kimi-code-cli"
    );

    // Control: the same name anywhere else is claimed equally by both profiles, so neither is
    // chosen for it. The terminal is all such a program has.
    let elsewhere = setup.host.root().join("bin/kimi").display().to_string();
    assert_eq!(
        tied_plugins(&setup.broker.recognise(&elsewhere, None)),
        Some(vec![plugin("kimi-cli"), plugin("kimi-code-cli")]),
        "a kimi outside the installation location is claimed equally by both profiles"
    );
}

/// KR-REQ-12.19, KR-REQ-12.23, KR-REQ-12.24: the two OpenCode profiles recognise one program
/// identically, and the worker chooses neither for it: which API family a build serves is not told
/// by its name or its location, and both profiles are qualified for the same version, so neither
/// covers a version the records name better than the other. The program is still the person's own agent and
/// still runs as typed, so it is found running as a native terminal instance bound to no package,
/// and the announcement names the two profiles and says that none was chosen. The terminal is all
/// that instance has: no binding, so no observation and no action is claimed for it.
#[test]
fn an_opencode_program_is_found_as_a_native_terminal_bound_to_neither_of_its_two_profiles() {
    let mut setup = Setup::new();
    let (line, resolution) = decided("opencode");
    let Resolution::Bypassed {
        arguments, reason, ..
    } = resolution
    else {
        panic!("opencode is run as typed under the default configuration");
    };
    assert_eq!(arguments, line, "the vector as typed");
    for relative in ["bin/opencode", ".opencode/bin/opencode"] {
        let (typed, program) = setup.typed_at(relative, &arguments[1..]);
        assert_eq!(
            tied_plugins(
                &setup
                    .broker
                    .recognise(&program.display().to_string(), Some(&digest_of(&program)))
            ),
            Some(vec![plugin("opencode"), plugin("opencode-attach")]),
            "{relative}: both profiles claim it equally"
        );
        let told = setup.adopt(&foreground(&typed, &program, reason));
        assert_eq!(told.len(), 1, "{relative} is found running: {told:?}");
        let summary = &told[0];
        assert_eq!(
            summary.mode,
            IntegrationMode::NativeTerminal,
            "{relative}: the native terminal is the default"
        );
        assert_eq!(
            summary.bypass.as_ref(),
            Some(&CommandBypassReason::NotIntegrated),
            "{relative}: its line was answered that it is not integrated"
        );
        assert!(
            summary.plugin_id.as_ref().is_none(),
            "{relative}: no profile is named as the one that recognised it"
        );
        let notice = summary
            .refusal
            .as_ref()
            .unwrap_or_else(|| panic!("{relative}: the announcement says why nothing is bound"));
        for tied in ["kalareach/opencode", "kalareach/opencode-attach"] {
            assert!(notice.contains(tied), "{relative}: names {tied}: {notice}");
        }
        assert!(
            notice.contains("no package was chosen"),
            "{relative}: says that neither was chosen: {notice}"
        );
        let instance = summary.application_instance_id;
        assert!(
            setup
                .broker
                .live_bindings()
                .into_iter()
                .all(|live| live.application_instance_id != instance),
            "{relative}: bound to neither profile"
        );
        let profile = setup
            .broker
            .profile_of(instance)
            .expect("the profile it was observed running");
        assert_eq!(profile.mode, IntegrationMode::NativeTerminal);
        assert_eq!(
            profile.arguments.get(1..),
            Some(&arguments[1..]),
            "{relative}: the vector as typed, with nothing added"
        );
    }

    // Once the signed records name the build, the two profiles still claim it equally, and the
    // announcement says what each makes of its version.
    let (typed, program) = setup.typed_at("named/bin/opencode", &arguments[1..]);
    setup.name_the_build(2, &["opencode", "opencode-attach"], &program, "1.18.31");
    assert_eq!(
        tied_plugins(
            &setup
                .broker
                .recognise(&program.display().to_string(), Some(&digest_of(&program)))
        ),
        Some(vec![plugin("opencode"), plugin("opencode-attach")]),
        "both profiles cover the version the records name, so neither is preferred"
    );
    let told = setup.adopt(&foreground(&typed, &program, reason));
    assert_eq!(told.len(), 1, "the program is found running: {told:?}");
    assert_eq!(
        told[0].refusal.as_ref().map(String::as_str),
        Some(
            "it was not launched through the integration, and kalareach/opencode \
             (opencode-server-v2-events, =1.18.31) and kalareach/opencode-attach \
             (opencode-server-events, =1.18.31) each cover version 1.18.31, so no package was \
             chosen for it and none of its bridges is admitted"
        )
    );
}

/// KR-REQ-12.19: the two shipped OpenCode packages are each pinned to one build, and a build
/// outside both pins ties them as a build inside both does. The signed records of both packages
/// name a patch build one above the pins, so each package's range refuses its version, the two
/// rank equally, and the host binds neither: the program is found running as a native terminal
/// instance bound to no package, and the announcement names both packages and says that each
/// refuses the version. The tie leaves the person's own program running as typed in the terminal
/// they typed it in. That is terminal access, not the selection of an adapter: the host gives no
/// typed OpenCode controls for it.
///
/// What this shows is what the shipped pins do with a build outside them. The packages are the
/// shipped ones, but the program is a stand-in and the build records are synthetic, so the case
/// says nothing about any other OpenCode release line, and nothing about which API family a build
/// serves.
#[test]
fn kr_req_12_19_the_shipped_opencode_pair_each_refuse_a_version_outside_their_pins() {
    let mut setup = Setup::new();
    let (_, resolution) = decided("opencode");
    let Resolution::Bypassed {
        arguments, reason, ..
    } = resolution
    else {
        panic!("opencode is run as typed under the default configuration");
    };
    let (typed, program) = setup.typed_at("named/bin/opencode", &arguments[1..]);
    setup.name_the_build(2, &["opencode", "opencode-attach"], &program, "1.18.32");
    assert_eq!(
        tied_plugins(
            &setup
                .broker
                .recognise(&program.display().to_string(), Some(&digest_of(&program)))
        ),
        Some(vec![plugin("opencode"), plugin("opencode-attach")]),
        "both profiles refuse the version the records name, so neither is preferred"
    );
    let told = setup.adopt(&foreground(&typed, &program, reason));
    assert_eq!(told.len(), 1, "the program is found running: {told:?}");
    let summary = &told[0];
    assert_eq!(
        summary.mode,
        IntegrationMode::NativeTerminal,
        "the program runs as typed in the native terminal"
    );
    assert!(
        summary.plugin_id.as_ref().is_none(),
        "no profile is named as the one that recognised it: {summary:?}"
    );
    let instance = summary.application_instance_id;
    assert!(
        setup
            .broker
            .live_bindings()
            .into_iter()
            .all(|live| live.application_instance_id != instance),
        "bound to neither profile"
    );
    let notice = summary
        .refusal
        .as_ref()
        .unwrap_or_else(|| panic!("the announcement says why nothing is bound"));
    for tied in ["kalareach/opencode", "kalareach/opencode-attach"] {
        assert!(notice.contains(tied), "names {tied}: {notice}");
    }
    assert!(
        notice.contains("each refuse version 1.18.32"),
        "says that each refuses the version: {notice}"
    );
}

/// KR-REQ-12.19, KR-REQ-12.23, KR-REQ-12.24: when the signed records name a build for the OpenCode
/// profile alone, that profile covers the build's version and the other, whose records name
/// nothing of the build, does not, so the rank of packages of one publisher chooses the first. The
/// program is still the person's own agent and runs as typed: it is found running as a native
/// terminal instance bound to `kalareach/opencode`, with the observation the ceiling gives that
/// profile and no right to act. The profile it is observed running names the version its records
/// name, and no binding names `kalareach/opencode-attach`. The two cases above show the states in
/// which the packages still tie: a build that no record names, a build that both packages'
/// records name inside their pins, and a build that both name outside them. A build that only
/// `opencode-attach`'s records name, or that only `opencode`'s records name at a version outside
/// its pin, selects `kalareach/opencode-attach`: in the first state its own records alone cover
/// the build, and in the second a package that declares nothing of a build ranks above one whose
/// range excludes its version. No ordinary generation makes either state.
#[test]
fn an_opencode_build_that_only_the_opencode_profile_names_is_bound_to_it_alone() {
    let mut setup = Setup::new();
    let (_, resolution) = decided("opencode");
    let Resolution::Bypassed {
        arguments, reason, ..
    } = resolution
    else {
        panic!("opencode is run as typed under the default configuration");
    };
    let (typed, program) = setup.typed_at("named/bin/opencode", &arguments[1..]);
    setup.name_the_build(2, &["opencode"], &program, "1.18.31");
    assert_eq!(
        selected_plugin(
            &setup
                .broker
                .recognise(&program.display().to_string(), Some(&digest_of(&program)))
        ),
        Some(plugin("opencode")),
        "the profile whose records name the build covers it, and the other knows nothing of it"
    );
    let told = setup.adopt(&foreground(&typed, &program, reason));
    assert_eq!(told.len(), 1, "the program is found running: {told:?}");
    let summary = &told[0];
    assert_eq!(
        summary.mode,
        IntegrationMode::NativeTerminal,
        "the native terminal is the default"
    );
    assert_eq!(
        summary.bypass.as_ref(),
        Some(&CommandBypassReason::NotIntegrated),
        "its line was answered that it is not integrated"
    );
    assert_eq!(
        summary.plugin_id.as_ref().map(ToString::to_string),
        Some("kalareach/opencode".to_owned()),
        "the profile that recognises it"
    );
    assert_eq!(
        summary.refusal.as_ref().map(String::as_str),
        Some(ADOPTED_REFUSAL),
        "it was adopted, not launched: no bridge is admitted, and no tie is announced"
    );
    let instance = summary.application_instance_id;
    let profile = setup
        .broker
        .profile_of(instance)
        .expect("the profile it was observed running");
    assert_eq!(
        profile.binary.version, "1.18.31",
        "the version is the one the records name for this build"
    );
    let own: Vec<_> = setup
        .broker
        .live_bindings()
        .into_iter()
        .filter(|live| live.application_instance_id == instance)
        .collect();
    assert_eq!(own.len(), 1, "one binding stands for it: {own:?}");
    assert_eq!(
        own[0].release.package_digest,
        setup.digest_of("opencode"),
        "bound to the shipped opencode"
    );
    let attach = setup.digest_of("opencode-attach");
    assert!(
        setup
            .broker
            .live_bindings()
            .into_iter()
            .all(|live| live.release.package_digest != attach),
        "no binding names kalareach/opencode-attach"
    );
    let grants = setup
        .broker
        .binding_record(own[0].binding_id)
        .expect("the binding is live")
        .grants;
    assert!(
        grants.holds(BrokerGrant::Observation),
        "the profile observes what the ceiling lets it"
    );
    for acting in [
        BrokerGrant::UpstreamAction,
        BrokerGrant::ApprovalInterpreter,
    ] {
        assert!(
            !grants.holds(acting),
            "no control surface the ceiling does not give: {acting:?}"
        );
    }
}

/// KR-REQ-12.24: the gateway's table compiler compiles the shipped Codex table, and refuses each of
/// the seven other shipped connector tables with the whole words of the rule that table meets
/// first. The tables of `claude-code`, `opencode` and `opencode-attach` are refused for their
/// transport, which is not the standard streams the gateway reads a backend over; the tables of
/// `gemini-cli`, `kimi-cli`, `kimi-code-cli` and `qoder-cli` are refused for naming no message
/// members. The shipped repository holds nine packages and eight of them carry a connector table,
/// and the case names both lists, so a package or a table it has no expectation for fails it at
/// that package's name.
///
/// Three steps, each over the eight tables. As the loader gives the packages, with no executable
/// qualified, every table is refused first for that. Of the eight, only the Codex package declares
/// a backend, the application server the gateway serves a terminal through. Then each package gets
/// one record that names a stand-in executable at the version its own table's range pins: the
/// Codex table compiles, pinned to that version, and every other table is refused with the words
/// above, so a shipped table that changes to meet another rule fails the case at its own name.
///
/// What it does not show: it calls the table compiler and nothing else, so it starts no gateway,
/// runs no launch and reads no executable. The records are synthetic and prove no signed
/// qualification: the shipped index lists one Codex build, and the loader here qualifies none. The
/// channels' own gate repeats the first two rules with the same words, and this case does not run
/// it.
#[test]
fn kr_req_12_24_the_gateway_compiles_the_shipped_codex_table_and_refuses_every_other_shipped_table_for_its_own_reason()
 {
    // What the table compiler says of an executable no signed record names, of a table whose
    // transport is not the standard streams, and of a table that names no message members.
    const NO_RECORD: &str = "no signed qualification record names the executable running, so its \
                             version is unknown and the connector's table is not qualified \
                             against it";
    const OTHER_TRANSPORT: &str = "the gateway reads a backend over its standard streams, and the \
                                   table's transport is another";
    const NO_MESSAGES: &str =
        "the table names no message members (messages), so it is not a backend's";
    // Each shipped table: its package, the version its range pins, and what the compiler says of
    // it once a record names that version, which is nothing where it compiles.
    const TABLES: [(&str, &str, Option<&str>); 8] = [
        ("claude-code", "2.1.278", Some(OTHER_TRANSPORT)),
        ("codex", "0.155.1", None),
        ("gemini-cli", "0.60.0", Some(NO_MESSAGES)),
        ("kimi-cli", "1.51.0", Some(NO_MESSAGES)),
        ("kimi-code-cli", "2.0.2", Some(NO_MESSAGES)),
        ("opencode", "1.18.31", Some(OTHER_TRANSPORT)),
        ("opencode-attach", "1.18.31", Some(OTHER_TRANSPORT)),
        ("qoder-cli", "1.1.63", Some(NO_MESSAGES)),
    ];
    // A digest that no real executable has.
    let stand_in = Digest256::from_bytes([0xA7; 32]);

    // The shipped repository holds these nine packages, and these eight carry a connector table.
    let as_loaded = bundled(&[]);
    let names: Vec<&str> = as_loaded.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "claude-code",
            "codex",
            "example-declarative",
            "gemini-cli",
            "kimi-cli",
            "kimi-code-cli",
            "opencode",
            "opencode-attach",
            "qoder-cli",
        ],
        "the packages the shipped repository holds"
    );
    let carrying: Vec<&str> = as_loaded
        .iter()
        .filter(|(_, source)| source.package_dir.join("connector.json").is_file())
        .map(|(name, _)| name.as_str())
        .collect();
    let expected: Vec<&str> = TABLES.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(
        carrying, expected,
        "the packages that carry a connector table"
    );

    // As the loader gives them, no executable is qualified: each table is refused for that. Of
    // the eight, only the Codex package declares a backend.
    let mut declaring_a_backend = Vec::new();
    for (name, source) in as_loaded
        .iter()
        .filter(|(name, _)| expected.contains(&name.as_str()))
    {
        let connector = InstalledConnector::read(source.clone()).unwrap_or_else(|refusal| {
            panic!(
                "{name}: the worker does not read the package: {}",
                refusal.detail
            )
        });
        let Err(refusal) = connector.native_tables(&stand_in) else {
            panic!("{name}: a table is compiled with no executable qualified");
        };
        assert_eq!(
            refusal.detail, NO_RECORD,
            "{name}: as loaded, with no executable qualified"
        );
        if connector
            .manifest()
            .command_integration
            .as_ref()
            .is_some_and(|declared| declared.backend.is_some())
        {
            declaring_a_backend.push(name.as_str());
        }
    }
    assert_eq!(
        declaring_a_backend,
        ["codex"],
        "the packages that declare a backend"
    );

    // With one stand-in record on each package, at the version its own table pins.
    let pins: Vec<(&str, &str)> = TABLES
        .iter()
        .map(|(name, version, _)| (*name, *version))
        .collect();
    let recorded = with_stand_in_records(stand_in, &pins);
    for (name, version, said) in TABLES {
        let (_, source) = recorded
            .iter()
            .find(|(package, _)| package == name)
            .unwrap_or_else(|| panic!("the shipped repository has no {name}"));
        let connector = InstalledConnector::read(source.clone()).unwrap_or_else(|refusal| {
            panic!(
                "{name}: the worker does not read the package: {}",
                refusal.detail
            )
        });
        assert_eq!(
            connector.qualified_version(&stand_in),
            Some(version),
            "{name}: the record names the version its table pins"
        );
        match (connector.native_tables(&stand_in), said) {
            (Ok(tables), None) => assert_eq!(
                tables.protocol_version, version,
                "{name}: the compiled table is pinned to the recorded version"
            ),
            (Ok(_), Some(_)) => panic!("{name}: the gateway compiles a table it should refuse"),
            (Err(refusal), None) => {
                panic!("{name}: the gateway refuses the table: {}", refusal.detail)
            }
            (Err(refusal), Some(words)) => assert_eq!(
                refusal.detail, words,
                "{name}: refused, but not for the words of its own rule"
            ),
        }
    }
}

/// The digest of the file at `path`.
fn digest_of(path: &Path) -> Digest256 {
    Digest256::from_bytes(kr_cbor::sha256(&std::fs::read(path).expect("a file")))
}

/// The packages a decision ties, in the order it names them.
fn tied_plugins(recognition: &Recognition) -> Option<Vec<PluginId>> {
    match recognition {
        Recognition::Tied(tie) => Some(
            tie.packages
                .iter()
                .map(|package| package.plugin_id.clone())
                .collect(),
        ),
        _ => None,
    }
}

/// The package a decision chose, where it chose one.
fn selected_plugin(recognition: &Recognition) -> Option<PluginId> {
    match recognition {
        Recognition::Package(found) => Some(found.plugin_id.clone()),
        _ => None,
    }
}

/// The identifier of the shipped package named `name`.
fn plugin(name: &str) -> PluginId {
    PluginId::new(format!("kalareach/{name}")).expect("a plugin identifier")
}
