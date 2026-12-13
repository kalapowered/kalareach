//! The look for the programs of agent packages, and the answer of `host.agent_programs.list`.
//!
//! For each package that is installed, and for each package of the generation compiled into this
//! build that is not, the look tries each of the package's match rules on the daemon's search path
//! ([`crate::search_path::SearchPath::directories`]): the rule's program name is resolved as a
//! shell resolves it, and a hit is a file that one of the package's rules recognises. The look
//! never runs a program and reads at most a file's metadata. The names of the programs come from
//! the packages' rules alone: this module holds no list of them.
//!
//! A hit counts as found only where [`Walk`] vouches for it: nobody but the user and the
//! administrators can write the file or a folder on its way. A hit that the walk does not vouch
//! for, and every hit where this platform has no walk, leaves its package unknown: the host
//! cannot say, and it gives no reason and no path. A package with no hit is not found in the known
//! search paths where a search path was reported, and unknown where none was. An installed package
//! is looked for by the rules of its own release, and is unknown where those cannot be read.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kr_plugin_catalogue::setup::Candidate;
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::plugin::PluginManifest;
use kr_protocol::agent_programs::{
    AgentAdmission, AgentProgram, HostAgentProgramsListResult, ProgramLookup,
};
use kr_protocol::hostinfo::CommandIntegrationState;
use kr_protocol::ids::PluginId;
use kr_protocol::scalars::Nullable;

use crate::search_path::SearchPath;
use kr_worker::broker::connectors::{
    ConnectorSource, ConnectorSources, InstalledConnector, lookup_name,
};

/// What a hit has to pass before the host vouches for it: nobody but the user, the administrators
/// and, on a Mac, the administrators' group can write the file or a folder on its way.
#[cfg(unix)]
#[derive(Clone, Debug)]
pub struct Walk {
    stop: PathBuf,
    uid: u32,
    trusted_group: Option<u32>,
    #[cfg(all(feature = "testing", debug_assertions))]
    fixture: Option<(u64, u64)>,
}

/// No walk exists off Unix, so no value of this type does.
#[cfg(not(unix))]
#[derive(Clone, Debug)]
pub enum Walk {}

impl Walk {
    /// The walk of this host: up to the root, for the user the daemon runs as. Off Unix there is
    /// none.
    #[must_use]
    pub fn of_this_host() -> Option<Self> {
        #[cfg(unix)]
        {
            Some(Self {
                #[cfg(all(feature = "testing", debug_assertions))]
                fixture: None,
                stop: PathBuf::from(kr_client::writers::ROOT),
                uid: kr_ipc::paths::current_uid(),
                trusted_group: if cfg!(target_os = "macos") {
                    Some(kr_client::writers::ADMIN_GROUP)
                } else {
                    None
                },
            })
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// Whether the file at `path` passes the walk.
    pub(super) fn passes(&self, path: &std::path::Path) -> bool {
        #[cfg(unix)]
        {
            #[cfg(all(feature = "testing", debug_assertions))]
            if let Some(identity) = self.fixture
                && (Self::private_identity(&self.stop) != Some(identity)
                    || !path.starts_with(&self.stop)
                    || std::fs::canonicalize(path).ok().as_deref() != Some(path))
            {
                return false;
            }
            kr_client::writers::check(path, &self.stop, self.uid, self.trusted_group).is_ok()
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            match *self {}
        }
    }

    #[cfg(all(unix, feature = "testing", debug_assertions))]
    fn private_identity(root: &std::path::Path) -> Option<(u64, u64)> {
        use std::os::unix::fs::MetadataExt as _;
        let info = std::fs::symlink_metadata(root).ok()?;
        (info.is_dir()
            && info.uid() == kr_ipc::paths::current_uid()
            && info.mode() & 0o777 == 0o700
            && std::fs::canonicalize(root).ok()? == root)
            .then_some((info.dev(), info.ino()))
    }

    #[cfg(all(unix, feature = "testing", debug_assertions))]
    pub(crate) fn fixture(root: &kr_ipc::testing::PrivateTempDir) -> Self {
        let mut walk = Self::within(root.path());
        walk.fixture = Some(Self::private_identity(root.path()).expect("a private program root"));
        walk
    }

    /// A walk that stops at `top`, for a case whose files stand under a folder of its own.
    #[cfg(all(unix, any(test, all(feature = "testing", debug_assertions))))]
    pub(crate) fn within(top: &std::path::Path) -> Self {
        Self {
            #[cfg(all(feature = "testing", debug_assertions))]
            fixture: None,
            stop: top.to_path_buf(),
            uid: kr_ipc::paths::current_uid(),
            trusted_group: None,
        }
    }
}

/// What the look for one package's programs came to, before the search path's record is weighed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// A program a rule of the package recognises is on the search path, and the walk vouches for
    /// it.
    Found,
    /// No program a rule of the package recognises is on the search path.
    NoHit,
    /// A program is on the search path and the host cannot vouch for it.
    Unvouched,
}

/// Looks for the programs of the package whose manifest this is on `search_path`. `walk` is the
/// walk a hit has to pass, or none where the platform has none. It never runs a program.
#[must_use]
pub fn look(manifest: &PluginManifest, search_path: &[PathBuf], walk: Option<&Walk>) -> Look {
    lookup(manifest, search_path, walk).0
}

fn lookup(
    manifest: &PluginManifest,
    search_path: &[PathBuf],
    walk: Option<&Walk>,
) -> (Look, Option<Executable>) {
    let launch = offered_command(manifest);
    let hits: Vec<_> = manifest
        .match_rules
        .iter()
        .filter_map(|rule| {
            let command = rule.executable.file_stem.as_str();
            super::integrations::resolve(command, search_path)
                .filter(|hit| recognised(manifest, command, hit))
                .map(|hit| (command, hit))
        })
        .collect();
    let mut result = if hits.is_empty() {
        Look::NoHit
    } else {
        Look::Unvouched
    };
    for (command, hit) in hits {
        if walk.is_some_and(|walk| walk.passes(&hit)) {
            if launch.as_deref() == Some(command) {
                return (Look::Found, Executable::of(hit));
            }
            result = Look::Found;
        }
    }
    (result, None)
}

/// Whether a match rule of `manifest` recognises `hit`, the file the search found for `command`.
///
/// A search finds a program under the name it was asked for and, on Windows, an extension the
/// platform runs it with: a shim a package manager puts in front of it is `command.cmd` or
/// `command.ps1`. So the rule is matched against the folder of the hit with the command's own name,
/// as the worker's connector matches (`InstalledConnector::recognises`), and not against the file's
/// whole name, which a rule's file stem never equals when an extension follows it.
fn recognised(manifest: &PluginManifest, command: &str, hit: &std::path::Path) -> bool {
    let Some(folder) = hit.parent() else {
        return false;
    };
    let named = format!("{}/{command}", folder.display());
    manifest
        .match_rules
        .iter()
        .any(|rule| rule.executable.matches_path(&named))
}

#[derive(PartialEq, Eq)]
struct Executable {
    path: PathBuf,
    #[cfg(unix)]
    identity: (u64, u64, u64, i64, i64, u32),
}

impl Executable {
    fn of(path: PathBuf) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let info = std::fs::metadata(&path).ok()?;
            Some(Self {
                path,
                identity: (
                    info.dev(),
                    info.ino(),
                    info.size(),
                    info.ctime(),
                    info.ctime_nsec(),
                    info.mode(),
                ),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            None
        }
    }
}

/// Local evidence for one setup decision. Never sent to a client.
pub struct Selection {
    path: Arc<crate::search_path::Snapshot>,
    program: Executable,
    command: String,
    walk: Option<Walk>,
    plugin_id: PluginId,
    installed: bool,
    admitted: Arc<[kr_protocol::admission::AdmittedPackage]>,
    standings: Arc<[Standing]>,
}

impl Selection {
    /// Binds a confirmation to the selected package, command, report and file.
    #[must_use]
    pub fn identity(&self) -> kr_protocol::scalars::Digest256 {
        let mut bytes = b"kalareach.agent.setup.selection\0".to_vec();
        bytes.extend_from_slice(self.path.generation().as_bytes());
        bytes.push(u8::from(self.installed));
        for value in [self.plugin_id.as_str(), self.command.as_str()] {
            bytes.extend_from_slice(&(value.len() as u64).to_be_bytes());
            bytes.extend_from_slice(value.as_bytes());
        }
        #[cfg(unix)]
        {
            let (dev, ino, size, ctime, nsec, mode) = self.program.identity;
            bytes.extend_from_slice(&dev.to_be_bytes());
            bytes.extend_from_slice(&ino.to_be_bytes());
            bytes.extend_from_slice(&size.to_be_bytes());
            bytes.extend_from_slice(&ctime.to_be_bytes());
            bytes.extend_from_slice(&nsec.to_be_bytes());
            bytes.extend_from_slice(&mode.to_be_bytes());
        }
        kr_protocol::scalars::Digest256::from_bytes(*PayloadDigest::of(&bytes).as_bytes())
    }

