//! Package validation.
//!
//! This is the check a host runs before it trusts anything in a package, a publisher runs before
//! it signs one, and the catalogue pipeline runs on every package it indexes. All three run the
//! same code, so a package that a publisher's build accepted is a package a host accepts.
//!
//! Validation is total and offline. It reads the directory, parses the manifests, and reports
//! every finding it has rather than stopping at the first, because a publisher fixing a package
//! wants the whole list. It executes nothing: no script, no Wasm, no installation step. A signed
//! package establishes provenance, not safety, and this module is where the safety part happens.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;

use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::arrivals::{ARRIVALS, PROMPT_ATTACHMENTS};
use crate::capability::PluginCapability;
use crate::connector::{
    AgentMessageRoute, AttachmentRoute, BrokerTransport, ConnectorManifest, DecisionDestination,
    DecisionResponse, FieldPath, FieldSegment, Framing, MAX_CLASSIFIED_METHODS,
    MAX_DECISION_VALUE_BYTES, MAX_FIELD_PATH_DEPTH, MAX_OBSERVED_ROUTES, MAX_REQUEST_CONDITIONS,
    MAX_RESPONSE_METHODS, MAX_TEMPLATE_DEPTH, MAX_TEMPLATE_LITERAL_BYTES, MAX_TEMPLATE_NODES,
    MethodClass, Observation, OperationRoute, Operations, RequestCondition, ResponseCorrelation,
    RouteDirection, TemplateHole, paths_overlap,
};
use crate::digest::PayloadDigest;
use crate::effect::{
    ActionDeclaration, ActionImplementation, AttachmentInsertion, MAX_PARAMETER_CHOICES,
    MAX_PARAMETERS, MAX_TEXT_SEGMENTS, ParameterKind, ParameterSchema,
};
use crate::forwarder;
use crate::ids::ActionName;
use crate::launch_variables::LaunchPermits;
use crate::limits::MANIFEST_BYTES;
use crate::matching::OperatingSystem;
use crate::package::{
    CONNECTOR_FILE, MANIFEST_FILE, MAX_PACKAGE_BYTES, MAX_PACKAGE_FILES, PRESENTATION_FILE,
    Package, PackageFile,
};
use crate::paths::{PackagePath, find_collisions};
use crate::plugin::{
    BridgeRemoval, BridgeStep, NativeBridge, PayloadRef, PayloadRole, PluginManifest,
};
use crate::presentation::{
    Control, MAX_CONTROLS, MAX_DOCUMENT_NODES, NodeBody, PresentationManifest,
};
use crate::version::{PackageVersion, VersionRange, sdk_version, wit_version};

/// A stable code for one kind of finding.
///
/// Codes are part of the contract: a publisher's build, a catalogue pipeline and a host all
/// report the same code for the same defect, so a fixture can assert on it and a person can look
/// it up.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FindingCode {
    /// The package directory could not be read.
    DirectoryUnreadable,
    /// A required manifest was absent.
    ManifestMissing,
    /// A manifest did not parse against the closed schema.
    ManifestUnreadable,
    /// The manifest format version is not the one this build reads.
    ManifestVersionUnsupported,
    /// A path in the package is unsafe.
    UnsafePath,
    /// A directory entry is not a regular file.
    NotARegularFile,
    /// Two paths name the same file after case folding.
    CaseCollidingPath,
    /// The manifest declares the same path twice.
    DuplicatePath,
    /// A file is on disk that the manifest does not declare.
    UndeclaredFile,
    /// The manifest declares a file that is not on disk.
    MissingPayload,
    /// A file's length is not the length the manifest declared.
    SizeMismatch,
    /// A file's digest is not the digest the manifest declared.
    DigestMismatch,
    /// The package is larger than one package may be.
    PackageTooLarge,
    /// The package holds more files than one package may.
    TooManyFiles,
    /// A version range admits every version.
    UnboundedVersionRange,
    /// A version range excludes the SDK that would have to run the package.
    VersionRangeExcludesHost,
    /// The package declares no match rule, so nothing would ever activate it.
    NoMatchRules,
    /// The package declares no platform, so nothing would ever run it.
    NoPlatforms,
    /// Two actions share an identifier.
    DuplicateActionId,
    /// A control names an action the manifest does not register.
    ActionNotRegistered,
    /// An action declares an effect class whose capability the package does not request.
    EffectWithoutCapability,
    /// The package requests the same capability twice.
    DuplicateCapability,
    /// The package ships a native bridge without requesting the capability to install one.
    BridgeWithoutCapability,
    /// The package contributes attachments without requesting the capability to act upstream.
    AttachmentWithoutCapability,
    /// A visibility predicate breaks the grammar's bounds.
    PredicateInvalid,
    /// A parameter schema breaks its bounds.
    ParameterSchemaInvalid,
    /// The presentation document holds more nodes or controls than one document may.
    DocumentTooLarge,
    /// The voice projection names a node or control the document does not hold.
    VoiceProjectionUnknown,
    /// A connector table breaks its bounds.
    ConnectorTableInvalid,
    /// A connector table classifies a method it never routes.
    ConnectorMethodUnrouted,
    /// The manifest declares a connector payload but the package has no connector table.
    ConnectorPayloadMissing,
    /// The package ships a connector table the manifest does not declare.
    ConnectorUndeclared,
    /// The connector belongs to a different package.
    ConnectorPluginMismatch,
    /// An action declares an effect class that is not in the closed vocabulary.
    UnknownEffectClass,
    /// The package requests a capability that is not in the closed vocabulary.
    UnknownCapability,
    /// A file name is not valid UTF-8.
    NameNotUtf8,
    /// A JSON document repeats a member name.
    DuplicateMember,
    /// A structural payload role is declared at the wrong path or more than once.
    PayloadRoleInvalid,
    /// An action's implementation cannot produce the effect class it declares.
    ImplementationMismatch,
    /// An action's implementation refers to something the package does not carry.
    ImplementationUnsatisfied,
    /// A native bridge recipe is incomplete, refers to something absent, or has a statement that
    /// holds the words the host writes before its own reading of a command integration.
    BridgeRecipeInvalid,
    /// Two document nodes or two controls share an identifier.
    DuplicateElementId,
    /// A control's parameters do not narrow its action's.
    ControlParametersWiden,
    /// A catalogue qualification result claims something the catalogue cannot know.
    QualificationInvalid,
    /// The package declares a command integration without requesting the capability to apply it.
    IntegrationWithoutCapability,
    /// A command integration names something other than a bare command of the package, adds a
    /// flag it may not, sets a variable the contract does not permit, or declares a backend that
    /// breaks the contract.
    IntegrationInvalid,
    /// The package declares a launch probe without requesting the capability to run it.
    LaunchProbeWithoutCapability,
    /// A launch probe passes an argument it may not, carries an option it may not or names a
    /// mode pointer that is not one.
    LaunchProbeInvalid,
    /// The package declares an ACP launch without requesting the grants it needs: the launch
    /// grant, and the two approval grants that let an approval the agent asks for be answered.
    AcpLaunchWithoutCapability,
    /// An ACP launch lists no required name, names a required name it does not pass, lists no
    /// platform or one the package does not support, or breaks the shape of a name or a constant.
    AcpLaunchInvalid,
}

impl FindingCode {
    /// Every finding code, in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::DirectoryUnreadable,
        Self::ManifestMissing,
        Self::ManifestUnreadable,
        Self::ManifestVersionUnsupported,
        Self::UnsafePath,
        Self::NotARegularFile,
        Self::CaseCollidingPath,
        Self::DuplicatePath,
        Self::UndeclaredFile,
        Self::MissingPayload,
        Self::SizeMismatch,
        Self::DigestMismatch,
        Self::PackageTooLarge,
        Self::TooManyFiles,
        Self::UnboundedVersionRange,
        Self::VersionRangeExcludesHost,
        Self::NoMatchRules,
        Self::NoPlatforms,
        Self::DuplicateActionId,
        Self::ActionNotRegistered,
        Self::EffectWithoutCapability,
        Self::DuplicateCapability,
        Self::BridgeWithoutCapability,
        Self::AttachmentWithoutCapability,
        Self::PredicateInvalid,
        Self::ParameterSchemaInvalid,
        Self::DocumentTooLarge,
        Self::VoiceProjectionUnknown,
        Self::ConnectorTableInvalid,
        Self::ConnectorMethodUnrouted,
        Self::ConnectorPayloadMissing,
        Self::ConnectorUndeclared,
        Self::ConnectorPluginMismatch,
        Self::UnknownEffectClass,
        Self::UnknownCapability,
        Self::NameNotUtf8,
        Self::DuplicateMember,
        Self::PayloadRoleInvalid,
        Self::ImplementationMismatch,
        Self::ImplementationUnsatisfied,
        Self::BridgeRecipeInvalid,
        Self::DuplicateElementId,
        Self::ControlParametersWiden,
        Self::QualificationInvalid,
        Self::IntegrationWithoutCapability,
        Self::IntegrationInvalid,
        Self::LaunchProbeWithoutCapability,
        Self::LaunchProbeInvalid,
        Self::AcpLaunchWithoutCapability,
        Self::AcpLaunchInvalid,
    ];

    /// Returns the stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectoryUnreadable => "directory_unreadable",
            Self::ManifestMissing => "manifest_missing",
            Self::ManifestUnreadable => "manifest_unreadable",
            Self::ManifestVersionUnsupported => "manifest_version_unsupported",
            Self::UnsafePath => "unsafe_path",
            Self::NotARegularFile => "not_a_regular_file",
            Self::CaseCollidingPath => "case_colliding_path",
            Self::DuplicatePath => "duplicate_path",
            Self::UndeclaredFile => "undeclared_file",
            Self::MissingPayload => "missing_payload",
            Self::SizeMismatch => "size_mismatch",
            Self::DigestMismatch => "digest_mismatch",
            Self::PackageTooLarge => "package_too_large",
            Self::TooManyFiles => "too_many_files",
            Self::UnboundedVersionRange => "unbounded_version_range",
            Self::VersionRangeExcludesHost => "version_range_excludes_host",
            Self::NoMatchRules => "no_match_rules",
            Self::NoPlatforms => "no_platforms",
            Self::DuplicateActionId => "duplicate_action_id",
            Self::ActionNotRegistered => "action_not_registered",
            Self::EffectWithoutCapability => "effect_without_capability",
            Self::DuplicateCapability => "duplicate_capability",
            Self::BridgeWithoutCapability => "bridge_without_capability",
            Self::AttachmentWithoutCapability => "attachment_without_capability",
            Self::PredicateInvalid => "predicate_invalid",
            Self::ParameterSchemaInvalid => "parameter_schema_invalid",
            Self::DocumentTooLarge => "document_too_large",
            Self::VoiceProjectionUnknown => "voice_projection_unknown",
            Self::ConnectorTableInvalid => "connector_table_invalid",
            Self::ConnectorMethodUnrouted => "connector_method_unrouted",
            Self::ConnectorPayloadMissing => "connector_payload_missing",
            Self::ConnectorUndeclared => "connector_undeclared",
            Self::ConnectorPluginMismatch => "connector_plugin_mismatch",
            Self::UnknownEffectClass => "unknown_effect_class",
            Self::UnknownCapability => "unknown_capability",
            Self::NameNotUtf8 => "name_not_utf8",
            Self::DuplicateMember => "duplicate_member",
            Self::PayloadRoleInvalid => "payload_role_invalid",
            Self::ImplementationMismatch => "implementation_mismatch",
            Self::ImplementationUnsatisfied => "implementation_unsatisfied",
            Self::BridgeRecipeInvalid => "bridge_recipe_invalid",
            Self::DuplicateElementId => "duplicate_element_id",
            Self::ControlParametersWiden => "control_parameters_widen",
            Self::QualificationInvalid => "qualification_invalid",
            Self::IntegrationWithoutCapability => "integration_without_capability",
            Self::IntegrationInvalid => "integration_invalid",
            Self::LaunchProbeWithoutCapability => "launch_probe_without_capability",
            Self::LaunchProbeInvalid => "launch_probe_invalid",
            Self::AcpLaunchWithoutCapability => "acp_launch_without_capability",
            Self::AcpLaunchInvalid => "acp_launch_invalid",
        }
    }
}

/// One thing wrong with a package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Finding {
    /// What kind of thing it is.
    pub code: FindingCode,
    /// Where in the package it is, where it is in one place.
    pub path: Option<String>,
    /// What exactly is wrong.
    pub detail: String,
}

impl Finding {
    fn new(code: FindingCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            path: None,
            detail: detail.into(),
        }
    }

    fn at(code: FindingCode, path: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            code,
            path: Some(path.into()),
            detail: detail.into(),
        }
    }
}

impl core::fmt::Display for Finding {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match &self.path {
            Some(path) => write!(formatter, "{}: {path}: {}", self.code.as_str(), self.detail),
            None => write!(formatter, "{}: {}", self.code.as_str(), self.detail),
        }
    }
}

/// Everything validation found.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Report {
    /// The findings, in the order they were produced.
    pub findings: Vec<Finding>,
}

impl Report {
    /// Returns true when nothing is wrong.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.findings.is_empty()
    }

    /// Returns the distinct finding codes, in a stable order.
    #[must_use]
    pub fn codes(&self) -> Vec<FindingCode> {
        let unique: BTreeSet<FindingCode> = self.findings.iter().map(|f| f.code).collect();
        unique.into_iter().collect()
    }

    /// Returns true when the report holds at least one finding with this code.
    #[must_use]
    pub fn has(&self, code: FindingCode) -> bool {
        self.findings.iter().any(|finding| finding.code == code)
    }

    fn push(&mut self, finding: Finding) {
        self.findings.push(finding);
    }
}

/// The outcome of validating a package directory.
#[derive(Clone, Debug)]
pub struct Validated {
    /// The package, where enough of it parsed to build one.
    pub package: Option<Package>,
    /// Everything that is wrong with it.
    pub report: Report,
}

/// The names one directory lists, in the order its listing gives them.
type Names = Box<dyn Iterator<Item = std::io::Result<OsString>>>;

/// How the scan lists a directory.
type Listing<'a> = &'a dyn Fn(&Dir) -> std::io::Result<Names>;

/// A directory's own listing: its entries in the order the file system gives them, one at a time.
fn listed_by_the_file_system(directory: &Dir) -> std::io::Result<Names> {
    Ok(Box::new(
        directory
            .entries()?
            .map(|entry| entry.map(|entry| entry.file_name())),
    ))
}

/// Validates a package directory.
///
/// Nothing in the directory is executed. Symbolic links are rejected rather than followed, so a
/// package cannot reach outside itself by pointing at something.
#[must_use]
pub fn validate_package_directory(directory: &Path) -> Validated {
    validate(directory, &listed_by_the_file_system)
}

/// Validates a package directory, with the names each directory lists put in the order `order`
/// gives, so that a test sets the order the scan meets the files in and no file system's own
/// order decides what the test shows.
#[cfg(feature = "testing")]
#[must_use]
pub fn validate_package_directory_in_order(
    directory: &Path,
    order: &dyn Fn(&mut Vec<OsString>),
) -> Validated {
    validate(directory, &|listed| {
        let mut names = listed_by_the_file_system(listed)?.collect::<std::io::Result<Vec<_>>>()?;
        order(&mut names);
        Ok(Box::new(names.into_iter().map(Ok)))
    })
}

fn validate(directory: &Path, listing: Listing<'_>) -> Validated {
    let mut report = Report::default();
    let Some(scanned) = scan(directory, listing, &mut report) else {
        return Validated {
            package: None,
            report,
        };
    };
    finish(scanned, report)
}

/// Checks the files of a compiled package without extracting them.
#[must_use]
pub fn validate_package_bytes(bytes: &BTreeMap<PackagePath, &[u8]>) -> Validated {
    let mut report = Report::default();
    let mut scanned = Scanned::default();
    let mut total = 0u64;
    if bytes.len() > MAX_PACKAGE_FILES {
        report.push(Finding::new(
            FindingCode::TooManyFiles,
            "too many package files",
        ));
        return Validated {
            package: None,
            report,
        };
    }
    let installed = bytes
        .iter()
        .find(|(path, _)| path.as_str() == MANIFEST_FILE)
        .filter(|(_, file)| file.len() as u64 <= MANIFEST_BYTES)
        .map_or_else(BTreeSet::new, |(_, file)| installed_sources(file));
    let mut kept = 0;
    for (path, file) in bytes {
        total = total.saturating_add(file.len() as u64);
        if total > MAX_PACKAGE_BYTES
            || (is_manifest_name(path.as_str()) && file.len() as u64 > MANIFEST_BYTES)
        {
            report.push(Finding::at(
                FindingCode::PackageTooLarge,
                path.to_string(),
                "package or manifest exceeds its byte limit",
            ));
            return Validated {
                package: None,
                report,
            };
        }
        scanned.add(path.clone(), file, &installed, &mut kept);
    }
    finish(scanned, report)
}

