//! Where a host looks for agent programs, and what it found.
//!
//! A host looks for the programs of the agent packages it knows on a search path. The path is the
//! one a `kr` command that the user ran reported to the daemon, or the daemon's own where none
//! was reported. Two methods serve it: `host.search_path.report` takes the
//! directories, at the local socket only, and `host.agent_programs.list` tells a device that may
//! manage the host what the look found.
//!
//! The look reads at most a file's metadata and starts no program. A program is `found` or `not
//! found in the known search paths`; the words never say that a program is installed, because the
//! host cannot tell. The answer holds no path of any file or directory. The daemon keeps the report
//! in its memory and in a file of the environment's state directory, so a restart keeps it.
//!
//! Only the list result carries the read-only metadata marker, so a later release may add an
//! optional member to it. The request, the report result and the nested records are closed.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::catalogue::PluginLeftOutReason;
use crate::hostinfo::CommandIntegrationState;
use crate::ids::PluginId;
use crate::scalars::{Nullable, U64};

/// The most directories one search path report holds. A report over it is refused whole.
pub const MAX_SEARCH_PATH_ENTRIES: usize = 256;

/// The most bytes the directories of one search path report hold, added together. A report over it
/// is refused whole.
pub const MAX_SEARCH_PATH_BYTES: usize = 16 * 1024;

/// The parameters of `host.search_path.report`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostSearchPathReportParams {
    /// The directories of the reporting command's search path in the order they are searched: at
    /// most 256, and at most 16,384 bytes in all. An empty or relative entry is dropped; a report
    /// over either bound is refused whole.
    pub directories: Vec<String>,
}

/// The result of `host.search_path.report`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostSearchPathReportResult {
    /// How many directories the host kept.
    pub kept: U64,
    /// How many entries the host dropped, being empty or relative.
    pub dropped: U64,
}

/// Where the search path of a record came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchPathSource {
    /// A `kr` command that the user ran reported it.
    KrCommand,
}

/// The record of the search path the daemon holds, without its directories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchPathRecord {
    /// Where the record came from.
    pub source: SearchPathSource,
    /// How many seconds ago the host received the record.
    pub age_seconds: U64,
}

/// What the look for one package's programs came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProgramLookup {
    /// A program one of the package's match rules names is found in the known search paths, and
    /// nobody but the user and the administrators can write it or the folders on its way.
    Found,
    /// A search path was reported, and no program of the package is found in the known search
    /// paths.
    NotFound,
    /// The host cannot say. This is so in three cases. No search path was reported and the
    /// daemon's own has no program of the package. A program of the package stands on the path and
    /// the host cannot vouch for it: another account can write it or a folder on its way, or this
    /// platform has no check. The rules of an installed package cannot be read. The answer gives no
    /// reason and no path.
    Unknown,
}

/// Whether the admissions in force let new bindings use an installation, without the free text a
/// device reads in `plugin.list`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentAdmission {
    /// New bindings may use it.
    Admitted,
    /// The admissions leave it out, so no new binding uses it.
    LeftOut {
        /// Why, as a kind a program can act on.
        reason: PluginLeftOutReason,
    },
}

/// One agent package and what stands of it on this host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentProgram {
    /// The package.
    pub plugin_id: PluginId,
    /// The name the package gives the agent.
    pub label: String,
    /// The word a person types to start the agent, where the package gives one.
    pub command: Nullable<String>,
    /// What the look for the package's programs came to.
    pub program: ProgramLookup,
    /// Whether the package is installed here.
    pub installed: bool,
    /// Whether the installation is enabled.
    pub enabled: bool,
    /// Whether the admissions in force let new bindings use the installation; null where the
    /// package is not installed or the admissions could not be read.
    pub admission: Nullable<AgentAdmission>,
    /// Whether the installation holds the grant the package's command integration needs.
    pub integration_grant_held: bool,
    /// What a session created now gets of the package's command integration.
    pub integration: CommandIntegrationState,
    /// Whether the package generation compiled into this build holds the package.
    pub in_this_build: bool,
    /// The id of the catalogue of this build's compiled generation, as `plugin.install` takes it;
    /// null where the compiled generation does not hold the package.
    pub build_catalogue_id: Nullable<String>,
    /// The version of the release the compiled generation holds, as `plugin.install` takes it; null
    /// where the compiled generation does not hold the package.
    pub build_version: Nullable<String>,
    /// The package hash of that release, as `plugin.install` takes it; null where the compiled
    /// generation does not hold the package. It is the hash of the compiled generation's release,
    /// and not of a release installed here.
    pub build_package_digest: Nullable<String>,
}

/// The parameters of `host.agent_programs.list`. There are none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostAgentProgramsListParams {}

/// The recorded state before setup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupPrior {
    /// No installation.
    NeverInstalled,
    /// No change since seeding.
    UntouchedSeed,
}

/// A suggestion for the matching package's exact build release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSetupOffer {
    /// The package identifier.
    pub plugin_id: PluginId,
    /// The installation history.
    pub prior: SetupPrior,
    /// Requested capability identifiers.
    pub grant: Vec<String>,
}

/// The result of `host.agent_programs.list`: where the host looked, and each agent package with
/// what the look found and what stands of the package.
///
/// This is the only type here that carries read-only metadata, so a later release may add an
/// optional member to it without a change of level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(extend("x-kalareach-read-only-metadata" = true))]
pub struct HostAgentProgramsListResult {
    /// The search path record the look used; null where none stands and the look used the
    /// daemon's own search path.
    pub search_path: Nullable<SearchPathRecord>,
    /// Whether this build trusts a signing root at all. A build that trusts none installs nothing
    /// from its compiled generation.
    pub trusts_a_signing_root: bool,
    /// The agent packages, in the order of their identifiers.
    pub packages: Vec<AgentProgram>,
    /// Suggestions in command order. These grant no authority.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<AgentSetupOffer>,
}