    /// Runs the effect only while the command and its trusted executable still match.
    pub(super) fn while_current<T>(&self, effect: impl FnOnce() -> T) -> super::Answer<T> {
        self.with_commands(self.commands().as_ref(), effect)
    }

    pub(crate) fn check_after_claim(&self) -> super::Answer<()> {
        self.with_program(|| ())
    }

    // Do not take the path lock again inside the final device read. The
    // caller still holds the exact report that selected this command.
    pub(super) fn same_program(&self) -> bool {
        if !self.path.fits_setup() {
            return false;
        }
        let Some(path) = super::integrations::resolve(&self.command, &self.path.directories) else {
            return false;
        };
        path == self.program.path
            && self.walk.as_ref().is_some_and(|walk| walk.passes(&path))
            && Executable::of(path).as_ref() == Some(&self.program)
    }

    fn with_program<T>(&self, effect: impl FnOnce() -> T) -> super::Answer<T> {
        if !self.same_program() {
            return Err(super::setup_refused());
        }
        self.path
            .while_current(effect)
            .map_err(|_| {
                super::ProtocolError::new(
                    super::ErrorCode::ResourceUnavailable,
                    "the search path is busy; try again",
                )
            })?
            .ok_or_else(super::setup_refused)
    }

    fn commands(&self) -> Option<Commands> {
        let reading = super::integrations::Integrations::new().read(&self.admitted);
        worker_commands(&reading, &self.standings)
    }

    fn with_commands<T>(
        &self,
        commands: Option<&Commands>,
        effect: impl FnOnce() -> T,
    ) -> super::Answer<T> {
        let name = lookup_name(&self.command);
        let commands = commands
            .filter(|c| !c.blocked.contains(&*name))
            .ok_or_else(|| {
                super::ProtocolError::new(
                    super::ErrorCode::StorageUnavailable,
                    "the host cannot verify the command integration",
                )
            })?;
        if commands.current.get(&*name) != self.installed.then_some(&self.plugin_id) {
            return Err(super::setup_refused());
        }
        self.with_program(effect)
    }

    pub(crate) fn retain_current(
        selections: &mut BTreeMap<PluginId, Self>,
    ) -> BTreeMap<PluginId, super::ProtocolError> {
        let commands = selections.values().next().and_then(Self::commands);
        let mut unavailable = BTreeMap::new();
        selections.retain(|id, selection| {
            match selection.with_commands(commands.as_ref(), || ()) {
                Ok(()) => true,
                Err(error) => {
                    if matches!(
                        error.code,
                        super::ErrorCode::StorageUnavailable
                            | super::ErrorCode::ResourceUnavailable
                    ) {
                        unavailable.insert(id.clone(), error);
                    }
                    false
                }
            }
        });
        unavailable
    }
}

/// What the catalogue's record of one installation holds that the answer tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    /// The package.
    pub plugin_id: PluginId,
    /// The exact package hash installed: the digest of its manifest. The admissions are joined to
    /// the installation by this hash and the identifier together, so that an upgrade between two
    /// reads joins no old admission to a new installation.
    pub package_digest: PayloadDigest,
    /// Whether the installation is enabled.
    pub enabled: bool,
    /// Whether the installation holds the grant the package's command integration needs.
    pub grant_held: bool,
    /// The manifest of the installed release, read from the copy the installation holds by the hash
    /// above, whatever the admissions say of it; none where that copy is gone, altered or cannot be
    /// read.
    pub manifest: Option<PluginManifest>,
}

/// One installed agent package, as the daemon's records and the admissions in force give it.
#[derive(Clone, Debug)]
pub struct Installed {
    /// The package.
    pub plugin_id: PluginId,
    /// The manifest of the installed release, whose rules the look uses; none where it cannot be
    /// read, and the package is then unknown.
    pub manifest: Option<PluginManifest>,
    /// Whether the installation is enabled.
    pub enabled: bool,
    /// Whether the admissions in force let new bindings use it; none where they could not be read.
    pub admission: Option<AgentAdmission>,
    /// Whether the installation holds the grant the package's command integration needs.
    pub grant_held: bool,
    /// What a session created now gets of its command integration.
    pub integration: CommandIntegrationState,
}

/// One package of the generation compiled into this build, with the release the generation holds.
#[derive(Clone, Debug)]
pub struct Compiled {
    /// The package.
    pub plugin_id: PluginId,
    /// Its manifest.
    pub manifest: PluginManifest,
    /// The id of the catalogue the generation is installed from.
    pub catalogue_id: String,
    /// The version of the release the generation holds.
    pub version: String,
    /// The package hash of that release: the hash of its manifest, which covers every other file.
    pub package_digest: String,
}

impl Compiled {
    /// The three members of the answer that name this release, as `plugin.install` takes them.
    fn release(&self) -> (Nullable<String>, Nullable<String>, Nullable<String>) {
        (
            Nullable(Some(self.catalogue_id.clone())),
            Nullable(Some(self.version.clone())),
            Nullable(Some(self.package_digest.clone())),
        )
    }
}

/// What the answer is made of.
pub struct Inputs<'a> {
    /// The installed packages.
    pub installed: Vec<Installed>,
    /// The packages of the generation compiled into this build.
    pub generation: &'a [Compiled],
    /// Whether this build trusts a signing root at all.
    pub trusts_a_signing_root: bool,
    /// The search path the look uses.
    pub search_path: &'a SearchPath,
    /// What a hit has to pass, where the platform has a walk.
    pub walk: Option<&'a Walk>,
    /// The time the age of the record is told at.
    pub now: Instant,
}

/// The word a person types to start the agent the manifest describes: the command its integration
/// declares, otherwise the program name of the first match rule that names no directory.
#[must_use]
pub fn offered_command(manifest: &PluginManifest) -> Option<String> {
    if let Some(declared) = &manifest.command_integration {
        return Some(declared.command.clone());
    }
    manifest
        .match_rules
        .iter()
        .find(|rule| rule.executable.path_suffix.is_empty())
        .map(|rule| rule.executable.file_stem.clone())
}

/// The answer of `host.agent_programs.list`, in the order of the package identifiers. A package
/// whose manifest names no program is not an agent package and is left out.
#[must_use]
#[cfg(test)]
fn assemble(inputs: &Inputs<'_>, candidates: Vec<Candidate>) -> HostAgentProgramsListResult {
    resolve_programs(inputs, candidates, Arc::from([]), Arc::from([])).0
}