fn finish(scanned: Scanned, mut report: Report) -> Validated {
    let Scanned {
        files,
        manifests,
        shell_forms,
        sources,
    } = scanned;
    check_file_set(&files, &mut report);

    let Some(manifest) = read_plugin_manifest(&manifests, &mut report) else {
        return Validated {
            package: None,
            report,
        };
    };
    // A package that needs another SDK than this one is refused for that alone. Its presentation
    // and its connector table may be written for a version that has members this one lacks, so
    // neither is read, and no later check runs: every finding it would add is either about those
    // tables or about a package this host does not read.
    if let Some(finding) = sdk_range_refusal(&manifest.sdk_range) {
        report.push(finding);
        return Validated {
            package: None,
            report,
        };
    }
    let presentation =
        read_manifest::<PresentationManifest>(&manifests, PRESENTATION_FILE, &mut report);
    let connector_present = manifests.contains_key(CONNECTOR_FILE);
    let connector = if connector_present {
        read_manifest::<ConnectorManifest>(&manifests, CONNECTOR_FILE, &mut report)
    } else {
        None
    };

    if let Some(presentation) = &presentation
        && presentation.manifest_version != PresentationManifest::CURRENT_VERSION
    {
        report.push(Finding::at(
            FindingCode::ManifestVersionUnsupported,
            PRESENTATION_FILE,
            format!(
                "manifest version {} is not version {}",
                presentation.manifest_version,
                PresentationManifest::CURRENT_VERSION
            ),
        ));
    }
    if let Some(connector) = &connector
        && connector.manifest_version != ConnectorManifest::CURRENT_VERSION
    {
        report.push(Finding::at(
            FindingCode::ManifestVersionUnsupported,
            CONNECTOR_FILE,
            format!(
                "manifest version {} is not version {}",
                connector.manifest_version,
                ConnectorManifest::CURRENT_VERSION
            ),
        ));
    }

    if let Some(table) = manifests
        .get(CONNECTOR_FILE)
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
    {
        // Preserve the arrival diagnostic for an explicit null without adding
        // unrelated findings to other unreadable manifests.
        if connector.is_some() {
            check_arrivals(&manifest.sdk_range, &table, &mut report);
        } else if table
            .get("terminal_commands")
            .is_some_and(serde_json::Value::is_null)
        {
            check_arrivals(
                &manifest.sdk_range,
                &serde_json::json!({"terminal_commands": null}),
                &mut report,
            );
        }
    }

    check_manifest(&manifest, connector.as_ref(), &mut report);
    check_payloads(&manifest, &files, &mut report);
    check_forwarder_forms(&manifest, &shell_forms, &mut report);
    if let Some(presentation) = &presentation {
        check_presentation(&manifest, presentation, &mut report);
    }
    check_connector_presence(
        &manifest,
        connector_present,
        connector.as_ref(),
        &mut report,
    );
    if let Some(connector) = &connector {
        check_connector(connector, &mut report);
        check_hook_events(&manifest, connector, &mut report);
    }
    check_placement(&manifest, connector.as_ref(), &sources, &mut report);
    check_statement(&manifest, connector.as_ref(), &mut report);

    let package = presentation.map(|presentation| Package {
        manifest,
        presentation,
        connector,
        files,
    });
    Validated { package, report }
}

/// What one pass over a package directory found.
#[derive(Default)]
struct Scanned {
    /// Every file, by path, with its length and digest.
    files: Vec<PackageFile>,
    /// The text of each manifest, exactly as it was hashed.
    ///
    /// The manifests are parsed from these bytes rather than read again. Reading a file twice is
    /// two chances for it to be a different file, and the digest a package is pinned by would then
    /// cover something other than what was validated.
    manifests: BTreeMap<String, Vec<u8>>,
    /// The paths of the files that write the forwarder as a line a POSIX shell runs.
    shell_forms: BTreeSet<String>,
    /// The bytes of the files a native bridge's recipe installs, up to [`SOURCES_BYTES`] in all,
    /// which the bridge's registration files are checked from without reading them again. No
    /// other file is kept: no check reads one.
    sources: BTreeMap<String, Vec<u8>>,
}

/// The most of a package's files the scan keeps for the checks of a bridge's registration files:
/// no file over a mebibyte, and eight mebibytes in all. Only the files the recipe installs count
/// against it, so a package's other files never take the place of one.
const SOURCES_BYTES: usize = 8 << 20;

/// The package path each file a native bridge's recipe installs is read from, as the plugin
/// manifest's own bytes name them. A manifest this host cannot read names none: it is refused
/// where it is read, and no later check runs.
fn installed_sources(manifest: &[u8]) -> BTreeSet<String> {
    let Ok(text) = std::str::from_utf8(manifest) else {
        return BTreeSet::new();
    };
    let Ok(manifest) = serde_json::from_str::<PluginManifest>(text) else {
        return BTreeSet::new();
    };
    manifest
        .native_bridge
        .0
        .iter()
        .flat_map(|bridge| bridge.install.iter())
        .filter_map(|step| match step {
            BridgeStep::InstallFile { source, .. } => Some(source.as_str().to_owned()),
            BridgeStep::AddConfigurationKey { .. } => None,
        })
        .collect()
}

fn scan(directory: &Path, listing: Listing<'_>, report: &mut Report) -> Option<Scanned> {
    // The walk is anchored to a directory handle. Every open below resolves inside that handle, so
    // a link, an absolute path or a `..` cannot reach outside the package, and a directory replaced
    // during the walk cannot redirect a read: the handle refers to the directory that was opened,
    // not to the name it was opened by. Checking each path as text and then opening it by path
    // would leave the gap between the two.
    let root = match Dir::open_ambient_dir(directory, ambient_authority()) {
        Ok(root) => root,
        Err(error) => {
            report.push(Finding::new(
                FindingCode::DirectoryUnreadable,
                format!("{}: {error}", directory.display()),
            ));
            return None;
        }
    };

    let mut scanned = Scanned::default();
    // The files the recipe installs, known once the root's manifest is read, which is before any
    // other file is.
    let mut installed: BTreeSet<String> = BTreeSet::new();
    let mut kept: usize = 0;
    let mut total: u64 = 0;
    let mut queue: Vec<(Dir, Vec<String>)> = vec![(root, Vec::new())];
    while let Some((current, prefix)) = queue.pop() {
        let entries = match listing(&current) {
            Ok(entries) => entries,
            Err(error) => {
                report.push(Finding::new(
                    FindingCode::DirectoryUnreadable,
                    format!("{}: {error}", display_prefix(directory, &prefix)),
                ));
                return None;
            }
        };
        // The root's manifest is read before any other file, whatever order the listing gives, so
        // that the files its recipe installs are known when the others are read and are the ones
        // kept. Its entry is found by a lookup: the listing is never held whole.
        let manifest_first = if prefix.is_empty() {
            listing(&current).ok().and_then(|mut names| {
                names.find(|name| name.as_ref().is_ok_and(|name| name == MANIFEST_FILE))
            })
        } else {
            None
        };
        let found = manifest_first.is_some();
        let later = entries
            .filter(move |name| !(found && name.as_ref().is_ok_and(|name| name == MANIFEST_FILE)));
        for name in manifest_first.into_iter().chain(later) {
            let name_os = match name {
                Ok(name) => name,
                Err(error) => {
                    report.push(Finding::new(
                        FindingCode::DirectoryUnreadable,
                        format!("{}: {error}", display_prefix(directory, &prefix)),
                    ));
                    return None;
                }
            };
            let Some(name) = name_os.to_str().map(str::to_owned) else {
                report.push(Finding::at(
                    FindingCode::NameNotUtf8,
                    format!("{}/{}", prefix.join("/"), name_os.to_string_lossy()),
                    "a package file name is valid UTF-8; a name that is not cannot be declared",
                ));
                continue;
            };
            let mut segments = prefix.clone();
            segments.push(name);
            let relative = segments.join("/");

            let metadata = match current.symlink_metadata(&name_os) {
                Ok(metadata) => metadata,
                Err(error) => {
                    report.push(Finding::at(
                        FindingCode::DirectoryUnreadable,
                        relative,
                        error.to_string(),
                    ));
                    continue;
                }
            };
            let kind = metadata.file_type();
            if kind.is_symlink() {
                report.push(Finding::at(
                    FindingCode::NotARegularFile,
                    relative,
                    "a package holds regular files only; a link can point outside the package",
                ));
                continue;
            }
            if kind.is_dir() {
                if let Err(rejection) = PackagePath::new(relative.clone()) {
                    report.push(Finding::at(
                        FindingCode::UnsafePath,
                        relative,
                        rejection.to_string(),
                    ));
                    continue;
                }
                // The open refuses a link, so a directory replaced by one between the metadata
                // check and this call is refused rather than descended into.
                match current.open_dir_nofollow(&name_os) {
                    Ok(child) => queue.push((child, segments)),
                    Err(error) => report.push(Finding::at(
                        FindingCode::DirectoryUnreadable,
                        relative,
                        error.to_string(),
                    )),
                }
                continue;
            }
            if !kind.is_file() {
                report.push(Finding::at(
                    FindingCode::NotARegularFile,
                    relative,
                    "a package holds regular files only",
                ));
                continue;
            }
            let path = match PackagePath::new(relative.clone()) {
                Ok(path) => path,
                Err(rejection) => {
                    report.push(Finding::at(
                        FindingCode::UnsafePath,
                        relative,
                        rejection.to_string(),
                    ));
                    continue;
                }
            };

            // The length comes from the directory entry, so a file is measured against the package
            // budget before any of it is read into memory.
            let size_bytes = metadata.len();
            total = total.saturating_add(size_bytes);
            if size_bytes > MAX_PACKAGE_BYTES || total > MAX_PACKAGE_BYTES {
                report.push(Finding::at(
                    FindingCode::PackageTooLarge,
                    relative,
                    format!(
                        "reading it would take the package past the {MAX_PACKAGE_BYTES} byte limit"
                    ),
                ));
                return Some(scanned);
            }
            let limit = if is_manifest_name(path.as_str()) {
                MANIFEST_BYTES
            } else {
                MAX_PACKAGE_BYTES
            };
            match read_bounded(&current, &name_os, limit) {
                Ok(bytes) => {
                    if path.as_str() == MANIFEST_FILE {
                        installed = installed_sources(&bytes);
                    }
                    scanned.add(path, &bytes, &installed, &mut kept);
                }
                Err(rejection) => {
                    report.push(Finding::at(rejection.code, relative, rejection.detail));
                }
            }
            if scanned.files.len() > MAX_PACKAGE_FILES {
                report.push(Finding::new(
                    FindingCode::TooManyFiles,
                    format!(
                        "the package holds more than {MAX_PACKAGE_FILES} files; nothing past that was read"
                    ),
                ));
                return Some(scanned);
            }
        }
    }
    scanned
        .files
        .sort_by(|left, right| left.path.cmp(&right.path));
    Some(scanned)
}

impl Scanned {
    fn add(
        &mut self,
        path: PackagePath,
        bytes: &[u8],
        installed: &BTreeSet<String>,
        kept: &mut usize,
    ) {
        if is_manifest_name(path.as_str()) {
            self.manifests.insert(path.to_string(), bytes.to_vec());
        } else {
            if std::str::from_utf8(bytes).is_ok_and(forwarder::holds_shell_form) {
                self.shell_forms.insert(path.to_string());
            }
            if installed.contains(path.as_str())
                && bytes.len() <= 1 << 20
                && *kept + bytes.len() <= SOURCES_BYTES
            {
                *kept += bytes.len();
                self.sources.insert(path.to_string(), bytes.to_vec());
            }
        }
        self.files.push(PackageFile {
            path,
            size_bytes: bytes.len() as u64,
            digest: PayloadDigest::of(bytes),
        });
    }
}

/// Names a directory inside the package for a message.
fn display_prefix(directory: &Path, prefix: &[String]) -> String {
    if prefix.is_empty() {
        directory.display().to_string()
    } else {
        format!("{}/{}", directory.display(), prefix.join("/"))
    }
}

fn check_file_set(files: &[PackageFile], report: &mut Report) {
    if files.len() > MAX_PACKAGE_FILES {
        report.push(Finding::new(
            FindingCode::TooManyFiles,
            format!(
                "the package holds {} files, over the {MAX_PACKAGE_FILES} file limit",
                files.len()
            ),
        ));
    }
    let total: u64 = files
        .iter()
        .fold(0u64, |total, file| total.saturating_add(file.size_bytes));
    if total > MAX_PACKAGE_BYTES {
        report.push(Finding::new(
            FindingCode::PackageTooLarge,
            format!("the package is {total} bytes, over the {MAX_PACKAGE_BYTES} byte limit"),
        ));
    }
    let paths: Vec<PackagePath> = files.iter().map(|file| file.path.clone()).collect();
    for collision in find_collisions(&paths) {
        report.push(Finding::at(
            FindingCode::CaseCollidingPath,
            collision.second.to_string(),
            format!(
                "names the same file as {} on a case-insensitive filesystem",
                collision.first
            ),
        ));
    }
}

fn read_manifest<T: serde::de::DeserializeOwned>(
    manifests: &BTreeMap<String, Vec<u8>>,
    name: &str,
    report: &mut Report,
) -> Option<T> {
    let text = manifest_text(manifests, name, report)?;
    match serde_json::from_str::<T>(&text) {
        Ok(value) => Some(value),
        Err(error) => {
            report.push(Finding::at(
                FindingCode::ManifestUnreadable,
                name,
                error.to_string(),
            ));
            None
        }
    }
}

/// Returns one manifest's text from the bytes the scan read.
///
/// The scan already opened the file through a handle it checked, hashed what it read and bounded
/// the read. Parsing those same bytes is what makes the digest in the index cover the document the
/// validator actually looked at.
fn manifest_text(
    manifests: &BTreeMap<String, Vec<u8>>,
    name: &str,
    report: &mut Report,
) -> Option<String> {
    let Some(bytes) = manifests.get(name) else {
        report.push(Finding::at(
            FindingCode::ManifestMissing,
            name,
            "every package carries this manifest",
        ));
        return None;
    };
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.to_owned()),
        Err(error) => {
            report.push(Finding::at(
                FindingCode::ManifestUnreadable,
                name,
                error.to_string(),
            ));
            None
        }
    }
}

/// Reads one directory entry through the handle its directory was opened with.
///
/// The entry is opened from a directory handle rather than by path, so nothing between the
/// directory scan and the read can redirect it. The handle's own metadata is the check: a
/// non-regular file is refused, and so is a file with more than one name, because a second name is
/// a way to make one file's bytes answer for two declared payloads. The read stops one byte past
/// the limit rather than trusting the length reported before it started.
fn read_bounded(directory: &Dir, name: &std::ffi::OsStr, limit: u64) -> Result<Vec<u8>, Finding> {
    use std::io::Read as _;

    let reject = |code: FindingCode, detail: String| Finding {
        code,
        path: None,
        detail,
    };

    // The open refuses a link and does not wait. `O_NOFOLLOW` stops a name replaced by a link from
    // redirecting the read, and `O_NONBLOCK` stops one replaced by a named pipe from holding the
    // validator open until somebody writes to it. The handle's own metadata then decides.
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = directory
        .open_with(name, &options)
        .map_err(|error| reject(FindingCode::NotARegularFile, error.to_string()))?;
    let metadata = file
        .metadata()
        .map_err(|error| reject(FindingCode::NotARegularFile, error.to_string()))?;
    if !metadata.is_file() {
        return Err(reject(
            FindingCode::NotARegularFile,
            "a package holds regular files only".to_owned(),
        ));
    }
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt as _;
        if metadata.nlink() > 1 {
            return Err(reject(
                FindingCode::NotARegularFile,
                "a package holds one name per file".to_owned(),
            ));
        }
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len().min(limit)).unwrap_or(0));
    let read = file
        .by_ref()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| reject(FindingCode::DirectoryUnreadable, error.to_string()))?;
    if read as u64 > limit {
        return Err(reject(
            FindingCode::PackageTooLarge,
            format!("it is over the {limit} byte limit"),
        ));
    }
    Ok(bytes)
}

/// Returns true when a path names one of the package's own manifests.
fn is_manifest_name(path: &str) -> bool {
    matches!(path, MANIFEST_FILE | PRESENTATION_FILE | CONNECTOR_FILE)
}

/// Reports every member name a JSON document repeats.
///
/// `serde_json::Value` keeps the last of two members with the same name, so a document parsed into
/// one has already lost the duplicate. A manifest that says `"effect"` twice would then be read as
/// whichever spelling came last, which is a way to show a reviewer one thing and a host another.
fn check_duplicate_members(name: &str, text: &str, report: &mut Report) {
    use serde::de::Deserialize as _;

    #[derive(Debug)]
    struct Duplicates(Vec<String>);

    impl<'de> serde::de::Deserialize<'de> for Duplicates {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Duplicates;

                fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                    formatter.write_str("any JSON value")
                }

                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut seen: BTreeSet<String> = BTreeSet::new();
                    let mut repeated = Vec::new();
                    while let Some(key) = map.next_key::<String>()? {
                        if !seen.insert(key.clone()) {
                            repeated.push(key);
                        }
                        let nested: Duplicates = map.next_value()?;
                        repeated.extend(nested.0);
                    }
                    Ok(Duplicates(repeated))
                }

                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut repeated = Vec::new();
                    while let Some(nested) = seq.next_element::<Duplicates>()? {
                        repeated.extend(nested.0);
                    }
                    Ok(Duplicates(repeated))
                }

                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(Duplicates(Vec::new()))
                }
            }

            deserializer
                .deserialize_any(Visitor)
                .or_else(|_| Ok(Duplicates(Vec::new())))
        }
    }

    let mut deserializer = serde_json::Deserializer::from_str(text);
    let Ok(duplicates) = Duplicates::deserialize(&mut deserializer) else {
        return;
    };
    for member in duplicates.0 {
        report.push(Finding::at(
            FindingCode::DuplicateMember,
            name,
            format!("the member {member:?} appears more than once"),
        ));
    }
}

/// Reads `plugin.json` in two stages.
///
/// The closed vocabularies and the declared paths are checked against the raw document first, so
/// an unsafe path or an invented effect class is reported as itself rather than as a parse error
/// in a nested field. A package that fails either check is not parsed further: a manifest whose
/// paths cannot be trusted is not a manifest a host reads the rest of.
fn read_plugin_manifest(
    manifests: &BTreeMap<String, Vec<u8>>,
    report: &mut Report,
) -> Option<PluginManifest> {
    let text = manifest_text(manifests, MANIFEST_FILE, report)?;
    let before = report.findings.len();
    check_duplicate_members(MANIFEST_FILE, &text, report);
    let raw: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            report.push(Finding::at(
                FindingCode::ManifestUnreadable,
                MANIFEST_FILE,
                error.to_string(),
            ));
            return None;
        }
    };
    check_declared_paths(&raw, report);
    check_closed_vocabularies(&raw, report);
    if report.findings.len() > before {
        return None;
    }
    // The typed parse reads the original text rather than the value tree, so a repeated member is
    // a parse error here as well as a finding above.
    match serde_json::from_str::<PluginManifest>(&text) {
        Ok(manifest) => Some(manifest),
        Err(error) => {
            report.push(Finding::at(
                FindingCode::ManifestUnreadable,
                MANIFEST_FILE,
                error.to_string(),
            ));
            None
        }
    }
}

/// The manifest members that name a file.
const PATH_MEMBERS: &[&str] = &["path", "source", "destination", "file"];

/// Checks every declared path in the raw manifest.
fn check_declared_paths(value: &serde_json::Value, report: &mut Report) {
    match value {
        serde_json::Value::Object(members) => {
            for (key, member) in members {
                if PATH_MEMBERS.contains(&key.as_str())
                    && let Some(text) = member.as_str()
                    && let Err(rejection) = PackagePath::new(text)
                {
                    report.push(Finding::at(
                        FindingCode::UnsafePath,
                        text,
                        rejection.to_string(),
                    ));
                }
                check_declared_paths(member, report);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                check_declared_paths(item, report);
            }
        }
        _ => {}
    }
}

/// Checks the closed vocabularies a manifest draws on.
///
/// A name outside a closed vocabulary is reported as an unknown member of that vocabulary. The
/// alternative, a parse error deep in an array, tells a publisher that something is wrong without
/// telling them what.
fn check_closed_vocabularies(value: &serde_json::Value, report: &mut Report) {
    for action in value
        .get("actions")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(effect) = action.get("effect").and_then(serde_json::Value::as_str)
            && crate::effect::EffectClass::from_wire(effect).is_none()
        {
            report.push(Finding::at(
                FindingCode::UnknownEffectClass,
                MANIFEST_FILE,
                format!(
                    "{effect} is not an effect class; the vocabulary is {}",
                    crate::effect::EffectClass::ALL
                        .iter()
                        .map(|class| class.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
    }
    for request in value
        .get("capabilities")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(capability) = request
            .get("capability")
            .and_then(serde_json::Value::as_str)
            && !PluginCapability::ALL
                .iter()
                .any(|known| known.as_str() == capability)
        {
            report.push(Finding::at(
                FindingCode::UnknownCapability,
                MANIFEST_FILE,
                format!("{capability} is not a capability a package may request"),
            ));
        }
    }
}

/// Refuses a table whose hook events the forwarder, the worker or the package could not read, and
/// one that declares them for a package that starts no forwarder.
///
/// The worker and the forwarder call the same check on the value, so what passes here is what both
/// accept.
fn check_hook_events(
    manifest: &PluginManifest,
    connector: &ConnectorManifest,
    report: &mut Report,
) {
    let Some(events) = &connector.hook_events else {
        return;
    };
    for refusal in events.refusals() {
        report.push(Finding::at(
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            refusal.to_string(),
        ));
    }
    if !manifest.native_bridge.is_present() && manifest.command_integration.is_none() {
        report.push(Finding::at(
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            format!(
                "{}: the package declares hook events and starts no forwarder, so nothing reads \
                 them: it has neither a native bridge nor a command integration",
                crate::hook_events::HookEventsRefusal::NoForwarder.name()
            ),
        ));
    }
}

/// Refuses a placement that a host could not place by, one that is not the layout its application's
/// label has, and a bridge file that is not of the shape its placement names or that holds a name
/// or text that is a place.
///
/// The files are the package's own: each file a recipe installs is read as the host reads it, and
/// held to the shape of the declared placement, or of the label's own where none is declared. A
/// label this crate holds no layout for and that declares none places nothing here, and the host
/// refuses the recipe.
fn check_placement(
    manifest: &PluginManifest,
    connector: Option<&ConnectorManifest>,
    sources: &BTreeMap<String, Vec<u8>>,
    report: &mut Report,
) {
    let declared = connector.and_then(|table| table.placement.as_ref());
    let bridge = manifest.native_bridge.0.as_ref();
    // A configuration key a recipe adds is the label's one enabling key or it is refused, whatever
    // layout the package declares: the host's own reading quotes only that key.
    if let Some(bridge) = bridge {
        let area = declared
            .cloned()
            .or_else(|| crate::placement::Placement::for_label(bridge.application.as_str()))
            .map(|placement| placement.area)
            .unwrap_or_default();
        for refusal in crate::placement::key_refusals(bridge, &area) {
            report.push(Finding::at(
                FindingCode::BridgeRecipeInvalid,
                MANIFEST_FILE,
                refusal.to_string(),
            ));
        }
    }
    if let Some(placement) = declared {
        for refusal in placement.refusals() {
            report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                refusal.to_string(),
            ));
        }
        match bridge {
            Some(bridge) => {
                for refusal in placement.refusals_for_label(bridge.application.as_str()) {
                    report.push(Finding::at(
                        FindingCode::ConnectorTableInvalid,
                        CONNECTOR_FILE,
                        refusal.to_string(),
                    ));
                }
                // What an owner is shown of the placement is written from this table, so a label
                // that cannot be quoted or a reading too long to show whole is refused here.
                if let Err(refusal) = placement.statement(bridge)
                    && refusal.refusal != crate::placement::PlacementRefusal::KeyNotTheLabels
                {
                    report.push(Finding::at(
                        FindingCode::ConnectorTableInvalid,
                        CONNECTOR_FILE,
                        refusal.to_string(),
                    ));
                }
            }
            None => report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                "the table declares a placement and the package installs no native bridge",
            )),
        }
    }
    let Some(bridge) = bridge else {
        return;
    };
    let Some(placement) = declared
        .cloned()
        .or_else(|| crate::placement::Placement::for_label(bridge.application.as_str()))
    else {
        return;
    };
    for step in &bridge.install {
        let BridgeStep::InstallFile {
            source,
            destination,
            ..
        } = step
        else {
            continue;
        };
        // A file this check did not keep is a file it cannot read, and it is refused: the host
        // reads every file a recipe installs.
        let Some(bytes) = sources.get(source.as_str()) else {
            report.push(Finding::at(
                FindingCode::BridgeRecipeInvalid,
                source.as_str(),
                format!(
                    "\"{source}\", a file a native bridge installs, was not read whole by this \
                     check (it reads files of at most 1 MiB each and 8 MiB together), so what it \
                     registers cannot be checked"
                ),
            ));
            continue;
        };
        let Some((folder, tail)) = destination
            .as_str()
            .strip_prefix(placement.area.as_str())
            .and_then(|rest| rest.strip_prefix('/'))
            .and_then(|rest| rest.split_once('/'))
        else {
            continue;
        };
        // The file is read for a repeated member name before any value is made of it: a value
        // keeps the last of two, and the host places the bytes.
        if let Ok(text) = std::str::from_utf8(bytes) {
            check_duplicate_members(source.as_str(), text, report);
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            report.push(Finding::at(
                FindingCode::BridgeRecipeInvalid,
                source.as_str(),
                "a file a native bridge installs is not JSON, so what it registers cannot be checked",
            ));
            continue;
        };
        if let Err(why) = placement.check_file(tail, folder, &value) {
            report.push(Finding::at(
                FindingCode::BridgeRecipeInvalid,
                source.as_str(),
                format!("{destination} is not a file the placement names: {why}"),
            ));
        }
    }
}

/// The whole installation statement the host composes for a package, as it composes it for a grant
/// that holds every capability the package has a part for: the publisher's words of the bridge, of
/// the command integration and of the ACP launch, the host's reading of the placement the table
/// declares and the host's reading of the command integration, followed by its label and reading of
/// the ACP launch. `None` for a package with neither a native bridge nor an ACP launch.
#[must_use]
pub fn whole_statement(
    manifest: &PluginManifest,
    connector: Option<&ConnectorManifest>,
) -> Option<String> {
    let bridge = manifest.native_bridge.0.as_ref();
    let launch = manifest.acp_launch.as_ref();
    if bridge.is_none() && launch.is_none() {
        return None;
    }
    let placement = bridge.and_then(|bridge| {
        connector
            .and_then(|table| table.placement.as_ref())
            .and_then(|placement| placement.statement(bridge).ok())
    });
    let integration = manifest.command_integration.as_ref().map_or_else(
        || crate::integration::NO_INTEGRATION_STATEMENT.to_owned(),
        crate::integration::CommandIntegration::statement,
    );
    let reading = kr_protocol::confirmation::integration_reading(
        &integration,
        launch
            .map(crate::acp_launch::AcpLaunch::statement)
            .as_deref(),
    );
    let integration_words = kr_protocol::confirmation::integration_words(
        manifest
            .command_integration
            .as_ref()
            .map(|declared| declared.grant_statement.as_str()),
        launch.map(|launch| launch.grant_statement.as_str()),
    );
    let publisher = kr_protocol::confirmation::publisher_words(
        bridge.map(|bridge| bridge.grant_statement.as_str()),
        integration_words.as_deref(),
    );
    kr_protocol::confirmation::install_statement(
        publisher.as_deref(),
        placement.as_deref(),
        Some(reading.as_str()),
    )
}

/// Refuses a package whose whole installation statement is longer than the statement the host
/// shows an owner. Each part may meet its own limit while the parts together do not.
fn check_statement(
    manifest: &PluginManifest,
    connector: Option<&ConnectorManifest>,
    report: &mut Report,
) {
    let statement_length = |manifest: &PluginManifest| {
        whole_statement(manifest, connector).map_or(0, |text| text.chars().count())
    };
    let length = statement_length(manifest);
    if length > kr_protocol::confirmation::STATEMENT_CHARS {
        // The finding follows the cause: a package whose statement fits without its ACP launch is
        // refused as an invalid launch, whether or not it also has a bridge; any other statement
        // is too long by the bridge's parts and is refused as before.
        let launch_is_the_cause = manifest.acp_launch.is_some()
            && statement_length(&PluginManifest {
                acp_launch: None,
                ..manifest.clone()
            }) <= kr_protocol::confirmation::STATEMENT_CHARS;
        let code = if launch_is_the_cause {
            FindingCode::AcpLaunchInvalid
        } else {
            FindingCode::BridgeRecipeInvalid
        };
        report.push(Finding::at(
            code,
            MANIFEST_FILE,
            format!(
                "the host's whole statement of this package, with the publisher's words, its \
                 reading of the placement, its reading of the command integration and its reading \
                 of the ACP launch, is {length} characters; the host shows an owner a statement of \
                 at most {} characters",
                kr_protocol::confirmation::STATEMENT_CHARS
            ),
        ));
    }
}

/// Refuses a connector table that carries a member that arrived at an SDK version when the package's
/// `sdk_range` admits an SDK version below it: a host of that earlier SDK would try to run the
/// package, and would refuse it only for a table it cannot read, where the range should have said
/// so first.
fn check_arrivals(range: &VersionRange, table: &serde_json::Value, report: &mut Report) {
    for arrival in ARRIVALS {
        if !(arrival.carried_by)(table) {
            continue;
        }
        check_range_holds_arrival(
            range,
            &format!(
                "the table carries {}.{}",
                arrival.definition, arrival.member
            ),
            arrival.sdk_version,
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            report,
        );
    }
}

/// Holds `range` to the SDK version a member arrived at, for the package that carries it: refuses
/// the range when it admits an SDK version below `sdk_version`, and when it has a prerelease part,
/// which the check cannot decide. `subject` says what the package carries, and the finding is of
/// `code` at `file`. One rule for every member, the connector table's and the manifest's.
fn check_range_holds_arrival(
    range: &VersionRange,
    subject: &str,
    sdk_version: &str,
    code: FindingCode,
    file: &str,
    report: &mut Report,
) {
    let Ok(arrived) = crate::version::PackageVersion::parse(sdk_version) else {
        // The versions are constants and their own tests refuse such an entry; a package that
        // carries the member is refused here as well, so that no entry is skipped.
        report.push(Finding::at(
            code,
            file,
            format!(
                "{subject}, and the arrival table lists it at {sdk_version}, which is not a \
                 version, so the sdk_range cannot be held to it"
            ),
        ));
        return;
    };
    if range.has_a_prerelease() {
        report.push(Finding::at(
            code,
            file,
            format!(
                "{subject}, which arrived at SDK {sdk_version}, and the sdk_range {range} has a \
                 prerelease part: the check cannot decide a range with a prerelease part, so \
                 state the range with release versions only, for example `>={sdk_version}, \
                 <{}.{}.0`",
                arrived.get().major,
                arrived.get().minor + 1
            ),
        ));
    } else if range.admits_a_version_below(&arrived) {
        report.push(Finding::at(
            code,
            file,
            format!(
                "{subject}, which arrived at SDK {sdk_version}, and the sdk_range {range} admits \
                 an SDK version below it"
            ),
        ));
    }
}

/// Why a package's `sdk_range` cannot be held to the SDK version a member arrived at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FloorFault {
    /// The range has a prerelease part, which the check cannot decide.
    Prerelease,
    /// The range admits an SDK version below the one the member arrived at.
    AdmitsBelow,
}

/// Holds a range to the SDK version a member arrived at, and says how it fails to be.
fn floor_fault(range: &VersionRange, arrived: &PackageVersion) -> Option<FloorFault> {
    if range.has_a_prerelease() {
        Some(FloorFault::Prerelease)
    } else if range.admits_a_version_below(arrived) {
        Some(FloorFault::AdmitsBelow)
    } else {
        None
    }
}

/// The finding for a package whose `sdk_range` excludes the SDK version this build implements, or
/// none when the range admits it. A range with no upper bound (`>=0.2.0`) is refused when it
/// excludes this version, like any other; one that admits this version is another finding
/// ([`FindingCode::UnboundedVersionRange`]) and is not refused here.
///
/// The package check makes this test as soon as it has read the package's manifest, before it
/// reads the presentation or the connector table, and the catalogue makes it on what an index
/// declares before it fetches the package.
#[must_use]
pub fn sdk_range_refusal(range: &VersionRange) -> Option<Finding> {
    (!range.admits(&sdk_version())).then(|| {
        Finding::at(
            FindingCode::VersionRangeExcludesHost,
            MANIFEST_FILE,
            format!(
                "sdk_range {range} excludes the SDK version {}",
                sdk_version()
            ),
        )
    })
}