pub(crate) fn resolve_programs(
    inputs: &Inputs<'_>,
    candidates: Vec<Candidate>,
    admitted: Arc<[kr_protocol::admission::AdmittedPackage]>,
    standings: Arc<[Standing]>,
) -> (HostAgentProgramsListResult, BTreeMap<PluginId, Selection>) {
    // The directories and the record's facts of ONE record: a report that arrives meanwhile cannot
    // give a look on one record the facts of another.
    let (view, record) = inputs.search_path.snapshot_at(inputs.now);
    let view = Arc::new(view);
    let mut launches = BTreeMap::new();
    let mut looked = |id: &PluginId, manifest: Option<&PluginManifest>| match manifest
        .map(|manifest| lookup(manifest, &view.directories, inputs.walk))
    {
        Some((Look::Found, launch)) => {
            if let Some(executable) = launch {
                launches.insert(id.clone(), executable);
            }
            ProgramLookup::Found
        }
        Some((Look::NoHit, _)) if record.is_some() => ProgramLookup::NotFound,
        _ => ProgramLookup::Unknown,
    };
    let is_agent = |manifest: Option<&PluginManifest>| {
        manifest.is_none_or(|manifest| !manifest.match_rules.is_empty())
    };
    let mut packages: BTreeMap<String, AgentProgram> = BTreeMap::new();
    let installed_ids: std::collections::BTreeSet<_> = inputs
        .installed
        .iter()
        .map(|item| &item.plugin_id)
        .collect();
    for compiled in inputs.generation {
        // An installed package has its one row below, whatever its own rules are.
        if !is_agent(Some(&compiled.manifest)) || installed_ids.contains(&compiled.plugin_id) {
            continue;
        }
        let (build_catalogue_id, build_version, build_package_digest) = compiled.release();
        packages.insert(
            compiled.plugin_id.as_str().to_owned(),
            AgentProgram {
                plugin_id: compiled.plugin_id.clone(),
                label: compiled.manifest.display_name.as_str().to_owned(),
                command: Nullable(offered_command(&compiled.manifest)),
                program: looked(&compiled.plugin_id, Some(&compiled.manifest)),
                installed: false,
                enabled: false,
                admission: Nullable::null(),
                integration_grant_held: false,
                integration: CommandIntegrationState::NotInstalled,
                in_this_build: true,
                build_catalogue_id,
                build_version,
                build_package_digest,
            },
        );
    }
    for installed in &inputs.installed {
        // The release the generation compiled into this build holds for the same package, where it
        // holds one.
        let compiled = inputs
            .generation
            .iter()
            .find(|compiled| compiled.plugin_id == installed.plugin_id);
        // The installation is looked for by the rules of its own release only: where they cannot be
        // read the lookup is unknown, and the compiled release's rules are not put in their place.
        let manifest = installed.manifest.as_ref();
        if !is_agent(manifest) {
            continue;
        }
        let (build_catalogue_id, build_version, build_package_digest) = compiled.map_or_else(
            || (Nullable::null(), Nullable::null(), Nullable::null()),
            Compiled::release,
        );
        packages.insert(
            installed.plugin_id.as_str().to_owned(),
            AgentProgram {
                plugin_id: installed.plugin_id.clone(),
                label: manifest.map_or_else(
                    || installed.plugin_id.as_str().to_owned(),
                    |manifest| manifest.display_name.as_str().to_owned(),
                ),
                command: Nullable(manifest.and_then(offered_command)),
                program: looked(&installed.plugin_id, manifest),
                installed: true,
                enabled: installed.enabled,
                admission: Nullable(installed.admission),
                integration_grant_held: installed.grant_held,
                integration: installed.integration,
                in_this_build: compiled.is_some(),
                build_catalogue_id,
                build_version,
                build_package_digest,
            },
        );
    }
    let setup = select(inputs, &packages, &launches, candidates);
    let mut selections = BTreeMap::new();
    for offer in &setup {
        let row = &packages[offer.plugin_id.as_str()];
        if let (Some(command), Some(program)) = (&row.command.0, launches.remove(&offer.plugin_id))
        {
            selections.insert(
                offer.plugin_id.clone(),
                Selection {
                    path: Arc::clone(&view),
                    program,
                    command: command.clone(),
                    walk: inputs.walk.cloned(),
                    plugin_id: offer.plugin_id.clone(),
                    installed: row.installed,
                    admitted: Arc::clone(&admitted),
                    standings: Arc::clone(&standings),
                },
            );
        }
    }
    (
        HostAgentProgramsListResult {
            search_path: Nullable(record),
            trusts_a_signing_root: inputs.trusts_a_signing_root,
            packages: packages.into_values().collect(),
            setup,
        },
        selections,
    )
}

struct Commands {
    current: BTreeMap<String, PluginId>,
    blocked: std::collections::BTreeSet<String>,
}

fn worker_commands(
    reading: &kr_worker::broker::catalogue::Reading,
    standings: &[Standing],
) -> Option<Commands> {
    use kr_protocol::root::LaunchCommand;
    use kr_worker::broker::catalogue::ReadPackage;
    let by_id: BTreeMap<_, _> = standings.iter().map(|row| (&row.plugin_id, row)).collect();
    let mut blocked = std::collections::BTreeSet::new();
    for (package, read) in &reading.packages {
        let row = by_id.get(&package.plugin_id)?;
        if row.package_digest.as_bytes() != package.package_digest.as_bytes() {
            return None;
        }
        let manifest = row.manifest.as_ref()?;
        match read {
            Ok(ReadPackage::Connector(connector))
                if connector.plugin_id() == row.plugin_id && connector.manifest() == manifest => {}
            Ok(ReadPackage::Declarative(_)) => {}
            _ => {
                let command = offered_command(manifest)?;
                blocked.insert(lookup_name(&command).into_owned());
            }
        }
    }
    let mut current = BTreeMap::new();
    for launch in reading.sources.launch_offers() {
        if let LaunchCommand::Arguments(words) = launch.command
            && let [command] = words.as_slice()
        {
            current.insert(lookup_name(command).into_owned(), launch.plugin_id);
        }
    }
    Some(Commands { current, blocked })
}

pub(crate) fn worker_candidates(
    reading: Option<&kr_worker::broker::catalogue::Reading>,
    standings: &[Standing],
    mut candidates: Vec<Candidate>,
) -> Vec<Candidate> {
    use kr_protocol::agent_programs::SetupPrior;
    use kr_protocol::root::LaunchCommand;

    let Some(reading) = reading else {
        return Vec::new();
    };
    if candidates.is_empty() {
        return candidates;
    }
    let Some(Commands { current, blocked }) = worker_commands(reading, standings) else {
        return Vec::new();
    };
    let mut connectors = Vec::new();
    for item in &mut candidates {
        let Some(package) = item.prospective.take() else {
            continue;
        };
        let Ok(hash) = PayloadDigest::parse(&item.digest) else {
            continue;
        };
        let source = ConnectorSource {
            package_digest: kr_protocol::scalars::Digest256::from_bytes(*hash.as_bytes()),
            package_dir: PathBuf::new(),
            bridge: None,
            granted: Default::default(),
            qualified: Vec::new(),
        };
        if let Ok(connector) = InstalledConnector::assemble(source, package) {
            connectors.push(std::sync::Arc::new(connector));
        }
    }
    let prospective = ConnectorSources::new();
    if !prospective.replace_read(connectors, None).is_empty() {
        return Vec::new();
    }
    let mut allowed = std::collections::BTreeSet::new();
    for launch in prospective.launch_offers() {
        if let LaunchCommand::Arguments(words) = launch.command
            && let [command] = words.as_slice()
        {
            let key = lookup_name(command);
            if !current.contains_key(&*key) && !blocked.contains(&*key) {
                allowed.insert(launch.plugin_id);
            }
        }
    }
    let winners: std::collections::BTreeSet<_> = current
        .into_iter()
        .filter(|(name, _)| !blocked.contains(name))
        .map(|(_, id)| id)
        .collect();
    candidates.retain(|item| match item.offer.prior {
        SetupPrior::UntouchedSeed => winners.contains(&item.offer.plugin_id),
        SetupPrior::NeverInstalled => allowed.contains(&item.offer.plugin_id),
    });
    candidates
}