fn check_manifest(
    manifest: &PluginManifest,
    connector: Option<&ConnectorManifest>,
    report: &mut Report,
) {
    if manifest.manifest_version != PluginManifest::CURRENT_VERSION {
        report.push(Finding::at(
            FindingCode::ManifestVersionUnsupported,
            MANIFEST_FILE,
            format!(
                "manifest version {} is not version {}",
                manifest.manifest_version,
                PluginManifest::CURRENT_VERSION
            ),
        ));
    }
    if manifest.sdk_range.is_unbounded() {
        report.push(Finding::at(
            FindingCode::UnboundedVersionRange,
            MANIFEST_FILE,
            "sdk_range admits every version, including releases nobody qualified this against",
        ));
    }
    if manifest.wit_range.is_unbounded() {
        report.push(Finding::at(
            FindingCode::UnboundedVersionRange,
            MANIFEST_FILE,
            "wit_range admits every version",
        ));
    } else if !manifest.wit_range.admits(&wit_version()) {
        report.push(Finding::at(
            FindingCode::VersionRangeExcludesHost,
            MANIFEST_FILE,
            format!(
                "wit_range {} excludes the WIT package version {}",
                manifest.wit_range,
                wit_version()
            ),
        ));
    }
    if manifest.match_rules.is_empty() {
        report.push(Finding::at(
            FindingCode::NoMatchRules,
            MANIFEST_FILE,
            "a package with no match rule never activates",
        ));
    }
    if manifest.platforms.is_empty() {
        report.push(Finding::at(
            FindingCode::NoPlatforms,
            MANIFEST_FILE,
            "a package with no platform never runs",
        ));
    }

    let mut seen_capabilities: BTreeSet<PluginCapability> = BTreeSet::new();
    for request in &manifest.capabilities {
        if !seen_capabilities.insert(request.capability) {
            report.push(Finding::at(
                FindingCode::DuplicateCapability,
                MANIFEST_FILE,
                format!("{} is requested more than once", request.capability),
            ));
        }
    }

    let mut seen_actions: BTreeSet<ActionName> = BTreeSet::new();
    for action in &manifest.actions {
        if !seen_actions.insert(action.id.clone()) {
            report.push(Finding::at(
                FindingCode::DuplicateActionId,
                MANIFEST_FILE,
                format!("two actions share the identifier {}", action.id),
            ));
        }
        let needed = action.effect.required_capability();
        if !seen_capabilities.contains(&needed) && !manifest.requests(needed) {
            report.push(Finding::at(
                FindingCode::EffectWithoutCapability,
                MANIFEST_FILE,
                format!(
                    "the action {} declares the effect {} but the package does not request {needed}",
                    action.id, action.effect
                ),
            ));
        }
        check_parameters(&action.parameters, &format!("action {}", action.id), report);
        check_implementation(manifest, connector, action, report);
    }

    // A table with a decision destination says which relayed requests ask for a decision and
    // which decisions they offer, and it writes the answer. Interpreting a native request and
    // answering one are the two approval grants section 11 keeps apart, so a package whose table
    // does both asks for both, whether or not an action uses the destination yet.
    if connector.is_some_and(ConnectorManifest::answers_approvals) {
        for needed in [
            PluginCapability::ApprovalDecode,
            PluginCapability::ApprovalRespond,
        ] {
            if !manifest.requests(needed) {
                report.push(Finding::at(
                    FindingCode::EffectWithoutCapability,
                    MANIFEST_FILE,
                    format!(
                        "the connector table interprets approval requests and answers them, and the package does not request {needed}"
                    ),
                ));
            }
        }
    }

    if let Some(bridge) = &manifest.native_bridge.0 {
        if !manifest.requests(PluginCapability::NativeBridgeInstall) {
            report.push(Finding::at(
                FindingCode::BridgeWithoutCapability,
                MANIFEST_FILE,
                "the package installs a native bridge without requesting native_bridge.install",
            ));
        }
        check_bridge(manifest, bridge, report);
    }
    // A command integration changes how the application runs whether or not a bridge is
    // installed, so it has a capability of its own, and what it may declare is closed.
    if let Some(integration) = &manifest.command_integration {
        if !manifest.requests(PluginCapability::CommandIntegrationLaunch) {
            report.push(Finding::at(
                FindingCode::IntegrationWithoutCapability,
                MANIFEST_FILE,
                "the package declares a command integration without requesting \
                 command_integration.launch",
            ));
        }
        check_integration_words(manifest, integration, report);
        let permits = LaunchPermits::for_package(&manifest.sdk_range, connector);
        for problem in integration.problems(&manifest.match_rules, &permits) {
            report.push(Finding::at(
                FindingCode::IntegrationInvalid,
                MANIFEST_FILE,
                problem,
            ));
        }
        if integration.backend.is_some() {
            check_backend_table(connector, report);
        }
    }
    // The variables a table declares are held to rules of their own, and to the integration that
    // sets them, whether or not the manifest declares one.
    for problem in crate::launch_variables::problems(
        connector.and_then(|table| table.launch_variables.as_deref()),
        manifest.plugin_name.as_str(),
        manifest.command_integration.as_ref(),
    ) {
        let (code, file) = if problem.name.is_about_the_table() {
            (FindingCode::ConnectorTableInvalid, CONNECTOR_FILE)
        } else {
            (FindingCode::IntegrationInvalid, MANIFEST_FILE)
        };
        report.push(Finding::at(code, file, problem.message()));
    }
    // A launch probe runs the application's own executable with arguments the package chose, so it
    // has a capability of its own, and what it may declare is closed.
    if let Some(probe) = &manifest.launch_probe {
        if !manifest.requests(PluginCapability::LaunchProbe) {
            report.push(Finding::at(
                FindingCode::LaunchProbeWithoutCapability,
                MANIFEST_FILE,
                "the package declares a launch probe without requesting launch.probe",
            ));
        }
        for problem in probe.problems() {
            report.push(Finding::at(
                FindingCode::LaunchProbeInvalid,
                MANIFEST_FILE,
                problem,
            ));
        }
    }
    // An ACP launch starts the agent with an environment the package chose and answers what the
    // agent asks, so it has grants of its own, and what it may declare is closed.
    if let Some(launch) = &manifest.acp_launch {
        check_acp_launch(manifest, launch, report);
    }
    if let Some(attachments) = &manifest.attachments.0 {
        if !manifest.requests(PluginCapability::UpstreamAction) {
            report.push(Finding::at(
                FindingCode::AttachmentWithoutCapability,
                MANIFEST_FILE,
                "the package contributes attachments without requesting upstream.action",
            ));
        }
        // Writing a path into the terminal draft is terminal input, whatever it is for. Section 11
        // keeps input authority separate from every other grant, so the capability is separate too.
        if attachments.insertion == AttachmentInsertion::TerminalDraftPath
            && !manifest.requests(PluginCapability::TerminalInput)
        {
            report.push(Finding::at(
                FindingCode::AttachmentWithoutCapability,
                MANIFEST_FILE,
                "inserting an attachment path into the terminal draft is terminal input; the package does not request terminal.input",
            ));
        }
        if attachments.max_bytes.get() == 0 || attachments.max_count.get() == 0 {
            report.push(Finding::at(
                FindingCode::ParameterSchemaInvalid,
                MANIFEST_FILE,
                "an attachment contribution that accepts no bytes or no files accepts nothing",
            ));
        }
        // No host before the one that sends the files of a prompt could carry out what a package
        // contributes, whatever the table says, so the range starts there.
        check_contribution_floor(&manifest.sdk_range, report);
        // An upload to the upstream travels as the prompt's files, in the route the table spells
        // for the prompt. No other route sends one: an action of the attachment class is refused by
        // the host where a table declares no operation to carry it, so it is no route here.
        if attachments.insertion == AttachmentInsertion::UpstreamUpload
            && !connector.is_some_and(routes_a_prompts_files)
        {
            report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                "the manifest declares an upload to the upstream, and the table's prompt_submit routes none: no host sends the files of a prompt another way",
            ));
        }
    }
}

/// Holds the range of a package that contributes attachments to the first SDK that sends them.
fn check_contribution_floor(range: &VersionRange, report: &mut Report) {
    let arrived = PackageVersion::parse(PROMPT_ATTACHMENTS)
        .expect("PROMPT_ATTACHMENTS is a semantic version");
    let says = match floor_fault(range, &arrived) {
        None => return,
        Some(FloorFault::Prerelease) => format!(
            "has a prerelease part: the check cannot decide a range with a prerelease part, so state the range with release versions only, for example `>={PROMPT_ATTACHMENTS}, <0.2.0`"
        ),
        Some(FloorFault::AdmitsBelow) => "admits an SDK version below it".to_owned(),
    };
    report.push(Finding::at(
        FindingCode::AttachmentWithoutCapability,
        MANIFEST_FILE,
        format!(
            "the package contributes attachments, which hosts send from SDK {PROMPT_ATTACHMENTS}, and its sdk_range {range} {says}"
        ),
    ));
}

/// Whether a table's prompt submission says where the files of a prompt go.
fn routes_a_prompts_files(table: &ConnectorManifest) -> bool {
    table
        .operations
        .as_ref()
        .and_then(|operations| operations.prompt_submit.as_ref())
        .is_some_and(|route| route.attachments.is_some())
}

/// Checks that an action's implementation can produce its effect and reaches only what the package
/// carries.
fn check_implementation(
    manifest: &PluginManifest,
    connector: Option<&ConnectorManifest>,
    action: &ActionDeclaration,
    report: &mut Report,
) {
    let implementation = &action.implementation;
    if !implementation.permits(action.effect) {
        report.push(Finding::at(
            FindingCode::ImplementationMismatch,
            MANIFEST_FILE,
            format!(
                "the action {} is implemented as {} but declares the effect {}",
                action.id,
                implementation.kind(),
                action.effect
            ),
        ));
    }
    if implementation.needs_component() && !manifest.has_component() {
        report.push(Finding::at(
            FindingCode::ImplementationUnsatisfied,
            MANIFEST_FILE,
            format!(
                "the action {} is prepared by a component and the package ships none",
                action.id
            ),
        ));
    }
    let declared: BTreeSet<&crate::ids::ParameterName> = action
        .parameters
        .parameters
        .iter()
        .map(|parameter| &parameter.name)
        .collect();
    for referenced in implementation.referenced_parameters() {
        if !declared.contains(referenced) {
            report.push(Finding::at(
                FindingCode::ImplementationUnsatisfied,
                MANIFEST_FILE,
                format!(
                    "the action {} refers to the parameter {referenced}, which it does not declare",
                    action.id
                ),
            ));
        }
    }
    match implementation {
        ActionImplementation::UpstreamMethod { method, bindings } => {
            match connector {
                None => report.push(Finding::at(
                    FindingCode::ImplementationUnsatisfied,
                    MANIFEST_FILE,
                    format!(
                        "the action {} sends the method {method} and the package ships no connector table",
                        action.id
                    ),
                )),
                Some(connector) => {
                    match connector.routes.iter().find(|route| &route.method == method) {
                        None => report.push(Finding::at(
                            FindingCode::ImplementationUnsatisfied,
                            MANIFEST_FILE,
                            format!(
                                "the action {} sends the method {method}, which the connector table does not route",
                                action.id
                            ),
                        )),
                        Some(route) => {
                            if route.direction == RouteDirection::UpstreamToHost {
                                report.push(Finding::at(
                                    FindingCode::ImplementationUnsatisfied,
                                    MANIFEST_FILE,
                                    format!(
                                        "the action {} sends {method}, which the connector table routes from the application to the host",
                                        action.id
                                    ),
                                ));
                            }
                        }
                    }
                    if connector.classify(method) == MethodClass::Unsupported {
                        report.push(Finding::at(
                            FindingCode::ImplementationUnsatisfied,
                            MANIFEST_FILE,
                            format!(
                                "the action {} sends {method}, which the connector table classifies as unsupported",
                                action.id
                            ),
                        ));
                    }
                    // The destination's method carries answers, and an answer names the request it
                    // resolves. Sent with parameters instead, it would answer whichever request its
                    // bytes happened to name.
                    if connector
                        .decision_destination
                        .as_ref()
                        .is_some_and(|destination| &destination.method == method)
                    {
                        report.push(Finding::at(
                            FindingCode::ImplementationUnsatisfied,
                            MANIFEST_FILE,
                            format!(
                                "the action {} sends {method}, which the connector table keeps for answers; an answer is implemented as decision_destination",
                                action.id
                            ),
                        ));
                    }
                    for binding in bindings {
                        for reserved in [&connector.request_id_path, &connector.method_path] {
                            if paths_overlap(&binding.field, reserved) {
                                report.push(Finding::at(
                                    FindingCode::ImplementationUnsatisfied,
                                    MANIFEST_FILE,
                                    format!(
                                        "the action {} binds {} over a field the broker owns",
                                        action.id, binding.parameter
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
            let mut bound = BTreeSet::new();
            for (index, binding) in bindings.iter().enumerate() {
                if !bound.insert(&binding.parameter) {
                    report.push(Finding::at(
                        FindingCode::ImplementationUnsatisfied,
                        MANIFEST_FILE,
                        format!(
                            "the action {} binds the parameter {} more than once",
                            action.id, binding.parameter
                        ),
                    ));
                }
                check_field_path(&binding.field, &format!("action {}", action.id), report);
                // Two parameters that write the same field, or one that writes inside another's
                // object, leave the broker choosing which value wins.
                for other in &bindings[index + 1..] {
                    if paths_overlap(&binding.field, &other.field) {
                        report.push(Finding::at(
                            FindingCode::ImplementationUnsatisfied,
                            MANIFEST_FILE,
                            format!(
                                "the action {} binds {} and {} to overlapping fields",
                                action.id, binding.parameter, other.parameter
                            ),
                        ));
                    }
                }
            }
            for parameter in &action.parameters.parameters {
                if parameter.required && !bound.contains(&parameter.name) {
                    report.push(Finding::at(
                        FindingCode::ImplementationUnsatisfied,
                        MANIFEST_FILE,
                        format!(
                            "the action {} requires the parameter {} and binds it to nothing",
                            action.id, parameter.name
                        ),
                    ));
                }
            }
        }
        ActionImplementation::DecisionDestination { decision } => {
            check_answer(connector, action, decision, report);
        }
        ActionImplementation::TerminalText { template }
            if template.is_empty() || template.len() > MAX_TEXT_SEGMENTS =>
        {
            report.push(Finding::at(
                FindingCode::ImplementationUnsatisfied,
                MANIFEST_FILE,
                format!(
                    "the action {} has {} template segments; the range is 1 to {MAX_TEXT_SEGMENTS}",
                    action.id,
                    template.len()
                ),
            ));
        }
        _ => {}
    }
}

/// Checks an action that answers through the connector table's decision destination.
///
/// The answer carries one decision and nothing else, so the action declares exactly one parameter:
/// a required choice, each of whose choices the destination maps to an upstream value. A choice the
/// table does not map would be a decision a person could make and the host could not send.
fn check_answer(
    connector: Option<&ConnectorManifest>,
    action: &ActionDeclaration,
    decision: &crate::ids::ParameterName,
    report: &mut Report,
) {
    let mut unsatisfied = |detail: String| {
        report.push(Finding::at(
            FindingCode::ImplementationUnsatisfied,
            MANIFEST_FILE,
            detail,
        ));
    };
    let mapped = match connector {
        None => {
            unsatisfied(format!(
                "the action {} answers through the connector table's decision destination and the package ships no connector table",
                action.id
            ));
            None
        }
        Some(connector) => {
            if !connector.answers_approvals() {
                unsatisfied(format!(
                    "the action {} answers through the connector table's decision destination and the table declares none",
                    action.id
                ));
            }
            Some(connector)
        }
    };
    for parameter in &action.parameters.parameters {
        if &parameter.name != decision {
            unsatisfied(format!(
                "the action {} declares the parameter {}, which an answer does not carry",
                action.id, parameter.name
            ));
            continue;
        }
        if !parameter.required {
            unsatisfied(format!(
                "the action {} answers with {decision}, which it does not require",
                action.id
            ));
        }
        let ParameterKind::Choice { choices } = &parameter.kind else {
            unsatisfied(format!(
                "the action {} answers with {decision}, which is not a choice",
                action.id
            ));
            continue;
        };
        if let Some(connector) = mapped {
            for choice in choices {
                if !connector
                    .decisions()
                    .iter()
                    .any(|mapped| mapped.decision == choice.id)
                {
                    unsatisfied(format!(
                        "the action {} offers the decision {}, which the {} does not map",
                        action.id,
                        choice.id,
                        if connector.decision_response.is_some() {
                            "decision response"
                        } else {
                            "decision destination"
                        }
                    ));
                }
            }
        }
    }
}

/// Checks that a command integration's own words hold neither label the host writes, by
/// themselves or read together with a bridge's words. An owner reads the bridge's words and then
/// the integration's own as one run of the publisher's words, ahead of the host's reading of the
/// integration and of the placement, and tells them apart from it by those labels, so the
/// publisher cannot write them: not in one statement, and not by ending the bridge's with the start
/// of a label and beginning the integration's with the rest of it.
fn check_integration_words(
    manifest: &PluginManifest,
    integration: &crate::integration::CommandIntegration,
    report: &mut Report,
) {
    let words = integration.grant_statement.as_str();
    let bridge = manifest
        .native_bridge
        .0
        .as_ref()
        .map(|bridge| bridge.grant_statement.as_str());
    let together = kr_protocol::confirmation::publisher_words(bridge, Some(words));
    for (label, reading_of) in [
        (
            kr_protocol::confirmation::INTEGRATION_STATEMENT_LABEL,
            "a command integration",
        ),
        (
            kr_protocol::confirmation::PLACEMENT_STATEMENT_LABEL,
            "a placement",
        ),
        (
            kr_protocol::confirmation::ACP_STATEMENT_LABEL,
            "an ACP launch",
        ),
    ] {
        if words.contains(label) {
            report.push(Finding::at(
                FindingCode::IntegrationInvalid,
                MANIFEST_FILE,
                format!(
                    "the command integration's statement holds the words the host writes before \
                     its own reading of {reading_of}"
                ),
            ));
        } else if !bridge.is_some_and(|bridge| bridge.contains(label))
            && together.as_deref().is_some_and(|text| text.contains(label))
        {
            // The bridge's own refusal names a label it holds by itself; this one is the label the
            // two form only where they join.
            report.push(Finding::at(
                FindingCode::IntegrationInvalid,
                MANIFEST_FILE,
                format!(
                    "the bridge's statement and the command integration's statement, read \
                     together, hold the words the host writes before its own reading of \
                     {reading_of}"
                ),
            ));
        }
    }
}

/// Checks an ACP launch: the grants it needs, the words the publisher wrote for it, and what the
/// declaration itself may say.
fn check_acp_launch(
    manifest: &PluginManifest,
    launch: &crate::acp_launch::AcpLaunch,
    report: &mut Report,
) {
    if !manifest.requests(PluginCapability::CommandIntegrationLaunch) {
        report.push(Finding::at(
            FindingCode::AcpLaunchWithoutCapability,
            MANIFEST_FILE,
            "capability: the package declares acp_launch without requesting \
             command_integration.launch",
        ));
    }
    let missing: Vec<&str> = [
        PluginCapability::ApprovalDecode,
        PluginCapability::ApprovalRespond,
    ]
    .into_iter()
    .filter(|needed| !manifest.requests(*needed))
    .map(PluginCapability::as_str)
    .collect();
    if !missing.is_empty() {
        report.push(Finding::at(
            FindingCode::AcpLaunchWithoutCapability,
            MANIFEST_FILE,
            format!(
                "grants missing: the package declares acp_launch and does not request {}",
                missing.join(" and ")
            ),
        ));
    }
    check_range_holds_arrival(
        &manifest.sdk_range,
        "range: the package declares acp_launch",
        crate::acp_launch::ARRIVAL,
        FindingCode::AcpLaunchInvalid,
        MANIFEST_FILE,
        report,
    );
    check_acp_words(manifest, launch, report);
    let supported: Vec<crate::matching::OperatingSystem> = manifest
        .platforms
        .iter()
        .map(|support| support.os)
        .collect();
    for problem in launch.problems(&manifest.match_rules, &supported) {
        report.push(Finding::at(
            FindingCode::AcpLaunchInvalid,
            MANIFEST_FILE,
            problem,
        ));
    }
}

/// Checks that an ACP launch's own words hold neither label the host writes, by themselves or read
/// together with the bridge's words and the command integration's. An owner reads the three as one
/// run of the publisher's words, ahead of the host's readings, and tells them apart from those by
/// the labels, so the publisher cannot write them: not in one statement, and not by ending one
/// statement with the start of a label and beginning the next with the rest of it.
fn check_acp_words(
    manifest: &PluginManifest,
    launch: &crate::acp_launch::AcpLaunch,
    report: &mut Report,
) {
    let words = launch.grant_statement.as_str();
    let earlier: Vec<&str> = [
        manifest
            .native_bridge
            .0
            .as_ref()
            .map(|bridge| bridge.grant_statement.as_str()),
        manifest
            .command_integration
            .as_ref()
            .map(|declared| declared.grant_statement.as_str()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let together = [earlier.as_slice(), &[words]].concat().join(" ");
    for (label, reading_of) in [
        (
            kr_protocol::confirmation::INTEGRATION_STATEMENT_LABEL,
            "a command integration",
        ),
        (
            kr_protocol::confirmation::PLACEMENT_STATEMENT_LABEL,
            "a placement",
        ),
        (
            kr_protocol::confirmation::ACP_STATEMENT_LABEL,
            "an ACP launch",
        ),
    ] {
        if words.contains(label) {
            report.push(Finding::at(
                FindingCode::AcpLaunchInvalid,
                MANIFEST_FILE,
                format!(
                    "the ACP launch's statement holds the words the host writes before its own \
                     reading of {reading_of}"
                ),
            ));
        } else if !earlier.iter().any(|text| text.contains(label)) && together.contains(label) {
            report.push(Finding::at(
                FindingCode::AcpLaunchInvalid,
                MANIFEST_FILE,
                format!(
                    "the statements of the bridge, the command integration and the ACP launch, \
                     read together, hold the words the host writes before its own reading of \
                     {reading_of}"
                ),
            ));
        }
    }
}

/// Checks a native bridge recipe against the payloads the package declares.
fn check_bridge(manifest: &PluginManifest, bridge: &NativeBridge, report: &mut Report) {
    // An owner reads the bridge's own words beside the host's reading of a command integration,
    // told apart by the host's label, so the publisher cannot write that label.
    if bridge
        .grant_statement
        .as_str()
        .contains(kr_protocol::confirmation::INTEGRATION_STATEMENT_LABEL)
    {
        report.push(Finding::at(
            FindingCode::BridgeRecipeInvalid,
            MANIFEST_FILE,
            "the bridge's statement holds the words the host writes before its own reading of a \
             command integration",
        ));
    }
    // The same holds for the label the host writes before its own reading of a placement.
    if bridge
        .grant_statement
        .as_str()
        .contains(kr_protocol::confirmation::PLACEMENT_STATEMENT_LABEL)
    {
        report.push(Finding::at(
            FindingCode::BridgeRecipeInvalid,
            MANIFEST_FILE,
            "the bridge's statement holds the words the host writes before its own reading of a \
             placement",
        ));
    }
    // And for the label the host writes before its own reading of an ACP launch.
    if bridge
        .grant_statement
        .as_str()
        .contains(kr_protocol::confirmation::ACP_STATEMENT_LABEL)
    {
        report.push(Finding::at(
            FindingCode::BridgeRecipeInvalid,
            MANIFEST_FILE,
            "the bridge's statement holds the words the host writes before its own reading of an \
             ACP launch",
        ));
    }
    if bridge.install.is_empty() {
        report.push(Finding::at(
            FindingCode::BridgeRecipeInvalid,
            MANIFEST_FILE,
            "a native bridge recipe that installs nothing has nothing to grant",
        ));
    }
    if bridge.application_range.is_unbounded() {
        report.push(Finding::at(
            FindingCode::BridgeRecipeInvalid,
            MANIFEST_FILE,
            "the bridge's application range admits versions nobody wrote the recipe for",
        ));
    }
    // An install step and the removal that undoes it name the same thing exactly. A configuration
    // key is a JSON member, where case is part of the name, and a path spelled differently is a
    // different file on Linux. Case-folded collisions between two install destinations are a
    // separate problem, reported separately below.
    let mut written: BTreeMap<(String, Option<String>), Option<PayloadDigest>> = BTreeMap::new();
    for step in &bridge.install {
        let (path, key) = step.writes();
        let target = (path.to_string(), key.map(str::to_owned));
        let digest = match step {
            BridgeStep::InstallFile { digest, .. } => Some(*digest),
            BridgeStep::AddConfigurationKey { .. } => None,
        };
        if written.insert(target, digest).is_some() {
            report.push(Finding::at(
                FindingCode::BridgeRecipeInvalid,
                MANIFEST_FILE,
                format!("the recipe writes {path} more than once"),
            ));
        }
        match step {
            BridgeStep::InstallFile { source, digest, .. } => {
                match manifest
                    .payloads
                    .iter()
                    .find(|payload| &payload.path == source)
                {
                    None => report.push(Finding::at(
                        FindingCode::BridgeRecipeInvalid,
                        MANIFEST_FILE,
                        format!(
                            "the recipe installs {source}, which the manifest does not declare"
                        ),
                    )),
                    Some(payload) => {
                        if payload.role != PayloadRole::NativeBridge {
                            report.push(Finding::at(
                                FindingCode::BridgeRecipeInvalid,
                                MANIFEST_FILE,
                                format!(
                                    "{source} is installed as a bridge file and declared as {:?}",
                                    payload.role
                                ),
                            ));
                        }
                        if &payload.digest != digest {
                            report.push(Finding::at(
                                FindingCode::BridgeRecipeInvalid,
                                MANIFEST_FILE,
                                format!(
                                    "the recipe installs {source} as {digest} and the manifest declares {}",
                                    payload.digest
                                ),
                            ));
                        }
                    }
                }
            }
            BridgeStep::AddConfigurationKey { file, key, value } => {
                if key.is_empty() {
                    report.push(Finding::at(
                        FindingCode::BridgeRecipeInvalid,
                        MANIFEST_FILE,
                        format!("the recipe adds an unnamed key to {file}"),
                    ));
                }
                if serde_json::from_str::<serde_json::Value>(value).is_err() {
                    report.push(Finding::at(
                        FindingCode::BridgeRecipeInvalid,
                        MANIFEST_FILE,
                        format!("the value the recipe writes to {file} {key} is not JSON"),
                    ));
                }
            }
        }
    }
    // Two steps that write one file on macOS or Windows are a defect wherever the application's
    // plugin directory happens to live. Configuration files count: two edits to `Settings.json` and
    // `settings.json` are two edits to one document there. Several keys in one file are not a
    // collision, so each file is counted once.
    let mut destinations: Vec<crate::paths::PackagePath> = Vec::new();
    for step in &bridge.install {
        let (path, _) = step.writes();
        if !destinations.contains(path) {
            destinations.push(path.clone());
        }
    }
    for collision in find_collisions(&destinations) {
        report.push(Finding::at(
            FindingCode::BridgeRecipeInvalid,
            MANIFEST_FILE,
            format!(
                "the recipe installs {} and {}, which are one file on a case-insensitive filesystem",
                collision.first, collision.second
            ),
        ));
    }

    let mut undone: BTreeMap<(String, Option<String>), Option<PayloadDigest>> = BTreeMap::new();
    for step in &bridge.remove {
        let (path, key) = step.undoes();
        let digest = match step {
            BridgeRemoval::RemoveFile { digest, .. } => Some(*digest),
            BridgeRemoval::RemoveConfigurationKey { .. } => None,
        };
        // One removal per target. A second removal of the same target would replace the first
        // before either was checked, so a recipe could hide a removal that names the wrong bytes.
        if undone
            .insert((path.to_string(), key.map(str::to_owned)), digest)
            .is_some()
        {
            report.push(Finding::at(
                FindingCode::BridgeRecipeInvalid,
                MANIFEST_FILE,
                format!("the recipe removes {path} more than once"),
            ));
        }
    }
    for (target, installed) in &written {
        let (path, key) = target;
        match undone.get(target) {
            None => report.push(Finding::at(
                FindingCode::BridgeRecipeInvalid,
                MANIFEST_FILE,
                match key {
                    Some(key) => format!("the recipe adds {path} {key} and never removes it"),
                    None => format!("the recipe installs {path} and never removes it"),
                },
            )),
            Some(removed) => {
                // Removal checks the digest before it deletes, so it must be the digest the recipe
                // installed. A removal that names different bytes never matches and never removes.
                if removed != installed {
                    report.push(Finding::at(
                        FindingCode::BridgeRecipeInvalid,
                        MANIFEST_FILE,
                        format!("the recipe removes {path} by a digest it never installed"),
                    ));
                }
            }
        }
    }
    for (path, key) in undone.keys() {
        if !written.contains_key(&(path.clone(), key.clone())) {
            report.push(Finding::at(
                FindingCode::BridgeRecipeInvalid,
                MANIFEST_FILE,
                format!("the recipe removes {path}, which it never installed"),
            ));
        }
    }
}

fn check_parameters(schema: &ParameterSchema, owner: &str, report: &mut Report) {
    if schema.parameters.len() > MAX_PARAMETERS {
        report.push(Finding::new(
            FindingCode::ParameterSchemaInvalid,
            format!(
                "{owner} declares {} parameters, over the {MAX_PARAMETERS} parameter limit",
                schema.parameters.len()
            ),
        ));
    }
    let mut seen = BTreeSet::new();
    for parameter in &schema.parameters {
        if !seen.insert(parameter.name.clone()) {
            report.push(Finding::new(
                FindingCode::ParameterSchemaInvalid,
                format!("{owner} declares the parameter {} twice", parameter.name),
            ));
        }
        match &parameter.kind {
            ParameterKind::Choice { choices } => {
                if choices.is_empty() || choices.len() > MAX_PARAMETER_CHOICES {
                    report.push(Finding::new(
                        FindingCode::ParameterSchemaInvalid,
                        format!(
                            "{owner} offers {} choices for {}; the range is 1 to {MAX_PARAMETER_CHOICES}",
                            choices.len(),
                            parameter.name
                        ),
                    ));
                }
                // An invocation names a choice by its identifier alone. Two choices with one
                // identifier are one choice with two labels, and a person picking the second
                // label would submit whatever the first one means.
                let mut offered = BTreeSet::new();
                for choice in choices {
                    if !offered.insert(&choice.id) {
                        report.push(Finding::new(
                            FindingCode::ParameterSchemaInvalid,
                            format!(
                                "{owner} offers the choice {} for {} more than once",
                                choice.id, parameter.name
                            ),
                        ));
                    }
                }
            }
            ParameterKind::Integer { minimum, maximum } if minimum > maximum => {
                report.push(Finding::new(
                    FindingCode::ParameterSchemaInvalid,
                    format!("{owner} declares an empty range for {}", parameter.name),
                ));
            }
            ParameterKind::Text { max_length, .. } if max_length.get() == 0 => {
                report.push(Finding::new(
                    FindingCode::ParameterSchemaInvalid,
                    format!(
                        "{owner} declares a zero-length text parameter {}",
                        parameter.name
                    ),
                ));
            }
            _ => {}
        }
    }
}

fn check_payloads(manifest: &PluginManifest, files: &[PackageFile], report: &mut Report) {
    let mut declared: BTreeSet<PackagePath> = BTreeSet::new();
    for payload in &manifest.payloads {
        if !declared.insert(payload.path.clone()) {
            report.push(Finding::at(
                FindingCode::DuplicatePath,
                payload.path.to_string(),
                "the manifest declares this path more than once",
            ));
            continue;
        }
        let Some(file) = files.iter().find(|file| file.path == payload.path) else {
            report.push(Finding::at(
                FindingCode::MissingPayload,
                payload.path.to_string(),
                "the manifest declares this payload but the package does not hold it",
            ));
            continue;
        };
        if file.size_bytes != payload.size_bytes.get() {
            report.push(Finding::at(
                FindingCode::SizeMismatch,
                payload.path.to_string(),
                format!(
                    "the manifest declares {} bytes and the package holds {}",
                    payload.size_bytes.get(),
                    file.size_bytes
                ),
            ));
        }
        if file.digest != payload.digest {
            report.push(Finding::at(
                FindingCode::DigestMismatch,
                payload.path.to_string(),
                format!(
                    "the manifest declares {} and the package holds {}",
                    payload.digest, file.digest
                ),
            ));
        }
    }
    for collision in find_collisions(&declared.iter().cloned().collect::<Vec<_>>()) {
        report.push(Finding::at(
            FindingCode::CaseCollidingPath,
            collision.second.to_string(),
            format!(
                "the manifest declares {}, which names the same file on a case-insensitive filesystem",
                collision.first
            ),
        ));
    }
    for file in files {
        if file.path.as_str() == MANIFEST_FILE {
            continue;
        }
        if !declared.contains(&file.path) {
            report.push(Finding::at(
                FindingCode::UndeclaredFile,
                file.path.to_string(),
                "the package holds this file but the manifest does not declare it",
            ));
        }
    }
    check_payload_roles(manifest, report);

    if manifest.declares_more_than(MAX_PACKAGE_BYTES) {
        report.push(Finding::at(
            FindingCode::PackageTooLarge,
            MANIFEST_FILE,
            format!("the manifest declares more than the {MAX_PACKAGE_BYTES} byte package limit"),
        ));
    }

    let declared_total = manifest.declared_size_bytes();
    let actual_total: u64 = files
        .iter()
        .filter(|file| file.path.as_str() != MANIFEST_FILE)
        .map(|file| file.size_bytes)
        .sum();
    if actual_total > declared_total {
        report.push(Finding::new(
            FindingCode::SizeMismatch,
            format!(
                "the package expands to {actual_total} bytes against {declared_total} declared"
            ),
        ));
    }
}

/// Checks that a package that lists Windows does not write the forwarder as a line a POSIX shell
/// runs.
///
/// The host writes the forwarder's path as one word in single quotes where the placeholder is
/// followed by a space. A POSIX shell reads that as the path, and Windows' shells do not, so the
/// package writes the program form instead: the placeholder alone, with the arguments beside it.
/// What a native bridge installs is read where the recipe names it: a file it installs, a
/// configuration value it adds, and the flags of a command integration.
fn check_forwarder_forms(
    manifest: &PluginManifest,
    shell_forms: &BTreeSet<String>,
    report: &mut Report,
) {
    if !manifest
        .platforms
        .iter()
        .any(|platform| platform.os == OperatingSystem::Windows)
    {
        return;
    }
    let refused = |what: String| {
        format!(
            "{what} writes the forwarder as a line a POSIX shell runs, and the package lists \
             Windows, where its shells read the path differently; write the placeholder alone \
             with its arguments beside it, or leave Windows out of the package's platforms"
        )
    };
    if let Some(bridge) = &manifest.native_bridge.0 {
        for step in &bridge.install {
            match step {
                BridgeStep::InstallFile { source, .. } if shell_forms.contains(source.as_str()) => {
                    report.push(Finding::at(
                        FindingCode::BridgeRecipeInvalid,
                        MANIFEST_FILE,
                        refused(format!("the file {source}")),
                    ));
                }
                BridgeStep::AddConfigurationKey { file, key, value }
                    if forwarder::holds_shell_form(value) =>
                {
                    report.push(Finding::at(
                        FindingCode::BridgeRecipeInvalid,
                        MANIFEST_FILE,
                        refused(format!("the value the recipe adds to {file} {key}")),
                    ));
                }
                _ => {}
            }
        }
    }
    if let Some(integration) = &manifest.command_integration {
        for (index, flag) in integration.flags.iter().enumerate() {
            if forwarder::holds_shell_form(flag) {
                report.push(Finding::at(
                    FindingCode::IntegrationInvalid,
                    MANIFEST_FILE,
                    refused(format!("flag {index}")),
                ));
            }
        }
    }
}

/// Checks that the structural payload roles sit where the package contract puts them.
///
/// A host that asks for the connector payload gets one answer, and validation checks one file. If
/// a package could declare `connector.json` as an asset and something else as the connector, those
/// two would be different files.
fn check_payload_roles(manifest: &PluginManifest, report: &mut Report) {
    const STRUCTURAL: &[(PayloadRole, &str)] = &[
        (PayloadRole::Presentation, PRESENTATION_FILE),
        (PayloadRole::Connector, CONNECTOR_FILE),
    ];
    for (role, expected) in STRUCTURAL {
        let declared: Vec<&PayloadRef> = manifest
            .payloads
            .iter()
            .filter(|payload| payload.role == *role)
            .collect();
        if declared.len() > 1 {
            report.push(Finding::at(
                FindingCode::PayloadRoleInvalid,
                MANIFEST_FILE,
                format!(
                    "the manifest declares {} payloads with the role {role:?}",
                    declared.len()
                ),
            ));
        }
        for payload in declared {
            if payload.path.as_str() != *expected {
                report.push(Finding::at(
                    FindingCode::PayloadRoleInvalid,
                    payload.path.to_string(),
                    format!("a payload with the role {role:?} is {expected}"),
                ));
            }
        }
        for payload in &manifest.payloads {
            if payload.path.as_str() == *expected && payload.role != *role {
                report.push(Finding::at(
                    FindingCode::PayloadRoleInvalid,
                    payload.path.to_string(),
                    format!(
                        "{expected} is declared as {:?} rather than {role:?}",
                        payload.role
                    ),
                ));
            }
        }
    }
    let components: Vec<&PayloadRef> = manifest
        .payloads
        .iter()
        .filter(|payload| payload.role == PayloadRole::Component)
        .collect();
    if components.len() > 1 {
        report.push(Finding::at(
            FindingCode::PayloadRoleInvalid,
            MANIFEST_FILE,
            "the manifest declares more than one component",
        ));
    }
    for payload in components {
        if !payload.path.as_str().ends_with(".wasm") {
            report.push(Finding::at(
                FindingCode::PayloadRoleInvalid,
                payload.path.to_string(),
                "a component is a .wasm file",
            ));
        }
    }
    if manifest
        .payloads
        .iter()
        .any(|payload| payload.path.as_str() == MANIFEST_FILE)
    {
        report.push(Finding::at(
            FindingCode::PayloadRoleInvalid,
            MANIFEST_FILE,
            "the manifest does not declare itself; its digest belongs in the catalogue index entry",
        ));
    }
}

fn check_presentation(
    manifest: &PluginManifest,
    presentation: &PresentationManifest,
    report: &mut Report,
) {
    if presentation.nodes.len() > MAX_DOCUMENT_NODES {
        report.push(Finding::at(
            FindingCode::DocumentTooLarge,
            PRESENTATION_FILE,
            format!(
                "the document holds {} nodes, over the {MAX_DOCUMENT_NODES} node limit",
                presentation.nodes.len()
            ),
        ));
    }
    let registered: BTreeSet<&ActionName> = manifest.actions.iter().map(|a| &a.id).collect();
    let mut controls: Vec<&Control> = Vec::new();
    let mut node_ids = BTreeSet::new();
    for node in &presentation.nodes {
        if !node_ids.insert(node.id.clone()) {
            report.push(Finding::at(
                FindingCode::DuplicateElementId,
                PRESENTATION_FILE,
                format!("two nodes share the identifier {}", node.id),
            ));
        }
        controls.extend(node.body.controls());
        if let NodeBody::Form { fields, submit, .. } = &node.body {
            check_parameters(fields, &format!("the form {}", node.id), report);
            // A form's fields are what a person fills in and what the submission then carries, so
            // they are checked against the submit action exactly as a control's parameters are.
            if let Some(action) = manifest
                .actions
                .iter()
                .find(|action| action.id == submit.action_id)
            {
                check_control_narrows(fields, &format!("the form {}", node.id), action, report);
            }
        }
        for action_id in node.body.action_ids() {
            if !registered.contains(&action_id) {
                report.push(Finding::at(
                    FindingCode::ActionNotRegistered,
                    PRESENTATION_FILE,
                    format!(
                        "the node {} invokes {action_id}, which the manifest does not register",
                        node.id
                    ),
                ));
            }
        }
    }
    if controls.len() > MAX_CONTROLS {
        report.push(Finding::at(
            FindingCode::DocumentTooLarge,
            PRESENTATION_FILE,
            format!(
                "the document holds {} controls, over the {MAX_CONTROLS} control limit",
                controls.len()
            ),
        ));
    }
    let mut control_ids = BTreeSet::new();
    for control in &controls {
        if !control_ids.insert(control.id.clone()) {
            report.push(Finding::at(
                FindingCode::DuplicateElementId,
                PRESENTATION_FILE,
                format!("two controls share the identifier {}", control.id),
            ));
        }
        for (name, predicate) in [
            ("visible_when", &control.visible_when),
            ("enabled_when", &control.enabled_when),
        ] {
            if let Err(error) = predicate.validate() {
                report.push(Finding::at(
                    FindingCode::PredicateInvalid,
                    PRESENTATION_FILE,
                    format!("the control {} has an invalid {name}: {error}", control.id),
                ));
            }
        }
        check_parameters(
            &control.parameters,
            &format!("control {}", control.id),
            report,
        );
        if let Some(action) = manifest
            .actions
            .iter()
            .find(|action| action.id == control.action_id)
        {
            check_control_narrows(
                &control.parameters,
                &format!("the control {}", control.id),
                action,
                report,
            );
        }
    }
    for node_id in presentation
        .voice
        .status_nodes
        .iter()
        .chain(&presentation.voice.detail_nodes)
    {
        if !node_ids.contains(node_id) {
            report.push(Finding::at(
                FindingCode::VoiceProjectionUnknown,
                PRESENTATION_FILE,
                format!(
                    "the voice projection names the node {node_id}, which is not in the document"
                ),
            ));
        }
    }
    for control_id in &presentation.voice.choice_controls {
        if !control_ids.contains(control_id) {
            report.push(Finding::at(
                FindingCode::VoiceProjectionUnknown,
                PRESENTATION_FILE,
                format!(
                    "the voice projection names the control {control_id}, which is not in the document"
                ),
            ));
        }
    }
    let uses_nodes = presentation
        .nodes
        .iter()
        .any(|node| !matches!(node.body, NodeBody::Markdown { .. }));
    if uses_nodes && !manifest.requests(PluginCapability::DeclarativePresentation) {
        report.push(Finding::at(
            FindingCode::EffectWithoutCapability,
            MANIFEST_FILE,
            "the package presents a document without requesting presentation.declarative",
        ));
    }
}

/// Checks that a set of parameters narrows an action's rather than widening them.
///
/// A control may tighten what its action accepts and may require what the action treats as
/// optional. It may not introduce a parameter the action does not declare, accept values the
/// action would reject, treat a required parameter as optional, or omit one. The host checks every
/// invocation against the action's own schema, so a control that promises otherwise is a control
/// that fails when somebody uses it.
fn check_control_narrows(
    parameters: &ParameterSchema,
    owner: &str,
    action: &ActionDeclaration,
    report: &mut Report,
) {
    for parameter in &parameters.parameters {
        match action
            .parameters
            .parameters
            .iter()
            .find(|declared| declared.name == parameter.name)
        {
            None => report.push(Finding::at(
                FindingCode::ControlParametersWiden,
                PRESENTATION_FILE,
                format!(
                    "{owner} declares the parameter {}, which the action {} does not",
                    parameter.name, action.id
                ),
            )),
            Some(declared) => {
                if !parameter.kind.narrows(&declared.kind) {
                    report.push(Finding::at(
                        FindingCode::ControlParametersWiden,
                        PRESENTATION_FILE,
                        format!(
                            "{owner} accepts values for {} that the action {} does not",
                            parameter.name, action.id
                        ),
                    ));
                }
                // Requiring what the action treats as optional is narrowing. Treating what the
                // action requires as optional is not: the person could leave it out, and the
                // invocation would then fail the action's own schema.
                if declared.required && !parameter.required {
                    report.push(Finding::at(
                        FindingCode::ControlParametersWiden,
                        PRESENTATION_FILE,
                        format!(
                            "{owner} treats {} as optional, which the action {} requires",
                            parameter.name, action.id
                        ),
                    ));
                }
            }
        }
    }
    for declared in &action.parameters.parameters {
        if declared.required
            && !parameters
                .parameters
                .iter()
                .any(|parameter| parameter.name == declared.name)
        {
            report.push(Finding::at(
                FindingCode::ControlParametersWiden,
                PRESENTATION_FILE,
                format!(
                    "{owner} omits {}, which the action {} requires",
                    declared.name, action.id
                ),
            ));
        }
    }
}

fn check_connector_presence(
    manifest: &PluginManifest,
    connector_present: bool,
    connector: Option<&ConnectorManifest>,
    report: &mut Report,
) {
    let declared = manifest.payload(PayloadRole::Connector).is_some();
    if declared && !connector_present {
        report.push(Finding::at(
            FindingCode::ConnectorPayloadMissing,
            CONNECTOR_FILE,
            "the manifest declares a connector payload but the package does not hold one",
        ));
    }
    if connector_present && !declared {
        report.push(Finding::at(
            FindingCode::ConnectorUndeclared,
            CONNECTOR_FILE,
            "the package holds a connector table the manifest does not declare",
        ));
    }
    if let Some(connector) = connector
        && connector.plugin_id != manifest.plugin_id()
    {
        report.push(Finding::at(
            FindingCode::ConnectorPluginMismatch,
            CONNECTOR_FILE,
            format!(
                "the connector names {} and the manifest names {}",
                connector.plugin_id,
                manifest.plugin_id()
            ),
        ));
    }
}

/// Checks one bounded field path.
fn check_field_path(path: &FieldPath, owner: &str, report: &mut Report) {
    if path.segments.is_empty() || path.segments.len() > MAX_FIELD_PATH_DEPTH {
        report.push(Finding::new(
            FindingCode::ConnectorTableInvalid,
            format!(
                "{owner} has a field path with {} segments; the range is 1 to {MAX_FIELD_PATH_DEPTH}",
                path.segments.len()
            ),
        ));
    }
    for segment in &path.segments {
        if let crate::connector::FieldSegment::Member { name } = segment
            && name.is_empty()
        {
            report.push(Finding::new(
                FindingCode::ConnectorTableInvalid,
                format!("{owner} has a field path with an unnamed member"),
            ));
        }
    }
}

/// Spells a field path as a reader would: member names joined by dots, indices in brackets.
fn dotted(path: &FieldPath) -> String {
    let mut text = String::new();
    for segment in &path.segments {
        match segment {
            FieldSegment::Member { name } => {
                if !text.is_empty() {
                    text.push('.');
                }
                text.push_str(name);
            }
            FieldSegment::Index { index } => {
                text.push('[');
                text.push_str(&index.to_string());
                text.push(']');
            }
        }
    }
    text
}

/// Returns true when text is a usable header name.
fn is_header_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|character| character.is_ascii_graphic() && character != ':')
}

/// Checks that the table a backend is read with is one the worker's gateway can read.
///
/// The gateway reads one JSON message per line over the backend's standard streams, takes a frame
/// that names the method member for a request, and reads every member it needs at the top level of
/// the frame. A table the SDK accepts for another purpose (a nested identifier path, ordered
/// correlation, an event stream) is not one it reads, and the package says so here, where the
/// publisher can fix it, rather than at the first launch.
fn check_backend_table(connector: Option<&ConnectorManifest>, report: &mut Report) {
    let Some(connector) = connector else {
        report.push(Finding::at(
            FindingCode::IntegrationInvalid,
            MANIFEST_FILE,
            "the integration declares a backend and the package ships no connector table that \
             reads, so there is nothing for the gateway to read",
        ));
        return;
    };
    let mut refuse = |detail: String| {
        report.push(Finding::at(
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            detail,
        ));
    };
    if connector.transport != BrokerTransport::Stdio {
        refuse(format!(
            "a backend is read over its standard streams, and the table's transport is {}",
            serde_json::to_string(&connector.transport).unwrap_or_default()
        ));
    }
    if !matches!(connector.framing, Framing::LineDelimitedJson { .. }) {
        refuse(
            "a backend's messages are one JSON document per line, and the table frames them \
             another way"
                .to_owned(),
        );
    }
    let response_id_path = match &connector.response_correlation {
        ResponseCorrelation::MatchingId { id_path } => Some(id_path),
        ResponseCorrelation::Ordered {} => {
            refuse(
                "a backend's responses repeat the request's identifier, and the table \
                 correlates them by order"
                    .to_owned(),
            );
            None
        }
    };
    let top_level = |path: &FieldPath, what: &str, refuse: &mut dyn FnMut(String)| {
        if let [FieldSegment::Member { name }] = path.segments.as_slice() {
            return Some(name.clone());
        }
        refuse(format!(
            "the gateway reads {what} as one top-level member, and the table's path is {}",
            dotted(path)
        ));
        None
    };
    let request_id = top_level(
        &connector.request_id_path,
        "a request's identifier",
        &mut refuse,
    );
    let method = top_level(&connector.method_path, "a message's method", &mut refuse);
    let response_id =
        response_id_path.and_then(|path| top_level(path, "a response's identifier", &mut refuse));
    if connector.methods.is_empty() {
        refuse("the gateway interprets a table that classifies at least one method".to_owned());
    }
    if connector.methods.len() > kr_protocol::gateway::MAX_TABLE_METHODS {
        refuse(format!(
            "the gateway interprets at most {} methods, and the table classifies {}",
            kr_protocol::gateway::MAX_TABLE_METHODS,
            connector.methods.len()
        ));
    }
    // The gateway names a method as the wire spells it, and a name the host cannot hold as a method
    // (empty, over 256 bytes, or with a control character in it) would be dropped there.
    for route in &connector.routes {
        if let Err(error) = kr_protocol::ids::UpstreamMethod::new(route.wire_name.as_str()) {
            refuse(format!(
                "the wire name {:?} of {} is not a method name the gateway can hold: {error}",
                route.wire_name, route.method
            ));
        }
    }
    let Some(messages) = &connector.messages else {
        refuse(
            "a backend's table names the members a message is read by (messages), and this one \
             names none"
                .to_owned(),
        );
        return;
    };
    // The names the gateway tells a request, a response and its payload apart by. A request and a
    // response may share their identifier member, as JSON-RPC's do; no other two may share a name.
    let members = [
        ("params", Some(messages.params.as_str())),
        ("result", Some(messages.result.as_str())),
        ("error", Some(messages.error.as_str())),
        ("method", method.as_deref()),
    ];
    for (name, value) in &members[..3] {
        if value.is_some_and(str::is_empty) {
            refuse(format!("messages.{name} names no member"));
        }
    }
    for (index, (first, first_name)) in members.iter().enumerate() {
        for (second, second_name) in &members[index + 1..] {
            if first_name.is_some() && first_name == second_name {
                refuse(format!(
                    "messages.{first} and {second} name the same member, {:?}",
                    first_name.unwrap_or_default()
                ));
            }
        }
    }
    for (identifier, which) in [(&request_id, "a request's"), (&response_id, "a response's")] {
        for (name, value) in &members {
            if identifier.as_deref().is_some() && identifier.as_deref() == *value {
                refuse(format!(
                    "{which} identifier member is also the {name} member, {:?}",
                    value.unwrap_or_default()
                ));
            }
        }
    }
}

fn check_connector(connector: &ConnectorManifest, report: &mut Report) {
    if let Some(member) = &connector.acp {
        for problem in member.problems() {
            report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                problem,
            ));
        }
    }
    if let Some(commands) = &connector.terminal_commands {
        for problem in crate::terminal_commands::problems(commands) {
            table_invalid(report, problem);
        }
    }
    if connector.methods.len() > MAX_CLASSIFIED_METHODS {
        report.push(Finding::at(
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            format!(
                "the table classifies {} methods, over the {MAX_CLASSIFIED_METHODS} method limit",
                connector.methods.len()
            ),
        ));
    }
    if connector.protocol.qualified_range.is_unbounded() {
        report.push(Finding::at(
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            "qualified_range admits protocol versions nobody tested",
        ));
    } else if !connector
        .protocol
        .qualified_range
        .admits(&connector.protocol.tested_version)
    {
        report.push(Finding::at(
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            format!(
                "qualified_range {} excludes the tested version {}",
                connector.protocol.qualified_range, connector.protocol.tested_version
            ),
        ));
    }

    check_field_path(&connector.request_id_path, "the connector table", report);
    check_field_path(&connector.method_path, "the connector table", report);
    if let crate::connector::ResponseCorrelation::MatchingId { id_path } =
        &connector.response_correlation
    {
        check_field_path(id_path, "the response correlation", report);
    }

    let bytes = connector.framing.max_message_bytes();
    if !Framing::MESSAGE_BYTES_RANGE.contains(&bytes) {
        report.push(Finding::at(
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            format!(
                "the framing accepts {bytes} bytes per message; the range is {} to {}",
                Framing::MESSAGE_BYTES_RANGE.start(),
                Framing::MESSAGE_BYTES_RANGE.end()
            ),
        ));
    }
    match &connector.framing {
        Framing::LengthPrefixed { prefix_bytes, .. }
            if !Framing::PREFIX_WIDTHS.contains(prefix_bytes) =>
        {
            report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                format!(
                    "a length prefix is {:?} bytes wide, not {prefix_bytes}",
                    Framing::PREFIX_WIDTHS
                ),
            ));
        }
        Framing::ContentLength { length_header, .. } if !is_header_name(length_header) => {
            report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                format!("{length_header:?} is not a header name"),
            ));
        }
        _ => {}
    }

    // One method, one route, one classification. A table that answers a question twice is a table
    // whose answer depends on which copy a reader happens to look at.
    let mut routed = BTreeSet::new();
    let mut wire_names = BTreeSet::new();
    for route in &connector.routes {
        if !routed.insert(&route.method) {
            report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                format!("the table routes {} more than once", route.method),
            ));
        }
        if route.wire_name.is_empty() {
            report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                format!("the route for {} has no wire name", route.method),
            ));
        }
        if !wire_names.insert(route.wire_name.as_str()) {
            report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                format!(
                    "two routes share the wire name {:?}, so a message cannot be routed",
                    route.wire_name
                ),
            ));
        }
    }
    let mut classified = BTreeSet::new();
    for entry in &connector.methods {
        if !classified.insert(&entry.method) {
            report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                format!("the table classifies {} more than once", entry.method),
            ));
        }
        if !routed.contains(&entry.method) {
            report.push(Finding::at(
                FindingCode::ConnectorMethodUnrouted,
                CONNECTOR_FILE,
                format!(
                    "the table classifies {} without routing it, so the classification is never used",
                    entry.method
                ),
            ));
        }
    }
    for route in &connector.routes {
        if !classified.contains(&route.method) {
            report.push(Finding::at(
                FindingCode::ConnectorTableInvalid,
                CONNECTOR_FILE,
                format!(
                    "the table routes {} without classifying it; an unclassified method is treated as a mutation",
                    route.method
                ),
            ));
        }
    }
    if let Some(destination) = connector.decision_destination.as_ref() {
        check_decision_destination(connector, destination, report);
    }
    if let Some(response) = connector.decision_response.as_ref() {
        check_decision_response(connector, response, report);
    }
    if let Some(observation) = connector.observation.as_ref() {
        check_observation(connector, observation, report);
    }
    if let Some(operations) = connector.operations.as_ref() {
        check_operations(connector, operations, report);
    }
}