fn select(
    inputs: &Inputs<'_>,
    packages: &BTreeMap<String, AgentProgram>,
    launches: &BTreeMap<PluginId, Executable>,
    candidates: Vec<Candidate>,
) -> Vec<kr_protocol::agent_programs::AgentSetupOffer> {
    use kr_protocol::agent_programs::SetupPrior;

    if !inputs.trusts_a_signing_root || candidates.is_empty() {
        return Vec::new();
    }
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    let declarations: BTreeMap<_, _> = inputs
        .generation
        .iter()
        .map(|item| (&item.plugin_id, item.manifest.command_integration.is_some()))
        .chain(inputs.installed.iter().map(|item| {
            (
                &item.plugin_id,
                item.manifest
                    .as_ref()
                    .is_some_and(|manifest| manifest.command_integration.is_some()),
            )
        }))
        .collect();
    for row in packages.values() {
        let Some(command) = row.command.0.as_deref().filter(|name| !name.is_empty()) else {
            continue;
        };
        let declared = declarations.get(&row.plugin_id).copied().unwrap_or(false);
        let admitted = row.admission.0 == Some(AgentAdmission::Admitted);
        let effective = matches!(
            row.integration,
            CommandIntegrationState::On | CommandIntegrationState::Off
        );
        groups.entry(lookup_name(command)).or_default().push((
            (!effective, !declared, row.plugin_id.as_str()),
            admitted,
            row,
        ));
    }
    groups
        .into_values()
        .filter_map(|group| {
            let (_, admitted, row) = group.iter().min_by_key(|item| item.0)?;
            if !admitted && group.iter().any(|item| item.1) {
                return None;
            }
            let candidate = candidates
                .iter()
                .find(|item| item.offer.plugin_id == row.plugin_id)?;
            let prior_matches = match candidate.offer.prior {
                SetupPrior::NeverInstalled => !row.installed,
                SetupPrior::UntouchedSeed => {
                    row.installed
                        && row.enabled
                        && *admitted
                        && !row.integration_grant_held
                        && matches!(
                            row.integration,
                            CommandIntegrationState::NotGranted
                                | CommandIntegrationState::NoneDeclared
                        )
                        && !candidate.offer.grant.is_empty()
                }
            };
            (prior_matches
                && row.in_this_build
                && row.program == ProgramLookup::Found
                && launches.contains_key(&row.plugin_id)
                && row.build_catalogue_id.0.as_deref() == Some(kr_plugin_catalogue::seed::OFFICIAL)
                && row.build_version.0.as_ref() == Some(&candidate.version)
                && row.build_package_digest.0.as_ref() == Some(&candidate.digest))
            .then(|| candidate.offer.clone())
        })
        .collect()
}

/// The packages of the generation compiled into this build, read once. A package whose manifest
/// cannot be read is left out: the bundle was checked against its lock when the build was made.
#[must_use]
pub fn compiled_generation() -> &'static [Compiled] {
    static GENERATION: OnceLock<Vec<Compiled>> = OnceLock::new();
    GENERATION.get_or_init(|| {
        let Ok(bundle) = kr_plugin_catalogue::SeedBundle::embedded() else {
            return Vec::new();
        };
        let mut found: BTreeMap<String, Compiled> = BTreeMap::new();
        for package in bundle.packages() {
            let path = format!("{}/{}", package.directory, package.manifest.path);
            if let Some(manifest) = bundle
                .file(&path)
                .and_then(|bytes| serde_json::from_slice::<PluginManifest>(bytes).ok())
            {
                found.insert(
                    package.plugin_id.as_str().to_owned(),
                    Compiled {
                        plugin_id: package.plugin_id.clone(),
                        manifest,
                        catalogue_id: kr_plugin_catalogue::seed::OFFICIAL.to_owned(),
                        version: package.version.to_string(),
                        package_digest: package.manifest.digest.to_string(),
                    },
                );
            }
        }
        found.into_values().collect()
    })
}

/// What the cases of this module build their packages from, on every platform.
#[cfg(test)]
mod fixture {
    use kr_protocol::ids::PluginId;

    use super::{Compiled, compiled_generation};

    /// A manifest that names only `rules`, each a program name and the directories it sits in.
    pub(super) fn manifest_of(plugin: &str, rules: &[(&str, &[&str])]) -> Compiled {
        let base = compiled_generation()
            .iter()
            .find(|compiled| compiled.plugin_id.as_str() == "kalareach/codex")
            .expect("both generations hold codex");
        let mut value = serde_json::to_value(&base.manifest).expect("encodes");
        // The fixture takes its command from the rules alone.
        value["command_integration"] = serde_json::Value::Null;
        value["match_rules"] = serde_json::Value::Array(
            rules
                .iter()
                .enumerate()
                .map(|(index, (stem, suffix))| {
                    serde_json::json!({
                        "id": format!("rule-{index}"),
                        "executable": {
                            "file_stem": stem,
                            "path_suffix": suffix,
                            "version_range": null
                        },
                        "distribution": null,
                        "confidence": "inferred"
                    })
                })
                .collect(),
        );
        Compiled {
            plugin_id: PluginId::new(plugin).expect("an identifier"),
            manifest: serde_json::from_value(value).expect("a manifest"),
            catalogue_id: "fixture-catalogue".to_owned(),
            version: "9.8.7".to_owned(),
            package_digest: format!("fixture-digest-of-{plugin}"),
        }
    }
}

/// The matching of a hit against the rules, which needs no file and so runs on every platform.
#[cfg(test)]
mod recognition {
    use std::path::Path;

    use super::fixture::manifest_of;
    use super::recognised;

    /// A shim of the program is recognised as the program: the search finds `tadprog.cmd` or
    /// `tadprog.ps1` for the name `tadprog`, and the rule that names `tadprog` recognises it where
    /// it recognises the program itself, by its folder and its name. A rule never recognises a file
    /// found for another name, and a rule's directories still bind where the file stands.
    #[test]
    fn a_shim_of_a_program_is_recognised_as_the_program() {
        let manifest =
            manifest_of("k/one", &[("tadprog", &[]), ("tadnarrow", &["opt", "bin"])]).manifest;
        // The whole file name is no match: this is what the look took for a rule's recognition.
        assert!(
            !manifest
                .match_rules
                .iter()
                .any(|rule| rule.executable.matches_path("/opt/bin/tadprog.cmd")),
            "a rule's file stem equals a shim's whole file name"
        );
        for suffix in ["", ".exe", ".cmd", ".ps1"] {
            let program = format!("/opt/bin/tadprog{suffix}");
            assert!(
                recognised(&manifest, "tadprog", Path::new(&program)),
                "{program} is not recognised as tadprog"
            );
            let narrow = format!("/usr/opt/bin/tadnarrow{suffix}");
            assert!(
                recognised(&manifest, "tadnarrow", Path::new(&narrow)),
                "{narrow} is not recognised as tadnarrow"
            );
            let elsewhere = format!("/usr/local/bin/tadnarrow{suffix}");
            assert!(
                !recognised(&manifest, "tadnarrow", Path::new(&elsewhere)),
                "{elsewhere} is recognised outside the directories of its rule"
            );
            let other = format!("/opt/bin/tadother{suffix}");
            assert!(
                !recognised(&manifest, "tadother", Path::new(&other)),
                "{other} is recognised though no rule names it"
            );
        }
    }
}