/// What walking a template found.
#[derive(Default)]
struct TemplateWalk {
    nodes: usize,
    holes: BTreeSet<TemplateHole>,
    /// How many times each hole is written, which `holes` does not say.
    uses: BTreeMap<TemplateHole, usize>,
    problems: Vec<String>,
}

/// Checks one literal of a template: a string, or the name of a member.
fn walk_template_literal(text: &str, walk: &mut TemplateWalk) {
    if text.len() > MAX_TEMPLATE_LITERAL_BYTES || text.chars().any(char::is_control) {
        walk.problems.push(format!(
            "a literal in the template is over {MAX_TEMPLATE_LITERAL_BYTES} bytes or holds a control character"
        ));
    }
}

/// Walks a template, counting what it holds and finding what it fills in.
fn walk_template(value: &serde_json::Value, depth: usize, walk: &mut TemplateWalk) {
    walk.nodes += 1;
    if depth > MAX_TEMPLATE_DEPTH {
        walk.problems.push(format!(
            "the template nests deeper than {MAX_TEMPLATE_DEPTH} levels"
        ));
        return;
    }
    match value {
        serde_json::Value::Object(members) => {
            if members.contains_key(TemplateHole::MEMBER) {
                match TemplateHole::of(value) {
                    Some(hole) => {
                        walk.holes.insert(hole);
                        *walk.uses.entry(hole).or_default() += 1;
                    }
                    None => walk.problems.push(format!(
                        "an object with the member {:?} is a hole, which holds only {:?} naming thread_id, turn_id, text or attachment_path",
                        TemplateHole::MEMBER,
                        TemplateHole::MEMBER
                    )),
                }
                return;
            }
            for (name, member) in members {
                // A member's name is a literal of the frame like any text in it.
                walk_template_literal(name, walk);
                walk_template(member, depth + 1, walk);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                walk_template(item, depth + 1, walk);
            }
        }
        serde_json::Value::String(text) => walk_template_literal(text, walk),
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

/// Checks how a table says the core's operations are written.
///
/// Each operation names a method the table routes from the host to the application and classifies
/// as a mutation, and no two operations share one. Its template is bounded, holds only the holes
/// that operation has a value for, and holds every one it needs: a cancellation without the turn
/// would cancel whatever is running, and a prompt without the thread would go to nobody. A reply's
/// turn is read inside the table's result member.
fn check_operations(connector: &ConnectorManifest, operations: &Operations, report: &mut Report) {
    let Some(messages) = connector.messages.as_ref() else {
        table_invalid(
            report,
            "operations are written as requests with the members the table names for a message, and the table names no message members (messages)"
                .to_owned(),
        );
        return;
    };
    if operations.declared().is_empty() {
        table_invalid(
            report,
            "the table's operations member declares none; a table that spells none leaves the member out"
                .to_owned(),
        );
    }
    let mut methods = BTreeSet::new();
    for (name, route, needs) in operations.declared() {
        let mut invalid = |detail: String| table_invalid(report, detail);
        match connector
            .routes
            .iter()
            .find(|candidate| candidate.method == route.method)
        {
            None => invalid(format!(
                "the operation {name} is written as {}, which the table does not route",
                route.method
            )),
            Some(routed) if routed.direction == RouteDirection::UpstreamToHost => invalid(format!(
                "the operation {name} is written as {}, which the table routes from the application to the host",
                route.method
            )),
            Some(_) => {}
        }
        if connector.classify(&route.method) != MethodClass::Mutation {
            invalid(format!(
                "the operation {name} is written as {}, which the table does not classify as a mutation",
                route.method
            ));
        }
        if !methods.insert(&route.method) {
            invalid(format!(
                "two operations are written as {}, so the host could not tell which it sends",
                route.method
            ));
        }
        if !route.params.is_object() {
            invalid(format!(
                "the operation {name}'s parameters are not an object"
            ));
        }
        let mut walk = TemplateWalk::default();
        walk_template(&route.params, 0, &mut walk);
        if walk.nodes > MAX_TEMPLATE_NODES {
            invalid(format!(
                "the operation {name}'s template holds {} values; the most is {MAX_TEMPLATE_NODES}",
                walk.nodes
            ));
        }
        for problem in walk.problems {
            invalid(format!("the operation {name}: {problem}"));
        }
        for hole in &walk.holes {
            if !needs.contains(hole) {
                invalid(format!(
                    "the operation {name} fills in {}, which it has no value for",
                    hole.as_str()
                ));
            }
        }
        for hole in needs {
            if !walk.holes.contains(hole) {
                invalid(format!(
                    "the operation {name} does not fill in {}, which it needs",
                    hole.as_str()
                ));
            }
        }
        if let Some(attachments) = route.attachments.as_ref() {
            if name == "prompt_submit" {
                check_attachment_route(name, route, attachments, walk.nodes, report);
            } else {
                table_invalid(
                    report,
                    format!(
                        "the operation {name} states attachments, which only prompt_submit carries"
                    ),
                );
            }
        }
        if let Some(turn) = route.reply_turn.as_ref() {
            check_field_path(turn, &format!("the operation {name}'s reply turn"), report);
            if !starts_with_member(turn, messages.result.as_str()) {
                table_invalid(
                    report,
                    format!(
                        "the operation {name} reads the turn at {}, which is not inside the table's {} member",
                        dotted(turn),
                        messages.result
                    ),
                );
            }
        }
    }
}

/// Where the array of a route's files is, in the parameters the operation writes.
enum Landing {
    /// The parameters hold no such member, or the path leaves them by an index.
    Absent,
    /// The path names something that is not an array.
    NotAnArray,
    /// The path names an array.
    Array,
}

/// Follows member names from the root of an operation's parameters.
fn landing(params: &serde_json::Value, into: &FieldPath) -> Landing {
    let mut here = params;
    for segment in &into.segments {
        let FieldSegment::Member { name } = segment else {
            return Landing::Absent;
        };
        match here.as_object().and_then(|members| members.get(name)) {
            Some(next) => here = next,
            None => return Landing::Absent,
        }
    }
    if here.is_array() {
        Landing::Array
    } else {
        Landing::NotAnArray
    }
}

/// Checks where a prompt's files go: an array the parameters hold, named by member names, and one
/// object to append for each file that holds the file's path once and nothing else the core fills in.
///
/// The object is counted where it lands, one level below the array, with the template it joins:
/// the path to the array and the object stay inside the template's depth, and its values count
/// toward the template's size. `params_nodes` is what the operation's own template holds.
fn check_attachment_route(
    name: &str,
    route: &OperationRoute,
    attachments: &AttachmentRoute,
    params_nodes: usize,
    report: &mut Report,
) {
    let owner = format!("the operation {name}'s attachments");
    check_field_path(&attachments.into, &owner, report);
    if attachments
        .into
        .segments
        .iter()
        .any(|segment| matches!(segment, FieldSegment::Index { .. }))
    {
        table_invalid(
            report,
            format!(
                "{owner} go into a path with an index segment; the array is named by member names only"
            ),
        );
    } else if !attachments.into.segments.is_empty() {
        let into = dotted(&attachments.into);
        match landing(&route.params, &attachments.into) {
            Landing::Absent => table_invalid(
                report,
                format!("{owner} go into {into}, which its parameters do not hold"),
            ),
            Landing::NotAnArray => table_invalid(
                report,
                format!("{owner} go into {into}, which is not an array"),
            ),
            Landing::Array => {}
        }
    }
    let item = &attachments.item;
    if !item.is_object() {
        table_invalid(report, format!("{owner} item is not an object"));
        return;
    }
    if TemplateHole::of(item).is_some() {
        table_invalid(
            report,
            format!("{owner} item is the hole itself; an item is an object that holds the hole"),
        );
        return;
    }
    // One level below the array, which is as deep as the path to it is long.
    let mut walk = TemplateWalk::default();
    walk_template(item, attachments.into.segments.len() + 1, &mut walk);
    for problem in &walk.problems {
        table_invalid(report, format!("{owner} item: {problem}"));
    }
    let paths = walk
        .uses
        .get(&TemplateHole::AttachmentPath)
        .copied()
        .unwrap_or(0);
    if paths != 1 {
        table_invalid(
            report,
            format!("{owner} item holds attachment_path {paths} times; it holds it once"),
        );
    }
    for hole in walk.uses.keys() {
        if *hole != TemplateHole::AttachmentPath {
            table_invalid(
                report,
                format!(
                    "{owner} item fills in {}; an item holds attachment_path and no other hole",
                    hole.as_str()
                ),
            );
        }
    }
    if params_nodes <= MAX_TEMPLATE_NODES && params_nodes + walk.nodes > MAX_TEMPLATE_NODES {
        table_invalid(
            report,
            format!(
                "the operation {name}'s template with its attachments item holds {} values; the most is {MAX_TEMPLATE_NODES}",
                params_nodes + walk.nodes
            ),
        );
    }
}

/// Reports one thing wrong with the connector table.
fn table_invalid(report: &mut Report, detail: String) {
    report.push(Finding::at(
        FindingCode::ConnectorTableInvalid,
        CONNECTOR_FILE,
        detail,
    ));
}

/// Spells whether a path starts with the named top-level member.
fn starts_with_member(path: &FieldPath, name: &str) -> bool {
    matches!(
        path.segments.first(),
        Some(FieldSegment::Member { name: first }) if first == name
    )
}

/// Checks how a table of an application server answers the approvals the server asks.
///
/// The answer is the response to the request itself, written by the host from this table alone:
/// the requests it answers travel from the application to the host and are not unsupported; each
/// decision maps to its own value; the result member is one name that meets nothing the table
/// reads a message by; and the table reads responses by the identifier they repeat, which is how
/// the answer says which request it is for.
fn check_decision_response(
    connector: &ConnectorManifest,
    response: &DecisionResponse,
    report: &mut Report,
) {
    let mut invalid = |detail: String| {
        report.push(Finding::at(
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            detail,
        ));
    };
    if connector.decision_destination.is_present() {
        invalid(
            "the table answers approvals through a decision destination and through a decision response; it answers one way"
                .to_owned(),
        );
    }
    let Some(messages) = connector.messages.as_ref() else {
        invalid(
            "a decision response answers in the member the table names for a result, and the table names no message members (messages)"
                .to_owned(),
        );
        return;
    };
    if !matches!(
        connector.response_correlation,
        ResponseCorrelation::MatchingId { .. }
    ) {
        invalid(
            "a decision response is the response to the request it answers, and the table matches responses by order rather than by the identifier they repeat"
                .to_owned(),
        );
    }
    if response.answers.is_empty() || response.answers.len() > MAX_RESPONSE_METHODS {
        invalid(format!(
            "the decision response answers {} methods; the range is 1 to {MAX_RESPONSE_METHODS}",
            response.answers.len()
        ));
    }
    let mut named = BTreeSet::new();
    for method in &response.answers {
        if !named.insert(method) {
            invalid(format!(
                "the decision response answers {method} more than once"
            ));
        }
        match connector
            .routes
            .iter()
            .find(|route| &route.method == method)
        {
            None => invalid(format!(
                "the decision response answers {method}, which the table does not route"
            )),
            Some(route) if route.direction == RouteDirection::HostToUpstream => invalid(format!(
                "the decision response answers {method}, which the table routes from the host to the application; the application never asks it"
            )),
            Some(_) => {}
        }
        if connector.classify(method) == MethodClass::Unsupported {
            invalid(format!(
                "the decision response answers {method}, which the table classifies as unsupported"
            ));
        }
    }
    let member = response.result_member.as_str();
    if member.is_empty()
        || member.len() > MAX_DECISION_VALUE_BYTES
        || member.chars().any(char::is_control)
    {
        invalid(format!(
            "the decision response's result_member is empty, over {MAX_DECISION_VALUE_BYTES} bytes or holds a control character"
        ));
    }
    for (name, reserved) in [
        ("params", messages.params.as_str()),
        ("result", messages.result.as_str()),
        ("error", messages.error.as_str()),
    ] {
        if member == reserved {
            invalid(format!(
                "the decision response writes its decision to {member}, which is the table's {name} member; it is a member inside the result"
            ));
        }
    }
    let decisions = &response.decisions;
    if decisions.is_empty() || decisions.len() > MAX_PARAMETER_CHOICES {
        invalid(format!(
            "the decision response maps {} decisions; the range is 1 to {MAX_PARAMETER_CHOICES}",
            decisions.len()
        ));
    }
    let mut ids = BTreeSet::new();
    let mut values = BTreeSet::new();
    for entry in decisions {
        if !ids.insert(&entry.decision) {
            invalid(format!(
                "the decision response maps {} more than once",
                entry.decision
            ));
        }
        if !values.insert(entry.value.as_str()) {
            invalid(format!(
                "the decision response maps two decisions to {:?}, so the application cannot tell them apart",
                entry.value
            ));
        }
        if entry.value.is_empty()
            || entry.value.len() > MAX_DECISION_VALUE_BYTES
            || entry.value.chars().any(char::is_control)
        {
            invalid(format!(
                "the decision response maps {} to a value that is empty, over {MAX_DECISION_VALUE_BYTES} bytes or holds a control character",
                entry.decision
            ));
        }
    }
}

/// Checks what a table says the host reads out of the stream.
///
/// Each route names a method the table routes in the direction the message travels, and the places
/// it reads begin with the member the table names for that kind of message, so the host reads a
/// request's parameters and a reply's result where the table says they are. A method has one
/// role, so a message cannot both select a thread and end one.
fn check_observation(
    connector: &ConnectorManifest,
    observation: &Observation,
    report: &mut Report,
) {
    let Some(messages) = connector.messages.as_ref() else {
        table_invalid(
            report,
            "an observation reads members of the stream's messages, and the table names no message members (messages)"
                .to_owned(),
        );
        return;
    };
    if !matches!(
        connector.response_correlation,
        ResponseCorrelation::MatchingId { .. }
    ) {
        table_invalid(
            report,
            "an observation reads a reply by the identifier it repeats, and the table matches responses by order"
                .to_owned(),
        );
    }
    let direction = |method: &crate::ids::MethodName| {
        connector
            .routes
            .iter()
            .find(|route| &route.method == method)
            .map(|route| route.direction)
    };
    /// What one route reads, and which way the message travels.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Role {
        Selection,
        Leave,
        TurnStart,
        TurnEnd,
        Cleared,
        AgentMessage,
    }
    impl Role {
        const fn spelled(self) -> &'static str {
            match self {
                Self::Selection => "a selection",
                Self::Leave => "a leave",
                Self::TurnStart => "a turn start",
                Self::TurnEnd => "a turn end",
                Self::Cleared => "a cleared request",
                Self::AgentMessage => "an agent's message",
            }
        }

        /// Whether a message of this role may travel the way the table routes its method.
        ///
        /// A selection is the terminal's request, and a turn or a cleared request is the
        /// application's notification; a leave is either end's message. An agent's message is the
        /// application's notification alone: a method that the table routes both ways, or from the
        /// host, does not say that the application reports the agent's words.
        const fn fits(self, route: RouteDirection) -> bool {
            if matches!(self, Self::AgentMessage) {
                return matches!(route, RouteDirection::UpstreamToHost);
            }
            matches!(
                (self, route),
                (_, RouteDirection::Bidirectional)
                    | (Self::Leave, _)
                    | (Self::Selection, RouteDirection::HostToUpstream)
                    | (
                        Self::TurnStart | Self::TurnEnd | Self::Cleared,
                        RouteDirection::UpstreamToHost
                    )
            )
        }
    }
    struct Reading<'a> {
        method: &'a crate::ids::MethodName,
        role: Role,
        paths: Vec<(&'static str, &'a FieldPath, &'a str)>,
    }
    let mut roles: BTreeMap<&crate::ids::MethodName, Role> = BTreeMap::new();
    let mut readings: Vec<Reading<'_>> = Vec::new();
    for (name, count) in [
        ("selections", observation.selections.len()),
        ("leaves", observation.leaves.len()),
    ] {
        if count > MAX_OBSERVED_ROUTES {
            table_invalid(
                report,
                format!("the observation names {count} {name}; the most is {MAX_OBSERVED_ROUTES}"),
            );
        }
    }
    for selection in &observation.selections {
        readings.push(Reading {
            method: &selection.method,
            role: Role::Selection,
            paths: vec![("thread", &selection.thread, messages.result.as_str())],
        });
        check_hidden_when(
            &selection.method,
            &selection.hidden_when,
            messages.params.as_str(),
            report,
        );
    }
    for leave in &observation.leaves {
        readings.push(Reading {
            method: &leave.method,
            role: Role::Leave,
            paths: vec![("thread", &leave.thread, messages.params.as_str())],
        });
    }
    for (role, turn) in [
        (Role::TurnStart, observation.turn_started.as_ref()),
        (Role::TurnEnd, observation.turn_ended.as_ref()),
    ] {
        if let Some(turn) = turn {
            readings.push(Reading {
                method: &turn.method,
                role,
                paths: vec![
                    ("thread", &turn.thread, messages.params.as_str()),
                    ("turn", &turn.turn, messages.params.as_str()),
                ],
            });
        }
    }
    if let Some(resolved) = observation.request_resolved.as_ref() {
        readings.push(Reading {
            method: &resolved.method,
            role: Role::Cleared,
            paths: vec![("request_id", &resolved.request_id, messages.params.as_str())],
        });
    }
    if let Some(message) = observation.agent_message.as_ref() {
        readings.push(Reading {
            method: &message.method,
            role: Role::AgentMessage,
            paths: vec![
                ("thread", &message.thread, messages.params.as_str()),
                ("message", &message.message, messages.params.as_str()),
                ("text", &message.text, messages.params.as_str()),
            ],
        });
        check_agent_message(
            connector,
            observation,
            message,
            messages.params.as_str(),
            report,
        );
    }
    for reading in &readings {
        if let Some(earlier) = roles.insert(reading.method, reading.role) {
            table_invalid(
                report,
                format!(
                    "the observation names {} as {} and as {}; a method has one role",
                    reading.method,
                    earlier.spelled(),
                    reading.role.spelled()
                ),
            );
        }
        if connector.classify(reading.method) == MethodClass::Unsupported {
            table_invalid(
                report,
                format!(
                    "the observation reads {}, which the table classifies as unsupported",
                    reading.method
                ),
            );
        }
        match direction(reading.method) {
            None => table_invalid(
                report,
                format!(
                    "the observation reads {}, which the table does not route",
                    reading.method
                ),
            ),
            Some(route) if !reading.role.fits(route) => table_invalid(
                report,
                format!(
                    "the observation reads {} as {}, and the table routes it the other way",
                    reading.method,
                    reading.role.spelled()
                ),
            ),
            Some(_) => {}
        }
        for (name, path, member) in &reading.paths {
            check_field_path(
                path,
                &format!("the observation's {name} of {}", reading.method),
                report,
            );
            if !starts_with_member(path, member) {
                table_invalid(
                    report,
                    format!(
                        "the observation reads the {name} of {} at {}, which is not inside the table's {member} member",
                        reading.method,
                        dotted(path)
                    ),
                );
            }
        }
        if let [("thread", thread, _), ("turn", turn, _)] = reading.paths.as_slice()
            && paths_overlap(thread, turn)
        {
            table_invalid(
                report,
                format!(
                    "the observation reads the thread and the turn of {} at overlapping places",
                    reading.method
                ),
            );
        }
    }
    if let (Some(started), Some(ended)) = (
        observation.turn_started.as_ref(),
        observation.turn_ended.as_ref(),
    ) && started.method == ended.method
    {
        table_invalid(
            report,
            format!(
                "the observation reads {} as both the start and the end of a turn",
                started.method
            ),
        );
    }
}

/// Checks the route that reports the agent's own words.
///
/// The host reads three places of one notification and writes what they hold into a conversation
/// as the agent's words, so the route is held to more than the other observation routes are. The
/// method is classified an observation exactly: a method that the table leaves unclassified is
/// presumed a mutation and one that carries a credential is kept by the broker and shown to no
/// reader. The three places are inside the notification's parameters and deeper than the member,
/// since each holds a string, and no two of them overlap. The conditions that pick the agent's
/// message among the items the method reports are bounded. A table that selects no thread or does
/// not route both ends of a turn binds no thread to read the words of and takes no privacy mark
/// where a turn starts, so it states no such route.
fn check_agent_message(
    connector: &ConnectorManifest,
    observation: &Observation,
    message: &AgentMessageRoute,
    params: &str,
    report: &mut Report,
) {
    let method = &message.method;
    if connector.classify(method) != MethodClass::Observation {
        table_invalid(
            report,
            format!(
                "the observation reads {method} as an agent's message, and the table does not classify it as an observation"
            ),
        );
    }
    if observation.selections.is_empty()
        || observation.turn_started.is_none()
        || observation.turn_ended.is_none()
    {
        table_invalid(
            report,
            "the observation reads an agent's message, and the table selects no thread or does not route both the start and the end of a turn, so no thread is bound to read the words of"
                .to_owned(),
        );
    }
    let places = [
        ("thread", &message.thread),
        ("message", &message.message),
        ("text", &message.text),
    ];
    for (name, place) in places {
        if place.segments.len() == 1 && starts_with_member(place, params) {
            table_invalid(
                report,
                format!(
                    "the observation reads the {name} of {method} at the whole {params} member, which holds an object and no string"
                ),
            );
        }
    }
    for (index, (left_name, left)) in places.iter().enumerate() {
        for (right_name, right) in &places[index + 1..] {
            if paths_overlap(left, right) {
                table_invalid(
                    report,
                    format!(
                        "the observation reads the {left_name} and the {right_name} of {method} at overlapping places"
                    ),
                );
            }
        }
    }
    check_agent_message_when(method, &message.when, params, report);
}