/// The rules an installed package is looked for by, which need no file and so run on every
/// platform.
#[cfg(test)]
mod installed_rules {
    use std::time::Instant;

    use kr_plugin_sdk::plugin::PluginManifest;
    use kr_protocol::agent_programs::{HostAgentProgramsListResult, ProgramLookup};
    use kr_protocol::hostinfo::CommandIntegrationState;

    use super::fixture::manifest_of;
    use super::{Compiled, Inputs, Installed, assemble};
    use crate::search_path::SearchPath;

    /// An installation of the package `release` names, with the manifest read for it or none.
    fn installed(release: &Compiled, manifest: Option<PluginManifest>) -> Installed {
        Installed {
            plugin_id: release.plugin_id.clone(),
            manifest,
            enabled: false,
            admission: None,
            grant_held: false,
            integration: CommandIntegrationState::Off,
        }
    }

    /// The answer where a search path was reported and holds no directory, so that a package whose
    /// rules were read finds nothing.
    fn answer_of(
        generation: &[Compiled],
        installed: Vec<Installed>,
    ) -> HostAgentProgramsListResult {
        assemble(
            &Inputs {
                installed,
                generation,
                trusts_a_signing_root: true,
                search_path: &SearchPath::of(Vec::new()),
                walk: None,
                now: Instant::now(),
            },
            Vec::new(),
        )
    }

    /// An installed package that names no program is no agent package, and the compiled release's
    /// row, which says that the package is not installed, does not stand in its place.
    #[test]
    fn an_installed_package_with_no_rules_leaves_no_row_of_the_compiled_release() {
        let generation = [manifest_of("k/one", &[("tad-no-such-program", &[])])];
        let release = manifest_of("k/one", &[]);
        let answer = answer_of(
            &generation,
            vec![installed(&release, Some(release.manifest.clone()))],
        );
        assert!(
            answer.packages.is_empty(),
            "a row stands for an installed package that names no program: {answer:?}"
        );
        let control = answer_of(
            &generation,
            vec![installed(
                &generation[0],
                Some(generation[0].manifest.clone()),
            )],
        );
        assert_eq!(control.packages.len(), 1, "{control:?}");
        assert!(control.packages[0].installed, "{control:?}");
    }

    /// Where the installed release's rules cannot be read the package has ONE row and the look is
    /// unknown: the rules of the compiled release are not put in their place.
    #[test]
    fn an_installed_package_whose_rules_cannot_be_read_is_unknown_with_one_row() {
        let generation = [manifest_of("k/one", &[("tad-no-such-program", &[])])];
        let read = answer_of(
            &generation,
            vec![installed(
                &generation[0],
                Some(generation[0].manifest.clone()),
            )],
        );
        assert_eq!(
            read.packages[0].program,
            ProgramLookup::NotFound,
            "control: rules that were read, a search path and no program"
        );
        let unread = answer_of(&generation, vec![installed(&generation[0], None)]);
        assert_eq!(unread.packages.len(), 1, "{unread:?}");
        let package = &unread.packages[0];
        assert!(package.installed && package.in_this_build, "{package:?}");
        assert_eq!(
            package.program,
            ProgramLookup::Unknown,
            "the compiled release's rules were used: {package:?}"
        );
        assert_eq!(package.label, "k/one", "{package:?}");
        assert_eq!(package.command.0, None, "{package:?}");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::fixture::manifest_of;
    use super::*;

    /// A folder of the case's own, removed when it is dropped, whose folders carry the modes the
    /// walk accepts.
    struct Top(PathBuf);

    impl Top {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "a{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).expect("a folder");
            set_mode(&path, 0o755);
            Self(path)
        }

        /// A folder below this one, made with the modes the walk accepts.
        fn folder(&self, relative: &str) -> PathBuf {
            let mut path = self.0.clone();
            for name in relative.split('/') {
                path.push(name);
                if !path.exists() {
                    std::fs::create_dir(&path).expect("a folder");
                }
                set_mode(&path, 0o755);
            }
            path
        }

        fn walk(&self) -> Walk {
            Walk::within(&self.0)
        }
    }

    impl Drop for Top {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("a mode");
    }