/// Checks the conditions that pick the agent's message among the items a method reports.
///
/// The host tests each frame against them, so the list, each place and each list of values are
/// bounded, a condition lists a value it can meet, and a place is read in the notification's
/// parameters and deeper than the member itself, which holds an object that no string, boolean or
/// integer equals.
fn check_agent_message_when(
    method: &crate::ids::MethodName,
    conditions: &[RequestCondition],
    params: &str,
    report: &mut Report,
) {
    if conditions.len() > MAX_REQUEST_CONDITIONS {
        table_invalid(
            report,
            format!(
                "the observation states {} conditions that pick the agent's message among the items {method} reports; the most is {MAX_REQUEST_CONDITIONS}",
                conditions.len()
            ),
        );
    }
    for condition in conditions {
        check_field_path(
            &condition.place,
            &format!("a condition that picks the agent's message among the items {method} reports"),
            report,
        );
        if !starts_with_member(&condition.place, params) {
            table_invalid(
                report,
                format!(
                    "the condition that picks the agent's message among the items {method} reports reads {}, which is not inside the table's {params} member",
                    dotted(&condition.place)
                ),
            );
        } else if condition.place.segments.len() == 1 {
            table_invalid(
                report,
                format!(
                    "the condition that picks the agent's message among the items {method} reports reads the whole {params} member, which holds an object and no string, boolean or integer, so it can never be met"
                ),
            );
        }
        if condition.values.is_empty() || condition.values.len() > MAX_REQUEST_CONDITIONS {
            table_invalid(
                report,
                format!(
                    "the condition at {} that picks the agent's message among the items {method} reports lists {} values; the range is 1 to {MAX_REQUEST_CONDITIONS}",
                    dotted(&condition.place),
                    condition.values.len()
                ),
            );
        }
    }
}

/// Checks the conditions under which a selection route's request starts a thread the terminal
/// never shows.
///
/// The host tests each request against them as it forwards it, so the list, each place and each
/// list of values are bounded, and a condition that lists no value could never be met: a table
/// that states one is refused, not read as though it stated none, which would make every request
/// of the route a selection. A place is read in the request's parameters, so one that does not
/// begin with the table's `params` member is refused: a place in the reply never matches a request,
/// and one in the request's own `method` member would hide every request of the route. So is the
/// `params` member alone, which holds an object that no string, boolean or integer equals.
fn check_hidden_when(
    method: &crate::ids::MethodName,
    conditions: &[RequestCondition],
    params: &str,
    report: &mut Report,
) {
    if conditions.len() > MAX_REQUEST_CONDITIONS {
        table_invalid(
            report,
            format!(
                "the observation states {} conditions for the requests of {method} that start a thread the terminal never shows; the most is {MAX_REQUEST_CONDITIONS}",
                conditions.len()
            ),
        );
    }
    for condition in conditions {
        check_field_path(
            &condition.place,
            &format!(
                "a condition of the requests of {method} that start a thread the terminal never shows"
            ),
            report,
        );
        if !starts_with_member(&condition.place, params) {
            table_invalid(
                report,
                format!(
                    "the condition for the requests of {method} reads {}, which is not inside the table's {params} member of the request",
                    dotted(&condition.place)
                ),
            );
        } else if condition.place.segments.len() == 1 {
            table_invalid(
                report,
                format!(
                    "the condition for the requests of {method} reads the whole {params} member, which holds an object and no string, boolean or integer, so it can never be met"
                ),
            );
        }
        if condition.values.is_empty() || condition.values.len() > MAX_REQUEST_CONDITIONS {
            table_invalid(
                report,
                format!(
                    "the condition at {} for the requests of {method} lists {} values; the range is 1 to {MAX_REQUEST_CONDITIONS}",
                    dotted(&condition.place),
                    condition.values.len()
                ),
            );
        }
    }
}

/// Checks where a table's answers go.
///
/// An answer is written from the table alone, so everything it needs is checked here. The method
/// that carries it travels from the host to the application and is classified as a mutation; the
/// method it answers travels the other way; its two paths are member names inside the depth bound
/// that meet neither each other nor the method name; and every decision maps to its own value.
fn check_decision_destination(
    connector: &ConnectorManifest,
    destination: &DecisionDestination,
    report: &mut Report,
) {
    let mut invalid = |detail: String| {
        report.push(Finding::at(
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            detail,
        ));
    };
    let route = |method| {
        connector
            .routes
            .iter()
            .find(|route| &route.method == method)
    };

    let method = &destination.method;
    match route(method) {
        None => invalid(format!(
            "the decision destination sends {method}, which the table does not route"
        )),
        Some(route) if route.direction == RouteDirection::UpstreamToHost => invalid(format!(
            "the decision destination sends {method}, which the table routes from the application to the host"
        )),
        Some(_) => {}
    }
    let class = connector
        .methods
        .iter()
        .find(|entry| &entry.method == method)
        .map(|entry| entry.class);
    if class != Some(MethodClass::Mutation) {
        invalid(format!(
            "the decision destination sends {method}, which the table does not classify as a mutation; an answer changes what the application does"
        ));
    }

    let answers = &destination.answers;
    match route(answers) {
        None => invalid(format!(
            "the decision destination answers {answers}, which the table does not route"
        )),
        Some(route) if route.direction == RouteDirection::HostToUpstream => invalid(format!(
            "the decision destination answers {answers}, which the table routes from the host to the application; the application never asks it"
        )),
        Some(_) => {}
    }
    if connector.classify(answers) == MethodClass::Unsupported {
        invalid(format!(
            "the decision destination answers {answers}, which the table classifies as unsupported"
        ));
    }

    // An answer is a response to the request it answers, so it carries the identifier where the
    // table matches every response to its request. A table that matches responses by their order
    // has no such place, and an answer could not say which request it is for.
    match &connector.response_correlation {
        ResponseCorrelation::MatchingId { id_path } => {
            if &destination.request_id_path != id_path {
                invalid(format!(
                    "the decision destination writes the identifier at {}, and the table matches a response to its request at {}",
                    dotted(&destination.request_id_path),
                    dotted(id_path)
                ));
            }
        }
        ResponseCorrelation::Ordered {} => invalid(
            "the table matches responses by order, so an answer could not name the request it answers; a table with a decision destination matches them by identifier"
                .to_owned(),
        ),
    }

    let paths = [
        ("request_id_path", &destination.request_id_path),
        ("decision_path", &destination.decision_path),
    ];
    for (name, path) in paths {
        check_field_path(path, &format!("the decision destination's {name}"), report);
    }
    let mut invalid = |detail: String| {
        report.push(Finding::at(
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            detail,
        ));
    };
    let indexed = |path: &FieldPath| {
        path.segments
            .iter()
            .any(|segment| matches!(segment, FieldSegment::Index { .. }))
    };
    for (name, path) in paths {
        if indexed(path) {
            invalid(format!(
                "the decision destination's {name} names an array element; an answer is built from member names"
            ));
        }
        if paths_overlap(path, &connector.method_path) {
            invalid(format!(
                "the decision destination's {name} meets the method path, which carries the method's name"
            ));
        }
    }
    if indexed(&connector.method_path) {
        invalid(
            "the method path names an array element, so an answer's method name cannot be written"
                .to_owned(),
        );
    }
    if paths_overlap(&destination.request_id_path, &destination.decision_path) {
        invalid(
            "the decision destination writes the identifier and the decision to overlapping fields"
                .to_owned(),
        );
    }

    let decisions = &destination.decisions;
    if decisions.is_empty() || decisions.len() > MAX_PARAMETER_CHOICES {
        invalid(format!(
            "the decision destination maps {} decisions; the range is 1 to {MAX_PARAMETER_CHOICES}",
            decisions.len()
        ));
    }
    let mut named = BTreeSet::new();
    let mut values = BTreeSet::new();
    for entry in decisions {
        if !named.insert(&entry.decision) {
            invalid(format!(
                "the decision destination maps {} more than once",
                entry.decision
            ));
        }
        if !values.insert(entry.value.as_str()) {
            invalid(format!(
                "the decision destination maps two decisions to {:?}, so the upstream cannot tell them apart",
                entry.value
            ));
        }
        if entry.value.is_empty()
            || entry.value.len() > MAX_DECISION_VALUE_BYTES
            || entry.value.chars().any(char::is_control)
        {
            invalid(format!(
                "the decision destination maps {} to a value that is empty, over {MAX_DECISION_VALUE_BYTES} bytes or holds a control character",
                entry.decision
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiled_files_use_the_same_manifest_and_connector_checks() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let lock =
            crate::bundle::BundleLock::read(&root.join("bundled-plugins.lock")).expect("bundle");
        let package = lock
            .packages
            .iter()
            .find(|item| item.plugin_id.as_str() == "kalareach/codex")
            .expect("agent");
        let directory = root
            .join("bundled-plugins")
            .join(package.directory.as_str());
        let disk = validate_package_directory(&directory);
        assert!(disk.report.is_valid(), "{:?}", disk.report);
        let files: BTreeMap<_, _> = package
            .files()
            .into_iter()
            .map(|file| {
                let data = std::fs::read(directory.join(file.path.as_str())).expect("file");
                (file.path, data)
            })
            .collect();
        let mut borrowed: BTreeMap<_, _> = files
            .iter()
            .map(|(path, data)| (path.clone(), data.as_slice()))
            .collect();
        let compiled = validate_package_bytes(&borrowed);
        assert!(compiled.report.is_valid());
        assert_eq!(compiled.package, disk.package);
        borrowed.insert(PackagePath::new(CONNECTOR_FILE).expect("path"), b"{}");
        let changed = validate_package_bytes(&borrowed);
        assert!(!changed.report.is_valid());
        assert!(changed.report.has(FindingCode::DigestMismatch));
        let large = vec![b' '; MANIFEST_BYTES as usize + 1];
        borrowed.insert(PackagePath::new(MANIFEST_FILE).expect("path"), &large);
        assert!(
            validate_package_bytes(&borrowed)
                .report
                .has(FindingCode::PackageTooLarge)
        );
        let many = (0..=MAX_PACKAGE_FILES)
            .map(|index| {
                (
                    PackagePath::new(format!("file-{index}")).expect("path"),
                    &[][..],
                )
            })
            .collect();
        let oversized = validate_package_bytes(&many);
        assert!(oversized.report.has(FindingCode::TooManyFiles));
        assert_eq!(oversized.report.findings.len(), 1);
    }

    #[test]
    fn an_invalid_arrival_version_fails_closed() {
        let mut report = Report::default();
        check_range_holds_arrival(
            &VersionRange::parse(">=0.1.14, <0.2.0").expect("range"),
            "the table carries ConnectorManifest.terminal_commands",
            "bad",
            FindingCode::ConnectorTableInvalid,
            CONNECTOR_FILE,
            &mut report,
        );
        assert!(report.has(FindingCode::ConnectorTableInvalid));
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.detail.contains("not a version"))
        );
    }

    #[test]
    fn a_missing_directory_is_one_finding() {
        let validated = validate_package_directory(Path::new("/nonexistent/kalareach/package"));
        assert!(validated.package.is_none());
        assert!(validated.report.has(FindingCode::DirectoryUnreadable));
    }

    #[test]
    fn finding_codes_render_as_their_wire_strings() {
        assert_eq!(FindingCode::UnsafePath.as_str(), "unsafe_path");
        assert_eq!(FindingCode::DigestMismatch.as_str(), "digest_mismatch");
    }
}