    /// A program whose body writes `marker` where it is run, so a run is a file that stands.
    fn program(directory: &Path, name: &str, mode: u32, marker: &Path) -> PathBuf {
        let path = directory.join(name);
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho ran > '{}'\n", marker.display()),
        )
        .expect("a program");
        set_mode(&path, mode);
        path
    }

    fn answer_for(
        generation: &[Compiled],
        directories: Option<Vec<PathBuf>>,
        walk: Option<&Walk>,
    ) -> HostAgentProgramsListResult {
        let search_path = directories.map_or_else(SearchPath::new, SearchPath::of);
        assemble(
            &Inputs {
                installed: Vec::new(),
                generation,
                trusts_a_signing_root: true,
                search_path: &search_path,
                walk,
                now: Instant::now() + Duration::from_secs(1),
            },
            Vec::new(),
        )
    }

    fn eligible(plugin: &str, command: &str, declared: bool) -> Compiled {
        let mut release = manifest_of(plugin, &[(command, &[])]);
        release.catalogue_id = kr_plugin_catalogue::seed::OFFICIAL.to_owned();
        if declared {
            let mut integration = compiled_generation()
                .iter()
                .find_map(|item| item.manifest.command_integration.clone())
                .expect("integration");
            integration.command = command.to_owned();
            release.manifest.command_integration = Some(integration);
        }
        release
    }

    fn candidate(release: &Compiled, seeded: bool) -> Candidate {
        use kr_protocol::agent_programs::{AgentSetupOffer, SetupPrior};
        Candidate {
            prospective: None,
            version: release.version.clone(),
            digest: release.package_digest.clone(),
            offer: AgentSetupOffer {
                plugin_id: release.plugin_id.clone(),
                prior: if seeded {
                    SetupPrior::UntouchedSeed
                } else {
                    SetupPrior::NeverInstalled
                },
                grant: vec!["terminal.input".to_owned()],
            },
        }
    }

    fn admitted(release: &Compiled) -> Installed {
        Installed {
            plugin_id: release.plugin_id.clone(),
            manifest: Some(release.manifest.clone()),
            enabled: true,
            admission: Some(AgentAdmission::Admitted),
            grant_held: false,
            integration: CommandIntegrationState::NotGranted,
        }
    }

    #[test]
    fn setup_keeps_the_existing_start_and_requires_the_exact_release() {
        let top = Top::new();
        let directory = top.folder("bin");
        let marker = top.0.join("ran");
        let executable = program(&directory, "offer", 0o755, &marker);
        let path = SearchPath::of(vec![directory]);
        let walk = top.walk();
        let generation = [eligible("k/one", "offer", true)];
        let release = &generation[0];
        let mut inputs = Inputs {
            installed: vec![admitted(release)],
            generation: &generation,
            trusts_a_signing_root: true,
            search_path: &path,
            walk: Some(&walk),
            now: Instant::now(),
        };
        let answer = |inputs: &Inputs<'_>| assemble(inputs, vec![candidate(release, true)]);
        let result = answer(&inputs);
        assert_eq!(result.setup, [candidate(release, true).offer]);
        assert_eq!(result.packages[0].command.0.as_deref(), Some("offer"));
        let encoded = serde_json::to_string(&result).expect("result");
        assert!(!encoded.contains(top.0.to_str().expect("path")));
        assert!(!marker.exists());
        assert!(
            assemble(&inputs, vec![candidate(release, false)])
                .setup
                .is_empty()
        );
        // Check the offer before the caller uses its identifier as a map key.
        let packages =
            BTreeMap::from([(release.plugin_id.to_string(), result.packages[0].clone())]);
        let launches = BTreeMap::from([(
            release.plugin_id.clone(),
            Executable::of(executable).expect("program"),
        )]);
        let offers = |item| select(&inputs, &packages, &launches, vec![item]);
        assert_eq!(offers(candidate(release, true)), result.setup);
        let mut different = candidate(release, true);
        different.offer.plugin_id = PluginId::new("k/other").expect("identifier");
        assert!(offers(different).is_empty(), "different setup target");

        for field in ["digest", "version", "grant", "id"] {
            let mut changed = candidate(release, true);
            match field {
                "digest" => changed.digest.clear(),
                "version" => changed.version.clear(),
                "grant" => changed.offer.grant.clear(),
                _ => changed.offer.plugin_id = PluginId::new("k/other").expect("identifier"),
            }
            assert!(assemble(&inputs, vec![changed]).setup.is_empty(), "{field}");
        }
        let mut other = generation.clone();
        other[0].catalogue_id.clear();
        inputs.generation = &other;
        assert!(answer(&inputs).setup.is_empty());
        inputs.generation = &generation;
        inputs.trusts_a_signing_root = false;
        assert!(answer(&inputs).setup.is_empty());
        inputs.trusts_a_signing_root = true;
        for state in [
            CommandIntegrationState::Unknown,
            CommandIntegrationState::Unreadable,
            CommandIntegrationState::Conflict,
        ] {
            inputs.installed[0].integration = state;
            assert!(answer(&inputs).setup.is_empty());
        }
        inputs.installed[0].integration = CommandIntegrationState::NotGranted;
        inputs.installed[0].grant_held = true;
        assert!(answer(&inputs).setup.is_empty());
        inputs.installed[0].grant_held = false;
        inputs.installed[0].enabled = false;
        assert!(answer(&inputs).setup.is_empty());
        inputs.installed[0].enabled = true;
        inputs.installed[0].admission = None;
        assert!(answer(&inputs).setup.is_empty());
        inputs.installed.clear();
        assert!(
            assemble(&inputs, vec![candidate(release, false)])
                .setup
                .len()
                == 1
        );
        inputs.walk = None;
        assert!(
            assemble(&inputs, vec![candidate(release, false)])
                .setup
                .is_empty()
        );
    }

    #[test]
    fn setup_ranks_shared_commands_before_filtering() {
        let top = Top::new();
        let directory = top.folder("bin");
        for name in ["shared", "before", "after"] {
            program(&directory, name, 0o755, &top.0.join("ran"));
        }
        let path = SearchPath::of(vec![directory]);
        let walk = top.walk();
        let generation = [
            eligible("k/a", "shared", false),
            eligible("k/b", "shared", true),
            eligible("k/c", "shared", true),
            eligible("k/y", "before", false),
            eligible("k/z", "after", false),
        ];
        let mut inputs = Inputs {
            installed: generation.iter().map(admitted).collect(),
            generation: &generation,
            trusts_a_signing_root: true,
            search_path: &path,
            walk: Some(&walk),
            now: Instant::now(),
        };
        let all = || {
            generation
                .iter()
                .map(|item| candidate(item, true))
                .collect()
        };
        let ids = |inputs: &Inputs<'_>| {
            assemble(inputs, all())
                .setup
                .into_iter()
                .map(|item| item.plugin_id.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&inputs), ["k/z", "k/y", "k/b"]);
        assert!(
            assemble(&inputs, vec![candidate(&generation[0], true)])
                .setup
                .is_empty()
        );
        inputs.installed[2].grant_held = true;
        inputs.installed[2].integration = CommandIntegrationState::Off;
        assert!(
            assemble(&inputs, vec![candidate(&generation[1], true)])
                .setup
                .is_empty()
        );
        inputs.installed[2].grant_held = false;
        inputs.installed[2].integration = CommandIntegrationState::NotGranted;
        inputs.installed.remove(1);
        assert!(
            assemble(&inputs, vec![candidate(&generation[1], false)])
                .setup
                .is_empty()
        );
        let mut other = eligible("k/new", "missing", true);
        other.manifest.match_rules = eligible("k/new", "shared", false).manifest.match_rules;
        inputs.generation = std::slice::from_ref(&other);
        inputs.installed.clear();
        let result = assemble(&inputs, vec![candidate(&other, false)]);
        assert_eq!(result.packages[0].program, ProgramLookup::Found);
        assert!(result.setup.is_empty());
    }

    #[test]
    fn setup_binds_the_report_winner_and_program_at_the_effect() {
        let top = Top::new();
        let directory = top.folder("bin");
        let executable = program(&directory, "selected", 0o755, &top.0.join("ran"));
        let path = SearchPath::of(vec![directory.clone()]);
        let walk = top.walk();
        let generation = [eligible("k/one", "selected", true)];
        let inputs = Inputs {
            installed: Vec::new(),
            generation: &generation,
            trusts_a_signing_root: true,
            search_path: &path,
            walk: Some(&walk),
            now: Instant::now(),
        };
        let pick = || {
            resolve_programs(
                &inputs,
                vec![candidate(&generation[0], false)],
                Arc::from([]),
                Arc::from([]),
            )
            .1
            .remove(&generation[0].plugin_id)
            .expect("winner")
        };
        let mut selection = pick();
        let before = selection.identity();
        assert_eq!(selection.while_current(|| 7).ok(), Some(7));
        assert_eq!(pick().identity(), before);
        // A daemon PATH has no report parser to enforce the search limits.
        for extra in [
            vec![PathBuf::from("/"); kr_protocol::agent_programs::MAX_SEARCH_PATH_ENTRIES],
            vec![
                PathBuf::from("/")
                    .join("x".repeat(kr_protocol::agent_programs::MAX_SEARCH_PATH_BYTES)),
            ],
        ] {
            let mut paths = vec![directory.clone()];
            paths.extend(extra);
            let mut excessive = pick();
            excessive.path = Arc::new(SearchPath::of(paths).snapshot_at(Instant::now()).0);
            assert!(excessive.while_current(|| 7).is_err());
        }
        selection.installed = true;
        assert!(selection.while_current(|| 7).is_err());
        selection.installed = false;
        selection.plugin_id = PluginId::new("k/two").expect("identifier");
        assert_ne!(selection.identity(), before);
        selection.plugin_id = generation[0].plugin_id.clone();
        selection.command.push('x');
        assert_ne!(selection.identity(), before);
        selection.command.pop();
        path.report_at(&[directory.display().to_string()], Instant::now())
            .expect("same path, refreshed report");
        assert_eq!(selection.while_current(|| 7).ok(), Some(7));
        assert_eq!(pick().identity(), before);
        path.report_at(
            &[
                directory.display().to_string(),
                top.folder("other").display().to_string(),
            ],
            Instant::now(),
        )
        .expect("different report");
        assert!(selection.while_current(|| 7).is_err());
        let next = pick();
        assert_ne!(next.identity(), before);
        assert_eq!(next.while_current(|| 7).ok(), Some(7));
        set_mode(&executable, 0o644);
        assert!(next.while_current(|| 7).is_err());
        set_mode(&executable, 0o755);
        let held = pick();
        set_mode(&directory, 0o777);
        assert!(held.while_current(|| 7).is_err());
        set_mode(&directory, 0o755);
        let replacement = program(&directory, "replacement", 0o755, &top.0.join("ran"));
        std::fs::rename(replacement, &executable).expect("replace program");
        assert!(held.while_current(|| 7).is_err());
        assert_ne!(held.identity(), pick().identity());
        let changed = pick();
        std::fs::remove_file(executable).expect("remove program");
        assert!(changed.while_current(|| 7).is_err());
    }

    fn program_of(answer: &HostAgentProgramsListResult, plugin: &str) -> ProgramLookup {
        answer
            .packages
            .iter()
            .find(|package| package.plugin_id.as_str() == plugin)
            .unwrap_or_else(|| panic!("{plugin} is in the answer"))
            .program
    }

    #[test]
    fn a_program_in_an_absolute_directory_is_found() {
        let top = Top::new();
        let bin = top.folder("bin");
        let marker = top.0.join("marker");
        program(&bin, "tadprog", 0o755, &marker);
        let manifest = manifest_of("k/one", &[("tadprog", &[])]).manifest;
        assert_eq!(look(&manifest, &[bin], Some(&top.walk())), Look::Found);
    }

    #[test]
    fn a_program_that_is_never_run_by_the_look_leaves_no_marker() {
        let top = Top::new();
        let bin = top.folder("bin");
        let marker = top.0.join("marker");
        program(&bin, "tadprog", 0o755, &marker);
        let generation = [manifest_of("k/one", &[("tadprog", &[])])];
        let answer = answer_for(&generation, Some(vec![bin]), Some(&top.walk()));
        assert_eq!(program_of(&answer, "k/one"), ProgramLookup::Found);
        assert!(
            !marker.exists(),
            "the stand-in program ran, and the look must never run one"
        );
    }

    #[test]
    fn a_file_this_account_cannot_execute_a_directory_and_a_dangling_link_are_no_hit() {
        let top = Top::new();
        let marker = top.0.join("marker");
        let plain = top.folder("plain");
        program(&plain, "tadprog", 0o644, &marker);
        let directory = top.folder("directory");
        top.folder("directory/tadprog");
        let dangling = top.folder("dangling");
        std::os::unix::fs::symlink(top.0.join("nowhere"), dangling.join("tadprog"))
            .expect("a link");
        let manifest = manifest_of("k/one", &[("tadprog", &[])]).manifest;
        for directory in [plain, directory, dangling] {
            assert_eq!(
                look(
                    &manifest,
                    std::slice::from_ref(&directory),
                    Some(&top.walk())
                ),
                Look::NoHit,
                "{directory:?}"
            );
        }
    }

    #[test]
    fn a_program_in_a_directory_another_account_can_write_is_unvouched_and_so_unknown() {
        let top = Top::new();
        let open = top.folder("open");
        let marker = top.0.join("marker");
        program(&open, "tadprog", 0o755, &marker);
        set_mode(&open, 0o777);
        let manifest = manifest_of("k/one", &[("tadprog", &[])]).manifest;
        assert_eq!(
            look(&manifest, std::slice::from_ref(&open), Some(&top.walk())),
            Look::Unvouched
        );
        let generation = [(manifest_of("k/one", &[("tadprog", &[])]))];
        let answer = answer_for(&generation, Some(vec![open]), Some(&top.walk()));
        assert_eq!(program_of(&answer, "k/one"), ProgramLookup::Unknown);
    }

    #[test]
    fn where_no_walk_is_given_a_hit_is_unknown_and_never_found() {
        let top = Top::new();
        let bin = top.folder("bin");
        let marker = top.0.join("marker");
        program(&bin, "tadprog", 0o755, &marker);
        let generation = [manifest_of("k/one", &[("tadprog", &[])])];
        let answer = answer_for(&generation, Some(vec![bin]), None);
        assert_eq!(program_of(&answer, "k/one"), ProgramLookup::Unknown);
    }

    #[test]
    fn a_package_with_one_rule_that_passes_and_one_that_does_not_is_found() {
        let top = Top::new();
        let good = top.folder("good");
        let open = top.folder("open");
        let marker = top.0.join("marker");
        program(&good, "tadgood", 0o755, &marker);
        program(&open, "tadopen", 0o755, &marker);
        set_mode(&open, 0o777);
        let manifest = manifest_of("k/one", &[("tadopen", &[]), ("tadgood", &[])]).manifest;
        assert_eq!(
            look(&manifest, &[open, good], Some(&top.walk())),
            Look::Found
        );
    }

    #[test]
    fn two_packages_with_one_program_are_both_found() {
        let top = Top::new();
        let bin = top.folder("bin");
        let marker = top.0.join("marker");
        program(&bin, "tadprog", 0o755, &marker);
        let generation = [
            manifest_of("k/one", &[("tadprog", &[])]),
            manifest_of("k/two", &[("tadprog", &[])]),
        ];
        let answer = answer_for(&generation, Some(vec![bin]), Some(&top.walk()));
        assert_eq!(program_of(&answer, "k/one"), ProgramLookup::Found);
        assert_eq!(program_of(&answer, "k/two"), ProgramLookup::Found);
    }

    #[test]
    fn a_rule_with_a_path_suffix_is_found_only_at_its_suffix() {
        let top = Top::new();
        let plain = top.folder("plain");
        let home = top.folder("home");
        let suffixed = top.folder("home/.tad/bin");
        let marker = top.0.join("marker");
        program(&plain, "tadprog", 0o755, &marker);
        program(&suffixed, "tadprog", 0o755, &marker);
        let manifest = manifest_of("k/one", &[("tadprog", &[".tad", "bin"])]).manifest;
        assert_eq!(
            look(&manifest, &[plain], Some(&top.walk())),
            Look::NoHit,
            "the program stands outside its suffix"
        );
        assert_eq!(look(&manifest, &[suffixed], Some(&top.walk())), Look::Found);
        let _ = home;
    }

    #[test]
    fn with_a_record_and_no_hit_the_answer_is_not_found_and_without_one_it_is_unknown() {
        let top = Top::new();
        let empty = top.folder("empty");
        let generation = [manifest_of("k/one", &[("tad-no-such-program", &[])])];
        let with_record = answer_for(&generation, Some(vec![empty]), Some(&top.walk()));
        assert_eq!(program_of(&with_record, "k/one"), ProgramLookup::NotFound);
        assert!(with_record.search_path.0.is_some());
        let without = answer_for(&generation, None, Some(&top.walk()));
        assert_eq!(program_of(&without, "k/one"), ProgramLookup::Unknown);
        assert!(without.search_path.0.is_none());
    }

    #[test]
    fn the_answer_holds_no_path_of_the_fixture() {
        let top = Top::new();
        let bin = top.folder("bin");
        let marker = top.0.join("marker");
        program(&bin, "tadprog", 0o755, &marker);
        let generation = [manifest_of("k/one", &[("tadprog", &[])])];
        let answer = answer_for(&generation, Some(vec![bin]), Some(&top.walk()));
        let text = serde_json::to_string(&answer).expect("encodes");
        let folder = top.0.display().to_string();
        assert!(
            !text.contains(&folder),
            "the encoded answer names the fixture's folder: {text}"
        );
    }

    #[test]
    fn a_package_in_the_generation_and_not_installed_says_so_and_a_package_without_rules_is_left_out()
     {
        let generation = [
            manifest_of("k/one", &[("tad-no-such-program", &[])]),
            manifest_of("k/none", &[]),
        ];
        let answer = answer_for(&generation, None, None);
        assert_eq!(answer.packages.len(), 1);
        let package = &answer.packages[0];
        assert!(!package.installed && !package.enabled && package.in_this_build);
        assert_eq!(package.integration, CommandIntegrationState::NotInstalled);
        assert_eq!(package.command.0.as_deref(), Some("tad-no-such-program"));
    }

    #[test]
    fn an_installed_package_carries_each_state_beside_the_look() {
        let generation = [manifest_of("k/one", &[("tad-no-such-program", &[])])];
        let Compiled {
            plugin_id,
            manifest,
            ..
        } = generation[0].clone();
        let search_path = SearchPath::new();
        let states = [
            (false, CommandIntegrationState::NotGranted, None),
            (true, CommandIntegrationState::Off, None),
            (true, CommandIntegrationState::On, None),
            (
                true,
                CommandIntegrationState::NotAdmitted,
                Some(AgentAdmission::LeftOut {
                    reason: kr_protocol::catalogue::PluginLeftOutReason::Revoked,
                }),
            ),
        ];
        for (grant_held, integration, admission) in states {
            let answer = assemble(
                &Inputs {
                    installed: vec![Installed {
                        plugin_id: plugin_id.clone(),
                        manifest: Some(manifest.clone()),
                        enabled: true,
                        admission: admission.or(Some(AgentAdmission::Admitted)),
                        grant_held,
                        integration,
                    }],
                    generation: &generation,
                    trusts_a_signing_root: false,
                    search_path: &search_path,
                    walk: None,
                    now: Instant::now(),
                },
                Vec::new(),
            );
            let package = &answer.packages[0];
            assert!(package.installed && package.enabled && package.in_this_build);
            assert_eq!(package.integration_grant_held, grant_held);
            assert_eq!(package.integration, integration);
            assert_eq!(
                package.admission.0,
                admission.or(Some(AgentAdmission::Admitted))
            );
            assert!(!answer.trusts_a_signing_root);
        }
    }

    fn the_compiled_generation_answered() -> HostAgentProgramsListResult {
        assemble(
            &Inputs {
                installed: Vec::new(),
                generation: compiled_generation(),
                trusts_a_signing_root: true,
                search_path: &SearchPath::new(),
                walk: None,
                now: Instant::now(),
            },
            Vec::new(),
        )
    }

    #[test]
    fn the_release_named_for_a_package_is_the_one_the_compiled_generation_holds() {
        let bundle = kr_plugin_catalogue::SeedBundle::embedded().expect("the bundled generation");
        let answer = the_compiled_generation_answered();
        assert!(
            !answer.packages.is_empty(),
            "the bundled generation holds agent packages"
        );
        for package in &answer.packages {
            let held = bundle
                .packages()
                .iter()
                .find(|held| held.plugin_id == package.plugin_id)
                .unwrap_or_else(|| panic!("{} is in the bundled generation", package.plugin_id));
            assert_eq!(
                package.build_catalogue_id.0.as_deref(),
                Some(kr_plugin_catalogue::seed::OFFICIAL)
            );
            assert_eq!(package.build_version.0, Some(held.version.to_string()));
            assert_eq!(
                package.build_package_digest.0,
                Some(held.manifest.digest.to_string())
            );
        }
    }

    #[test]
    fn an_installed_package_names_the_release_of_the_generation_and_one_outside_it_names_none() {
        let generation = [
            manifest_of("k/one", &[("tad-no-such-program", &[])]),
            manifest_of("k/two", &[("tad-no-such-program", &[])]),
        ];
        let outside = manifest_of("k/outside", &[("tad-no-such-program", &[])]);
        let installed = |compiled: &Compiled| Installed {
            plugin_id: compiled.plugin_id.clone(),
            manifest: Some(compiled.manifest.clone()),
            enabled: true,
            admission: Some(AgentAdmission::Admitted),
            grant_held: true,
            integration: CommandIntegrationState::Off,
        };
        let answer = assemble(
            &Inputs {
                installed: vec![installed(&generation[1]), installed(&outside)],
                generation: &generation,
                trusts_a_signing_root: true,
                search_path: &SearchPath::new(),
                walk: None,
                now: Instant::now(),
            },
            Vec::new(),
        );
        let package = |plugin: &str| {
            answer
                .packages
                .iter()
                .find(|package| package.plugin_id.as_str() == plugin)
                .unwrap_or_else(|| panic!("{plugin} is in the answer"))
        };
        for plugin in ["k/one", "k/two"] {
            let package = package(plugin);
            assert!(package.in_this_build);
            assert_eq!(
                package.build_catalogue_id.0.as_deref(),
                Some("fixture-catalogue")
            );
            assert_eq!(package.build_version.0.as_deref(), Some("9.8.7"));
            assert_eq!(
                package.build_package_digest.0,
                Some(format!("fixture-digest-of-{plugin}"))
            );
        }
        let outside = package("k/outside");
        assert!(outside.installed && !outside.in_this_build);
        assert!(outside.build_catalogue_id.0.is_none());
        assert!(outside.build_version.0.is_none());
        assert!(outside.build_package_digest.0.is_none());
    }

    /// An installed release is looked for by the rules of its own manifest: a program that only the
    /// compiled release's rule names is no hit for it, and a program its own rule names is found.
    #[test]
    fn an_installed_release_is_looked_for_by_its_own_rules_and_not_the_compiled_ones() {
        let top = Top::new();
        let bin = top.folder("bin");
        let marker = top.0.join("marker");
        program(&bin, "tadcompiled", 0o755, &marker);
        let generation = [manifest_of("k/one", &[("tadcompiled", &[])])];
        let own = manifest_of("k/one", &[("tadown", &[])]);
        let search_path = SearchPath::of(vec![bin.clone()]);
        let walk = top.walk();
        let looked_for_by_its_own_rules = || {
            let answer = assemble(
                &Inputs {
                    installed: vec![Installed {
                        plugin_id: own.plugin_id.clone(),
                        manifest: Some(own.manifest.clone()),
                        enabled: false,
                        admission: None,
                        grant_held: false,
                        integration: CommandIntegrationState::Off,
                    }],
                    generation: &generation,
                    trusts_a_signing_root: true,
                    search_path: &search_path,
                    walk: Some(&walk),
                    now: Instant::now(),
                },
                Vec::new(),
            );
            assert_eq!(answer.packages.len(), 1, "{answer:?}");
            program_of(&answer, "k/one")
        };
        assert_eq!(
            looked_for_by_its_own_rules(),
            ProgramLookup::NotFound,
            "the program that only the compiled release names was taken for the installed one"
        );
        program(&bin, "tadown", 0o755, &marker);
        assert_eq!(looked_for_by_its_own_rules(), ProgramLookup::Found);
        assert!(!marker.exists(), "the look ran a program");
    }

    /// The walk of this host judges a hit as the user the daemon runs as, stops at the root, and
    /// trusts the administrators' group on a Mac and no group elsewhere.
    #[test]
    fn the_walk_of_this_host_is_this_users_and_stops_at_the_root() {
        let walk = Walk::of_this_host().expect("a walk on Unix");
        assert_eq!(walk.stop, PathBuf::from(kr_client::writers::ROOT));
        assert_eq!(walk.uid, kr_ipc::paths::current_uid());
        assert_eq!(
            walk.trusted_group,
            if cfg!(target_os = "macos") {
                Some(kr_client::writers::ADMIN_GROUP)
            } else {
                None
            }
        );
    }

    #[test]
    fn the_answer_for_the_compiled_generation_holds_no_path() {
        let text = serde_json::to_string(&the_compiled_generation_answered()).expect("encodes");
        for place in [
            std::env::temp_dir(),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        ] {
            assert!(
                !text.contains(&place.display().to_string()),
                "the encoded answer names {place:?}: {text}"
            );
        }
    }
}
