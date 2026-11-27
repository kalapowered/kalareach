//! Independent materialisations of one exact version, and the results recorded against them.
//!
//! Section 14: "Tests/reviewer sessions use independent materializations of that exact version, so
//! the original agent can continue without changing their inputs." Independent means what it says:
//! the content is written out of this service's own content-addressed store into a private
//! directory of this service's own, and neither the repository nor the workspace the version came
//! from is touched. The agent whose working tree was captured can keep editing it.
//!
//! # What a result may and may not say
//!
//! A result must not attest that the unmodified version passed when the tested source was changed
//! or cannot be established. So recording one **re-reads the materialisation** and compares it with
//! the version, and settles the record [`crate::binding`] took of it before the command started:
//!
//! * a file outside the declared outputs that is dated after the end of the run the caller
//!   reported — the result says [`TestedSource::Indeterminate`], attests nothing and records no
//!   derived version, whatever else the copy holds. This host takes a later date for a later write,
//!   because it cannot tell which dates the command itself set, so that a stray write after the run
//!   must not become the newest version of the change set, and a command that dates a file of its
//!   own change later records no version either;
//! * identical, and this host saw nothing outside the declared outputs written while the command
//!   ran — the result attests the input version;
//! * identical, but something was written while the command ran and put back, or this host could
//!   not establish that nothing was — the result says [`TestedSource::Indeterminate`] and attests
//!   nothing;
//! * different — the result says [`TestedSource::Indeterminate`] too, since what the directory
//!   holds now is not what the command read, and this host records what it holds as a **derived
//!   version** with its own identity beside it, naming the input version;
//! * unreadable, or holding something this host cannot represent — the result says
//!   [`TestedSource::Indeterminate`] and attests nothing.
//!
//! A result is recorded against the input version, and a derived version is held against deletion
//! for as long as the result that names it is, so retention accounts for both before anything is
//! deleted.
//!
//! What this establishes, said plainly because the difference matters: the content of the copy
//! when the result is recorded is compared with the version, and the copy is bound to the run by
//! the record [`crate::binding`] takes of it before the command starts and after it ends. A run
//! that changed a file, tested the change and put the file back leaves a change time later than
//! the one recorded, and its result attests nothing. That record is what the platform keeps and
//! reports, and the host does not look for what it leaves out; the module documentation of
//! [`crate::binding`] lists those limits. A copy that differs from the version outside the
//! declared outputs, in its paths, its content or an executable bit, or in which a file is no
//! longer the object this host wrote or has another length or another instant of last write (a
//! file written again with the same bytes is one), and that is read completely, is recorded as a
//! derived version by what it holds, which can be the version's own content, and neither the
//! record nor a watcher decides that. The exceptions are the file dated after the end of the run
//! and the copy that cannot be read completely, which record none, and a derived version that
//! cannot be stored, which leaves the result unrecorded. A difference that neither comparison
//! reads, such as another mode bit, an extended attribute or an added empty directory, shows only
//! in the record. What is still not established is what the command read: a command can read
//! anything on the machine, and the copy holds the version's source and nothing else.
//!
//! The grant and the secret rules apply to the re-read as well as to the capture: a run that wrote
//! a credential into its own copy does not get it stored in a derived version.

use std::io::{Read as _, Write as _};

use kr_protocol::changeset::{
    CapturedPath, ChangeSetVersionRecord, ContentOrigin, ExecutionReceipt, MaterialisationPurpose,
    MaterialisationRecord, MaterialisationResult, ObservedPath, OutputReference, PathClass,
    Provenance, SourceConsistency, TestedSource, ToolIdentity, VersionRef,
};
use kr_protocol::ids::{ChangeSetVersion, MaterialisationId};
use kr_protocol::project::{ChangeKind, FilesystemIdentity};
use kr_protocol::scalars::{Nullable, U64};
use kr_transfer::authority::ObjectKind;
use kr_transfer::{AuthorisedDirectory, ObjectPolicy, RelativeName};

use crate::binding::{Bound, RunBinding};
use crate::error::{ChangeSetError, Result};
use crate::grant::{self, GrantDecision};
use crate::service::{ChangeSetService, MATERIALISATIONS_DIRECTORY, decode_stored, encode_stored};
use crate::store::{MaterialisationRow, ResultRow};
use crate::version::Manifest;

/// What a materialisation cannot promise, in this host's own words.
#[must_use]
pub fn limitations() -> Vec<String> {
    vec![
        "this materialisation holds the version's source exactly and nothing else: network \
         services, installed dependencies, secrets and graphical state are external inputs, so an \
         identical source does not promise an identical run"
            .to_owned(),
        "a run that writes in this directory outside the paths its suite declares as output \
         changes what a result about it can attest: this host records the change time of every \
         file and directory before the command starts and again when it has ended, and a result \
         attests the version only when it saw nothing written in between. It sees what the \
         platform records and reports, so a write that the platform does not record, such as a \
         store through a shared mapping on a filesystem that keeps no time for it, a loss of \
         file events that the platform does not announce, or a write after the record was \
         taken, is not shown"
            .to_owned(),
    ]
}

/// Writes one exact version into a private directory of this service's own.
///
/// `admitted` is the authority the request arrived under. The row below is where it is asked,
/// inside the transaction that records the materialisation and before a byte is written.
///
/// # Errors
///
/// Returns whatever `admitted` answers a withdrawn authority with,
/// [`ChangeSetError::UnknownVersion`] when there is no such version, and
/// [`ChangeSetError::StorageUnavailable`] when the directory cannot be written.
pub fn materialise(
    service: &ChangeSetService,
    version: VersionRef,
    purpose: MaterialisationPurpose,
    label: &str,
    admitted: Option<&dyn crate::store::StillAdmitted>,
) -> Result<MaterialisationRecord> {
    materialise_as(
        service,
        MaterialisationId::new(kr_ipc::new_uuid()),
        version,
        purpose,
        label,
        admitted,
    )
}

/// Writes one exact version into a private directory like [`materialise`], under an identifier
/// the caller chose.
///
/// A caller that must be able to find what it allocated after a crash writes the identifier down
/// before it calls, and finds the materialisation, the directory or nothing from that identifier
/// alone ([`release`] and [`discard_unrecorded`]). The directory is made, not opened, so an
/// identifier that was already used is refused.
///
/// # Errors
///
/// As [`materialise`], and [`ChangeSetError::StorageUnavailable`] when the directory for the
/// identifier already exists.
pub fn materialise_as(
    service: &ChangeSetService,
    materialisation_id: MaterialisationId,
    version: VersionRef,
    purpose: MaterialisationPurpose,
    label: &str,
    admitted: Option<&dyn crate::store::StillAdmitted>,
) -> Result<MaterialisationRecord> {
    let record = service.record(version.change_set_id, Some(version.version))?;
    let manifest = service.manifest(version.change_set_id, version.version)?;
    let parent = service
        .root()
        .subdirectory(&RelativeName::parse(MATERIALISATIONS_DIRECTORY)?)?;
    let directory_name = materialisation_id.to_string();
    let name = RelativeName::parse(&directory_name)?;
    // Made, not opened. Creating a directory is exclusive on every platform this runs on: it
    // fails when the name is taken, whatever is at it. That is what establishes that the
    // directory a release later empties is the one this host made, rather than something that
    // happened to be at the name and looked empty at the moment it was checked.
    parent.handle().create_dir(name.as_str()).map_err(|error| {
        ChangeSetError::StorageUnavailable {
            detail: format!(
                "this host makes a materialisation's directory rather than adopting one, and it \
                 could not make this one: {error}"
            )
            .into(),
        }
    })?;
    let directory = parent.subdirectory(&name)?;
    // And empty when it is adopted. Between the create and the open lies one window no call on
    // these platforms closes: there is no "open the directory I just made". What closes the harm
    // is this: a directory substituted in that window would have to hold nothing to be adopted, so
    // everything beneath this name afterwards is this host's own writing and whatever the run it
    // serves puts there, and the release that empties it takes away nothing that was there first.
    // **That window is an accepted limitation of this service**: exclusive creation and
    // this check are what bound it, and closing it would need a create-and-open primitive the
    // platform does not offer.
    if directory
        .handle()
        .entries()
        .map_err(ChangeSetError::storage)?
        .next()
        .is_some()
    {
        return Err(ChangeSetError::StorageUnavailable {
            detail: "the directory this host had just made for a materialisation already holds \
                     something, so it wrote nothing and made no materialisation"
                .into(),
        });
    }
    let identity = directory.recorded()?;
    let created_at_ms = kr_ipc::now_ms();
    let mut held = MaterialisationRecord {
        materialisation_id,
        version,
        content_digest: record.content_digest,
        environment_id: service.environment_id(),
        purpose,
        label: label.to_owned(),
        directory_path: parent.host_path(&name).display().to_string(),
        filesystem_identity: FilesystemIdentity {
            device: U64::new(identity.object.device),
            file_id: U64::new(identity.object.file_id),
        },
        paths_written: U64::new(0),
        unapplied: Vec::new(),
        observed: Vec::new(),
        created_at_ms,
        released_at_ms: Nullable(None),
    };
    // The row goes in **before** a byte is written, and it refuses when the version is no longer
    // there. A directory written first and recorded afterwards is a directory whose version a
    // deletion could take away in between, leaving files nothing accounts for.
    let recorded = service.locked()?.insert_materialisation(
        &MaterialisationRow {
            materialisation_id,
            change_set_id: version.change_set_id,
            version: version.version,
            purpose,
            record: encode_stored(&held)?,
            directory_name: directory_name.clone(),
            identity,
            created_at_ms,
            released_at_ms: None,
        },
        admitted,
    );
    if let Err(error) = recorded {
        // The row is what accounts for this directory. Without one there is nothing to release it
        // later, so the empty directory this host had just made goes now. It holds nothing: not a
        // byte is written until the row is in.
        drop(directory);
        let _ = parent.handle().remove_dir(&directory_name);
        let _ = parent.sync(kr_flush::NameKind::Directory);
        return Err(error);
    }
    let mut written = 0_u64;
    for entry in &manifest.paths {
        match write_path(service, &directory, entry) {
            Ok(observed) => {
                written += 1;
                held.observed.push(observed);
            }
            Err(_) => held.unapplied.push(entry.path.clone()),
        }
    }
    directory.sync(kr_flush::NameKind::File)?;
    held.paths_written = U64::new(written);
    service
        .locked()?
        .set_materialisation_record(materialisation_id, &encode_stored(&held)?)?;
    Ok(held)
}

/// Writes one path into a materialisation, creating the directories above it.
///
/// The bytes are written exactly as the store holds them: nothing translates a line ending,
/// because a captured tree holds content as it was and a materialisation that rewrote it would be
/// a materialisation of something else. The executable bit is the one permission a captured tree
/// carries, and it is set from the version rather than from whatever the platform defaults to.
fn write_path(
    service: &ChangeSetService,
    directory: &AuthorisedDirectory,
    entry: &CapturedPath,
) -> Result<ObservedPath> {
    let bytes = service.objects().get(entry.content_digest)?;
    let name = RelativeName::parse(&entry.path)?;
    let components = name.components();
    let (leaf, parents) =
        components
            .split_last()
            .ok_or_else(|| ChangeSetError::StorageUnavailable {
                detail: "a captured path has no name".into(),
            })?;
    // Each level is created against the authority the level above returned, so nothing depends on
    // a prefix resolved after it was checked.
    let mut here = clone_handle(directory)?;
    for component in parents {
        here = here.create_subdirectory(&RelativeName::parse(component)?)?;
    }
    let leaf_name = RelativeName::parse(leaf)?;
    // A version cannot hold one path twice, so an occupied name here is something this host did
    // not put there. It is reported rather than replaced.
    let mut file = here.create_new(&leaf_name)?;
    file.handle_mut()
        .write_all(&bytes)
        .map_err(ChangeSetError::storage)?;
    file.handle_mut()
        .sync_all()
        .map_err(ChangeSetError::storage)?;
    set_executable(&file, entry.executable)?;
    here.sync(kr_flush::NameKind::File)?;
    // What this host left behind, so a re-read can tell a file nobody touched from one a run
    // rewrote with the same bytes: the object, its length, and when it was last written.
    let identity = file.identity();
    Ok(ObservedPath {
        path: entry.path.clone(),
        device: U64::new(identity.device),
        file_id: U64::new(identity.file_id),
        byte_len: U64::new(bytes.len() as u64),
        written_at_nanos: Nullable(written_at(&file).map(U64::new)),
    })
}

/// Returns when a file was last written, as the platform counts it.
///
/// A whole number of nanoseconds since the epoch, so the value can be recorded and compared
/// later. A platform that will not say answers nothing, and the comparison then rests on the
/// identity and the length alone, which is said where the limit is stated.
pub(crate) fn written_at(file: &kr_transfer::AuthorisedFile) -> Option<u64> {
    let modified = file.handle().metadata().ok()?.modified().ok()?;
    let system: std::time::SystemTime = modified.into_std();
    let since = system.duration_since(std::time::UNIX_EPOCH).ok()?;
    u64::try_from(since.as_nanos()).ok()
}

/// Returns a second authority over the same open directory.
///
/// The handle is duplicated rather than the path reopened, so the walk down a captured path never
/// resolves a name a second time.
fn clone_handle(directory: &AuthorisedDirectory) -> Result<AuthorisedDirectory> {
    let handle = directory
        .handle()
        .try_clone()
        .map_err(ChangeSetError::storage)?;
    Ok(AuthorisedDirectory::from_handle(
        directory.environment_id(),
        handle,
        directory.display_path().to_path_buf(),
    )?)
}

/// Sets or clears the executable bit on a materialised file.
#[cfg(unix)]
fn set_executable(file: &kr_transfer::AuthorisedFile, executable: bool) -> Result<()> {
    use cap_std::fs::PermissionsExt as _;
    if !executable {
        return Ok(());
    }
    let metadata = file.handle().metadata().map_err(ChangeSetError::storage)?;
    let mode = metadata.permissions().mode();
    // Only where the file is already readable and writable by its owner: a captured tree carries
    // one bit, and this adds it rather than replacing the permissions the service's own directory
    // policy set.
    let permissions = cap_std::fs::Permissions::from_mode(mode | 0o100);
    file.handle()
        .set_permissions(permissions)
        .map_err(ChangeSetError::storage)
}

/// Does nothing: this platform has no executable bit on a file.
#[cfg(not(unix))]
fn set_executable(_file: &kr_transfer::AuthorisedFile, _executable: bool) -> Result<()> {
    Ok(())
}

/// What re-reading one materialisation established.
#[derive(Clone, Debug)]
pub enum Reread {
    /// The directory held exactly the version, at exactly the objects this host wrote.
    Unmodified,
    /// It held something else, and this is what, with every byte already in the content store.
    Modified(Manifest),
    /// This host could not establish what it held.
    Indeterminate(String),
}

/// Re-reads one materialisation and says whether it still holds the version.
///
/// Every file is read **once**, with its identity and length compared across its own read, so the
/// digest, the length, the content class and the mode a derived version records all describe the
/// same reading.
///
/// Three things make the source indeterminate rather than merely different: something this host
/// cannot represent in a version, a name or a directory it cannot read, and a path a rule would
/// have kept out that the run put there — because a version that quietly left that path out would
/// say the run used a tree that did not hold it.
///
/// # Errors
///
/// Returns [`ChangeSetError::UnknownMaterialisation`] when there is no such materialisation.
pub fn reread(
    service: &ChangeSetService,
    materialisation_id: MaterialisationId,
) -> Result<(MaterialisationRow, Reread, Vec<ObservedPath>)> {
    let (row, state, observed, _) = reread_with(service, materialisation_id, &Outputs::none())?;
    Ok((row, state, observed))
}

/// Re-reads one materialisation like [`reread`], leaving out the paths a run is declared to write
/// and describing each as a [`DeclaredOutput`]: an [`OutputReference`] and, for a file, the bytes
/// its digest was taken from.
///
/// Every declared path that is there is described, once and in path order, whatever the walk of
/// the source found. A walk ends at the first thing it cannot represent, and a result that
/// listed the outputs the walk had reached by then would list them in the order the directory
/// gave its entries.
///
/// # Errors
///
/// As [`reread`].
pub fn reread_with(
    service: &ChangeSetService,
    materialisation_id: MaterialisationId,
    outputs: &Outputs,
) -> Result<(
    MaterialisationRow,
    Reread,
    Vec<ObservedPath>,
    Vec<DeclaredOutput>,
)> {
    let row = service
        .locked()?
        .materialisation(materialisation_id)?
        .ok_or_else(|| ChangeSetError::UnknownMaterialisation {
            detail: format!("no materialisation {materialisation_id}").into(),
        })?;
    let original = service.manifest(row.change_set_id, row.version)?;
    let record = service.record(row.change_set_id, Some(row.version))?;
    let held: MaterialisationRecord = decode_stored(&row.record)?;
    let parent = service
        .root()
        .subdirectory(&RelativeName::parse(MATERIALISATIONS_DIRECTORY)?)?;
    // Confined to the mount the directory is on: a mount a run grafted into its copy is content
    // the version never held, and this reading refuses to follow it.
    let directory = match parent
        .subdirectory(&RelativeName::parse(&row.directory_name)?)
        .and_then(AuthorisedDirectory::confined_to_one_mount)
    {
        Ok(directory) => directory,
        Err(error) => {
            return Ok((
                row,
                Reread::Indeterminate(format!(
                    "this host could not open the materialisation it made: {error}"
                )),
                Vec::new(),
                Vec::new(),
            ));
        }
    };
    // The directory this host made, on the filesystem it made it on, under whatever device number
    // that filesystem has now. A record that is to be replaced by what the directory is now is.
    match directory.check_recorded(row.identity) {
        Ok(settled) => {
            if let Some((was, now)) = settled.revision() {
                service
                    .locked()?
                    .settle_materialisation(row.materialisation_id, was, now)?;
            }
        }
        // Another object at the name, which is said as that.
        Err(kr_transfer::Escape::IdentityChanged { .. }) => {
            return Ok((
                row,
                Reread::Indeterminate(
                    "the directory at this materialisation's name is not the object this host \
                     made"
                        .to_owned(),
                ),
                Vec::new(),
                Vec::new(),
            ));
        }
        // A read that failed is not an answer about the directory: it may well be the one this host
        // made, and the record is not read as another object.
        Err(error) => {
            return Ok((
                row,
                Reread::Indeterminate(format!(
                    "this host could not read whether the directory at this materialisation's \
                     name is the object it made: {error}"
                )),
                Vec::new(),
                Vec::new(),
            ));
        }
    }
    let mut found = Manifest {
        paths: Vec::new(),
        exclusions: Vec::new(),
        deletions: Vec::new(),
    };
    let mut budget = Budget {
        bytes: kr_protocol::changeset::MAX_CAPTURE_BYTES,
        entries: crate::capture::MAX_WALK_ENTRIES,
    };
    let mut observed = Vec::new();
    let walked = walk(
        service,
        &directory,
        "",
        &original,
        &record.policy.grant,
        &mut found,
        &mut budget,
        &mut observed,
        outputs,
        0,
    )?;
    // The declared outputs are described after the walk and whatever it found: it passes over
    // them, and it ends at the first thing it cannot represent.
    let references = describe_declared(&directory, outputs);
    if let Err(detail) = walked {
        return Ok((row, Reread::Indeterminate(detail), observed, references));
    }
    found.canonicalise();
    if same_content(&original, &found)
        && same_objects(&held.observed, &observed, directory.identity().device)
    {
        Ok((row, Reread::Unmodified, observed, references))
    } else {
        Ok((row, Reread::Modified(found), observed, references))
    }
}

/// The paths a run is declared to write besides the source it was given: build directories and
/// the like.
///
/// A re-read leaves them out of its comparison and records each as one [`OutputReference`], so a
/// run that wrote only there still attests the version it ran against. Everything else keeps the
/// rules it has: a file beside a declared output that the run added is part of the comparison, an
/// ancestor of an output is entered to reach it and its other entries keep every rule, and a
/// declaration that is, or contains, a path of the version is refused before anything runs
/// ([`Outputs::new`]).
#[derive(Clone, Debug, Default)]
pub struct Outputs {
    /// The declared paths, relative and normalised.
    declared: std::collections::BTreeSet<String>,
    /// Every proper ancestor of a declared path.
    ancestors: std::collections::BTreeSet<String>,
}

/// Where the attestation of a result goes on to name the output paths that were declared, which
/// were left out of what the result compares and are recorded as references.
pub const DECLARED_OUTPUTS_NOTE: &str = ". The declared output paths ";

/// The most paths a suite may declare.
pub const MAX_DECLARED_OUTPUTS: usize = kr_protocol::hostinfo::configuration::MAX_SUITE_OUTPUTS;

/// The most bytes of an output file this host reads to digest it; a larger file is recorded as
/// such, with the digest of the part read and its whole length.
pub const MAX_OUTPUT_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// The most entries of an output directory this host lists; a larger directory is recorded as a
/// truncated listing, which is never a reason to call the source indeterminate.
pub const MAX_OUTPUT_ENTRIES: usize = 50_000;

/// The most bytes of paths an output directory's listing holds, so that entries with long names
/// fill it before they fill memory; a listing that reaches it is a truncated listing.
pub const MAX_OUTPUT_LISTING_PATH_BYTES: usize = 16 * 1024 * 1024;

impl Outputs {
    /// No declared output: every path is source.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Checks a suite's declarations against the version it runs on.
    ///
    /// A declaration is a relative path of names this host can carry, with no `.` or `..`, no
    /// empty name and no trailing separator, spelled as the version spells it (the comparison is
    /// exact, with case). No declaration holds another, and no path of the version is a declared
    /// path or lies inside one: an output the version already contains is source, and a run that
    /// writes it has changed the source. A declaration beneath a file of the version is not
    /// refused here: the host cannot make the directory above the output where the version has a
    /// file, so a result about such a suite is always indeterminate.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the declarations, in words for the person who configured them.
    pub fn new(declared: &[String], version: &Manifest) -> std::result::Result<Self, String> {
        if declared.len() > MAX_DECLARED_OUTPUTS {
            return Err(format!(
                "a suite declares at most {MAX_DECLARED_OUTPUTS} output paths, and this one declares {}",
                declared.len()
            ));
        }
        let mut outputs = Self::none();
        for path in declared {
            if path.is_empty() || path.starts_with('/') || path.ends_with('/') {
                return Err(format!(
                    "the output path {} is not a relative path of names",
                    kr_project::git::redact(path)
                ));
            }
            for component in path.split('/') {
                if component == "." || component == ".." || RelativeName::parse(component).is_err()
                {
                    return Err(format!(
                        "the output path {} holds a name this host does not carry",
                        kr_project::git::redact(path)
                    ));
                }
            }
            if !outputs.declared.insert(path.clone()) {
                return Err(format!(
                    "the output path {} is declared twice",
                    kr_project::git::redact(path)
                ));
            }
        }
        let held = |outer: &str, inner: &str| inner.starts_with(&format!("{outer}/"));
        for first in &outputs.declared {
            for second in &outputs.declared {
                if first != second && held(first, second) {
                    return Err(format!(
                        "the output path {} holds the output path {}",
                        kr_project::git::redact(first),
                        kr_project::git::redact(second)
                    ));
                }
            }
            for path in manifest_paths(version) {
                if path == *first || held(first, path) {
                    return Err(format!(
                        "the version holds {}, which is in the output path {}, so a run that \
                         writes there changes the source",
                        kr_project::git::redact(path),
                        kr_project::git::redact(first)
                    ));
                }
            }
            let mut ancestor = String::new();
            let mut names = first.split('/').peekable();
            while let Some(name) = names.next() {
                if names.peek().is_none() {
                    break;
                }
                if !ancestor.is_empty() {
                    ancestor.push('/');
                }
                ancestor.push_str(name);
                outputs.ancestors.insert(ancestor.clone());
            }
        }
        Ok(outputs)
    }

    fn declares(&self, path: &str) -> bool {
        self.declared.contains(path)
    }

    /// The declared paths, relative and normalised, in path order.
    pub(crate) const fn declared(&self) -> &std::collections::BTreeSet<String> {
        &self.declared
    }

    fn reaches(&self, path: &str) -> bool {
        self.ancestors.contains(path)
    }
}

/// The paths of a manifest.
fn manifest_paths(manifest: &Manifest) -> impl Iterator<Item = &str> {
    manifest.paths.iter().map(|entry| entry.path.as_str())
}

/// How much of a re-read's budget is left.
struct Budget {
    bytes: u64,
    entries: usize,
}

/// Returns true when two manifests hold the same paths with the same content and the same mode.
fn same_content(left: &Manifest, right: &Manifest) -> bool {
    if left.paths.len() != right.paths.len() {
        return false;
    }
    left.paths.iter().zip(&right.paths).all(|(a, b)| {
        a.path == b.path && a.content_digest == b.content_digest && a.executable == b.executable
    })
}

/// Returns true when every path is still the object this host wrote, of the same length, last
/// written at the same instant.
///
/// This is what tells a file nobody touched from one a run rewrote with the same bytes: rewriting
/// a file changes the instant the platform records for it, and replacing it changes the object.
/// What it does not catch is a run that restored the object, the length **and** the instant, which
/// takes deliberate work, and a platform that reports no instant at all.
///
/// The object is its number on the device it was recorded under, or on the one the directory has
/// now (`device`), which the directory's own check has just tied to the filesystem it was made on:
/// the record of a directory that was found under another number carries the old number for every
/// file in it. A file found on neither is not the one this host wrote.
fn same_objects(before: &[ObservedPath], after: &[ObservedPath], device: u64) -> bool {
    if before.len() != after.len() {
        return false;
    }
    let mut before: Vec<&ObservedPath> = before.iter().collect();
    let mut after: Vec<&ObservedPath> = after.iter().collect();
    before.sort_by(|a, b| a.path.cmp(&b.path));
    after.sort_by(|a, b| a.path.cmp(&b.path));
    before.iter().zip(&after).all(|(a, b)| {
        a.path == b.path
            && (a.device == b.device || b.device.get() == device)
            && a.file_id == b.file_id
            && a.byte_len == b.byte_len
            && a.written_at_nanos == b.written_at_nanos
    })
}

/// Reads every file beneath one materialisation into a manifest, storing each one as it goes.
///
/// The outer `Result` is a failure of this host; the inner one names something that makes the
/// tested source indeterminate rather than merely different.
#[allow(clippy::too_many_arguments)]
fn walk(
    service: &ChangeSetService,
    directory: &AuthorisedDirectory,
    prefix: &str,
    original: &Manifest,
    grant: &kr_protocol::changeset::FileGrant,
    found: &mut Manifest,
    budget: &mut Budget,
    observed: &mut Vec<ObservedPath>,
    outputs: &Outputs,
    depth: usize,
) -> Result<std::result::Result<(), String>> {
    if depth >= crate::capture::MAX_WALK_DEPTH {
        return Ok(Err(format!(
            "this materialisation is more than {} levels deep, which is deeper than this host \
             reads",
            crate::capture::MAX_WALK_DEPTH
        )));
    }
    let entries = match directory.handle().entries() {
        Ok(entries) => entries,
        Err(error) => {
            return Ok(Err(format!("a directory could not be listed: {error}")));
        }
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return Ok(Err("a directory entry could not be read".to_owned()));
        };
        let Ok(component) = entry.file_name().into_string() else {
            return Ok(Err(
                "a name beneath this materialisation is not readable as text".to_owned(),
            ));
        };
        let path = if prefix.is_empty() {
            component.clone()
        } else {
            format!("{prefix}/{component}")
        };
        let Ok(name) = RelativeName::parse(&component) else {
            return Ok(Err(format!(
                "a name beneath this materialisation is one this host cannot carry: {}",
                kr_project::git::redact(&component)
            )));
        };
        // A declared output is matched by its name before anything else is asked of it: a link,
        // a great number of entries or a name a rule keeps out is exactly what build output
        // trips, and none of them is a reason to doubt the source. It is described by
        // `describe_declared`, once the walk is over.
        if outputs.declares(&path) {
            continue;
        }
        // What kind of thing it is is decided **before** the grant, so an unsupported object at a
        // name a rule would have kept out is still seen. A version that left it out quietly would
        // say the run used a tree that did not hold it.
        let kind = match directory.probe(&name) {
            Ok(kind) => kind,
            Err(error) => {
                return Ok(Err(format!("a name could not be examined: {error}")));
            }
        };
        if !matches!(kind, ObjectKind::Directory | ObjectKind::File) {
            return Ok(Err(format!(
                "this materialisation holds {} at {}, which this host cannot represent in a \
                 version, so what was tested cannot be established",
                match kind {
                    ObjectKind::Link => "a link",
                    _ => "something that is not file content",
                },
                kr_project::git::redact(&path)
            )));
        }
        if budget.entries == 0 {
            return Ok(Err(format!(
                "this materialisation holds more than {} entries, which is more than this host \
                 reads back",
                crate::capture::MAX_WALK_ENTRIES
            )));
        }
        budget.entries -= 1;
        if kind == ObjectKind::Directory {
            // The ancestor of an output is entered to reach it, whatever a rule says of its name;
            // everything else beside the output keeps every rule.
            if !outputs.reaches(&path) && !crate::grant::may_traverse(grant, &path) {
                // A directory a rule keeps out is one a capture of this change set would not have
                // read either, and something under it is an input this host cannot account for.
                return Ok(Err(format!(
                    "this materialisation holds {}, which a capture of this change set would not \
                     read, so what was tested cannot be established",
                    kr_project::git::redact(&path)
                )));
            }
            let Ok(child) = directory.subdirectory(&name) else {
                return Ok(Err(format!(
                    "a directory beneath this materialisation could not be opened: {}",
                    kr_project::git::redact(&path)
                )));
            };
            if let Err(detail) = walk(
                service,
                &child,
                &path,
                original,
                grant,
                found,
                budget,
                observed,
                outputs,
                depth + 1,
            )? {
                return Ok(Err(detail));
            }
            continue;
        }
        // A file a rule keeps out is a source input this host may not read and may not store, and
        // one that is there is an input a result cannot account for.
        if let GrantDecision::Refused(_) = grant::decide(grant, &path) {
            return Ok(Err(format!(
                "this materialisation holds {}, which a capture of this change set would not \
                 read, so what was tested cannot be established",
                kr_project::git::redact(&path)
            )));
        }
        let mut file = match directory.open_read(&name, ObjectPolicy::ReadableFile) {
            Ok(file) => file,
            Err(error) => {
                return Ok(Err(format!("a file could not be opened: {error}")));
            }
        };
        let identity = file.identity();
        let before_len = file.byte_len();
        let before_written = written_at(&file);
        let executable = is_executable(&file);
        let mut bytes = Vec::new();
        let mut bounded = file
            .handle_mut()
            .take(crate::capture::MAX_CAPTURE_FILE_BYTES + 1);
        if let Err(error) = bounded.read_to_end(&mut bytes) {
            return Ok(Err(format!("a file could not be read: {error}")));
        }
        if bytes.len() as u64 > crate::capture::MAX_CAPTURE_FILE_BYTES {
            return Ok(Err(format!(
                "a file beneath this materialisation is larger than the {} bytes this host reads",
                crate::capture::MAX_CAPTURE_FILE_BYTES
            )));
        }
        // The same open handle is asked again, so a file that changed while this host was reading
        // it makes the source indeterminate rather than producing a mixed reading.
        match file.revalidate() {
            Ok(after_len)
                if file.identity() == identity
                    && after_len == before_len
                    && after_len == bytes.len() as u64
                    && written_at(&file) == before_written => {}
            Ok(_) => {
                return Ok(Err(format!(
                    "{} changed while this host was reading it, so what was tested cannot be \
                     established",
                    kr_project::git::redact(&path)
                )));
            }
            Err(error) => {
                return Ok(Err(format!("a file could not be read back: {error}")));
            }
        }
        budget.bytes = match budget.bytes.checked_sub(bytes.len() as u64) {
            Some(left) => left,
            None => {
                return Ok(Err(format!(
                    "this materialisation holds more than {} bytes, which is more than this host \
                     reads back",
                    kr_protocol::changeset::MAX_CAPTURE_BYTES
                )));
            }
        };
        let previous = original.path(&path);
        // A path the input version **deleted** that this materialisation holds again is a path put
        // back, not a file out of nowhere: what the base held for it travels with the deletion, so
        // the derived version records the same base and a later revert still has somewhere to go.
        let restored = previous
            .is_none()
            .then(|| {
                original
                    .deletions
                    .iter()
                    .find(|deleted| deleted.path == path)
            })
            .flatten();
        // Stored from the one reading this walk made, so the digest, the length, the content class
        // and the mode all describe the same bytes.
        let digest = service.objects().put(&bytes)?;
        observed.push(ObservedPath {
            path: path.clone(),
            device: U64::new(identity.device),
            file_id: U64::new(identity.file_id),
            byte_len: U64::new(bytes.len() as u64),
            written_at_nanos: Nullable(before_written.map(U64::new)),
        });
        found.paths.push(CapturedPath {
            content_digest: digest,
            byte_len: U64::new(bytes.len() as u64),
            executable,
            content: crate::capture::classify_content(&bytes),
            origin: ContentOrigin::WorkingTree,
            // The class is recomputed against the input version: a path whose content **or mode**
            // differs is a change of this derived version, one that matches both keeps what it
            // was, and one the run added is untracked.
            class: match previous {
                Some(entry) if entry.content_digest == digest && entry.executable == executable => {
                    entry.class
                }
                Some(_) => PathClass::DirtyFile,
                // A path the input version deleted and this reading holds is tracked work again,
                // not an untracked addition.
                None if restored.is_some() => PathClass::DirtyFile,
                None => PathClass::UntrackedFile,
            },
            change: ChangeKind::Present,
            base_object_id: previous.map_or_else(
                || Nullable(restored.and_then(|deleted| deleted.base_object_id.clone())),
                |entry| entry.base_object_id.clone(),
            ),
            base_mode: previous.map_or_else(
                || Nullable(restored.and_then(|deleted| deleted.base_mode.clone())),
                |entry| entry.base_mode.clone(),
            ),
            path,
        });
    }
    // A path the version held that the run removed is a deletion of the derived version, named
    // rather than silently absent, and the input version's own exclusions that still apply are
    // carried forward so a reader of the derived version sees the same rules.
    if prefix.is_empty() {
        let here: std::collections::BTreeSet<&str> = found
            .paths
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        for entry in &original.paths {
            if !here.contains(entry.path.as_str()) {
                found.deletions.push(crate::version::DeletedPath {
                    path: entry.path.clone(),
                    base_object_id: entry.base_object_id.0.clone(),
                    base_mode: entry.base_mode.0.clone(),
                    // This host reads a directory here, not a repository, so it has nothing to
                    // read the base object out of. The object identifier and its mode travel with
                    // the deletion, and a revert of this derived version reads the object from
                    // the destination's own repository or refuses.
                    content_digest: None,
                });
            }
        }
        // Every exclusion the input version carries that is still true of this reading: the rules
        // a caller cannot select past were applied here too, and a path neither tree holds is
        // still one neither tree holds.
        for exclusion in &original.exclusions {
            if !here.contains(exclusion.path.as_str()) {
                found.exclusions.push(exclusion.clone());
            }
        }
        // And the deletions, with what the base holds for each, so a derived version can be
        // reverted exactly as the version it came from can. A path the run put back is not one of
        // them any more.
        for deleted in &original.deletions {
            if !here.contains(deleted.path.as_str()) {
                found.deletions.push(deleted.clone());
            }
        }
    }
    Ok(Ok(()))
}

/// What the re-read read of one declared output.
#[derive(Clone, Debug)]
pub struct DeclaredOutput {
    /// What the result records about it.
    pub reference: OutputReference,
    /// What a file's reading left, for a caller that reads reports: for a file whose opening shows
    /// a documented report format, the bytes the reference's digest was taken from, kept whole for
    /// a file of at most [`MAX_REPORT_FILE_BYTES`] while the run's kept bytes stay within
    /// [`MAX_REPORT_BYTES_PER_RUN`], and otherwise only the first [`OPENING_BYTES`] of it. Nothing
    /// for an output that shows no such format, or that is not a file this host could read.
    pub contents: Option<FileContents>,
}

/// The bytes of a declared file that a re-read kept.
#[derive(Clone, Debug)]
pub struct FileContents {
    /// The whole file, or its opening when `complete` is false.
    pub bytes: Vec<u8>,
    /// Whether `bytes` is the whole file, the one the reference's digest covers.
    pub complete: bool,
}

/// The largest declared file whose bytes a re-read keeps whole for a reader of reports.
pub const MAX_REPORT_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// The most bytes of report files a re-read keeps whole in one run. A report that would pass it
/// keeps its opening only, so a suite that declares sixteen large reports does not hold them all.
pub const MAX_REPORT_BYTES_PER_RUN: u64 = 32 * 1024 * 1024;

/// How much of the start of a declared file a re-read keeps when it keeps the file's opening only.
pub const OPENING_BYTES: usize = 64 * 1024;

/// Describes every declared output of a materialisation that is there.
///
/// Each is found through handles that follow no link and stay on the mount the directory is
/// confined to, one component at a time from the copy's root, so an output whose parent is a link,
/// a file or something mounted over is not one this host reads. The outputs come in path order,
/// and the bytes a run may keep are spent in that order, so which file keeps its bytes does not
/// depend on how a directory lists its entries. A declared path that is not there has nothing to
/// describe.
fn describe_declared(directory: &AuthorisedDirectory, outputs: &Outputs) -> Vec<DeclaredOutput> {
    let mut described = Vec::new();
    let mut spent = 0_u64;
    for path in outputs.declared() {
        let (parent, leaf) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
        let Ok(leaf_name) = RelativeName::parse(leaf) else {
            continue;
        };
        let opened;
        let holder = if parent.is_empty() {
            directory
        } else {
            let Ok(parent_name) = RelativeName::parse(parent) else {
                continue;
            };
            match directory.subdirectory(&parent_name) {
                Ok(parent) => {
                    opened = parent;
                    &opened
                }
                Err(_) => continue,
            }
        };
        if let Some(output) = describe_output(holder, &leaf_name, path, &mut spent) {
            described.push(output);
        }
    }
    described
}

/// What one declared output holds, as a reference and never as a failure, or nothing when it is
/// not there.
///
/// A file is digested up to [`MAX_OUTPUT_FILE_BYTES`]; a directory is listed (path, length and
/// instant last written of every entry beneath it, links included and never followed) up to
/// [`MAX_OUTPUT_ENTRIES`], and its reference digests that sorted listing; a link, or anything
/// that is not a file or a directory, is recorded as what it is. Nothing here enters the content
/// store. The reference of a directory carries the sum of the lengths it listed. A file's bytes
/// are kept as [`DeclaredOutput::contents`] says, and `spent` counts what has been kept whole.
fn describe_output(
    directory: &AuthorisedDirectory,
    name: &RelativeName,
    path: &str,
    spent: &mut u64,
) -> Option<DeclaredOutput> {
    let reference = |kind: &str, bytes: &[u8], byte_len: u64| OutputReference {
        label: path.to_owned(),
        digest: crate::objects::digest_of(bytes),
        byte_len: U64::new(byte_len),
        kind: kind.to_owned(),
    };
    let without_contents = |reference| DeclaredOutput {
        reference,
        contents: None,
    };
    Some(match directory.probe(name) {
        Err(kr_transfer::Escape::NotFound { .. }) => return None,
        Ok(ObjectKind::File) => match directory.open_read(name, ObjectPolicy::ReadableFile) {
            Ok(mut file) => {
                let length = file.byte_len();
                let mut head = Vec::new();
                let mut bounded = file.handle_mut().take(MAX_OUTPUT_FILE_BYTES);
                if bounded.read_to_end(&mut head).is_err() {
                    return Some(without_contents(reference(
                        "unreadable output",
                        b"",
                        length,
                    )));
                }
                let kind = if length > MAX_OUTPUT_FILE_BYTES {
                    "file over the byte bound"
                } else {
                    "file"
                };
                let described = reference(kind, &head, length);
                // The bytes are the ones the digest covers, so what a reader of them parses is
                // what the result records. Only a file whose opening shows a documented format is
                // kept, and only that file spends the run's budget; any other is read for its
                // digest and let go. A file kept by its opening is copied out, so that the buffer
                // it was read into goes with the read.
                let read = head.len() as u64;
                let contents = if crate::report::recognise(&head).is_none() {
                    None
                } else if read <= MAX_REPORT_FILE_BYTES
                    && spent.saturating_add(read) <= MAX_REPORT_BYTES_PER_RUN
                    && read == length
                {
                    *spent += read;
                    head.shrink_to_fit();
                    Some(FileContents {
                        bytes: head,
                        complete: true,
                    })
                } else {
                    Some(FileContents {
                        bytes: head[..head.len().min(OPENING_BYTES)].to_vec(),
                        complete: false,
                    })
                };
                DeclaredOutput {
                    reference: described,
                    contents,
                }
            }
            Err(_) => without_contents(reference("unreadable output", b"", 0)),
        },
        Ok(ObjectKind::Directory) => match directory.subdirectory(name) {
            Ok(child) => {
                let mut listing = OutputListing::default();
                let complete = list_output(&child, "", &mut listing, 0);
                listing.entries.sort();
                let mut text = String::new();
                let mut total = 0_u64;
                for entry in &listing.entries {
                    total = total.saturating_add(entry.length);
                    text.push_str(&format!(
                        "{}\t{}\t{}\t{}\n",
                        entry.kind,
                        entry.path,
                        entry.length,
                        entry
                            .written_at_nanos
                            .map_or_else(|| "-".to_owned(), |nanos| nanos.to_string())
                    ));
                }
                let kind = if complete {
                    "directory listing"
                } else {
                    "truncated directory listing"
                };
                without_contents(reference(kind, text.as_bytes(), total))
            }
            Err(_) => without_contents(reference("unreadable output", b"", 0)),
        },
        Ok(ObjectKind::Link) => without_contents(reference("link", b"", 0)),
        Ok(_) => without_contents(reference("not a file or a directory", b"", 0)),
        Err(_) => without_contents(reference("unreadable output", b"", 0)),
    })
}

/// One entry of an output directory's listing.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Listed {
    path: String,
    kind: &'static str,
    length: u64,
    written_at_nanos: Option<u64>,
}

/// What a directory output's listing holds so far.
#[derive(Default)]
struct OutputListing {
    entries: Vec<Listed>,
    /// The bytes of the paths in `entries`.
    path_bytes: usize,
}

/// Adds one entry to a listing unless the listing is full, by entries or by the bytes of its
/// paths. The bound holds before every append, an entry that could not be read included.
fn push_listed(listing: &mut OutputListing, entry: Listed) -> bool {
    let bytes = listing.path_bytes.saturating_add(entry.path.len());
    if listing.entries.len() >= MAX_OUTPUT_ENTRIES || bytes > MAX_OUTPUT_LISTING_PATH_BYTES {
        return false;
    }
    listing.path_bytes = bytes;
    listing.entries.push(entry);
    true
}

/// A listing entry for something this host could not read.
fn unreadable(path: String) -> Listed {
    Listed {
        path,
        kind: "unreadable",
        length: 0,
        written_at_nanos: None,
    }
}

/// Lists every entry beneath `directory` into `listed`, descending into real directories only:
/// each is opened without following a link and on the mount `directory` is confined to, so a
/// directory replaced by a link, or mounted over, is an entry and never a way out. Answers false
/// when the listing stopped at a bound.
fn list_output(
    directory: &AuthorisedDirectory,
    prefix: &str,
    listed: &mut OutputListing,
    depth: usize,
) -> bool {
    if depth >= crate::capture::MAX_WALK_DEPTH {
        return false;
    }
    let Ok(entries) = directory.handle().entries() else {
        return push_listed(listed, unreadable(prefix.to_owned()));
    };
    let mut complete = true;
    for entry in entries {
        let Ok(entry) = entry else {
            if !push_listed(listed, unreadable(format!("{prefix}/?"))) {
                return false;
            }
            continue;
        };
        // The text of the path is for the listing; a directory is opened by the name it has, so a
        // name that is not text is an entry that is not entered, and two names that read alike
        // are never opened as one.
        let name = entry.file_name().to_string_lossy().into_owned();
        let exact_name = entry.file_name().into_string().ok();
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let Ok(metadata) = directory.handle().symlink_metadata(entry.file_name()) else {
            if !push_listed(listed, unreadable(path)) {
                return false;
            }
            continue;
        };
        let written = metadata
            .modified()
            .ok()
            .and_then(|at| at.into_std().duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|since| u64::try_from(since.as_nanos()).ok());
        let file_type = metadata.file_type();
        if file_type.is_dir() {
            let directory_entry = Listed {
                path: path.clone(),
                kind: "directory",
                length: 0,
                written_at_nanos: written,
            };
            if !push_listed(listed, directory_entry) {
                return false;
            }
            // A name this host does not carry (or that is not text), a link put in the directory's
            // place, and a mount are each an entry that is not entered.
            let child = exact_name
                .as_deref()
                .and_then(|name| RelativeName::parse(name).ok())
                .and_then(|name| directory.subdirectory(&name).ok());
            match child {
                Some(child) => {
                    if !list_output(&child, &path, listed, depth + 1) {
                        complete = false;
                    }
                }
                None => {
                    if !push_listed(listed, unreadable(format!("{path}/?"))) {
                        return false;
                    }
                }
            }
        } else {
            let other = Listed {
                path,
                kind: if file_type.is_symlink() {
                    "link"
                } else if file_type.is_file() {
                    "file"
                } else {
                    "other"
                },
                length: if file_type.is_file() {
                    metadata.len()
                } else {
                    0
                },
                written_at_nanos: written,
            };
            if !push_listed(listed, other) {
                return false;
            }
        }
    }
    complete
}

/// Returns true when a materialised file is executable.
#[cfg(unix)]
fn is_executable(file: &kr_transfer::AuthorisedFile) -> bool {
    use cap_std::fs::PermissionsExt as _;
    file.handle()
        .metadata()
        .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
}

/// Returns false: this platform has no executable bit on a file.
#[cfg(not(unix))]
fn is_executable(_file: &kr_transfer::AuthorisedFile) -> bool {
    false
}

/// What a caller says about one run against one materialisation.
#[derive(Clone, Debug)]
pub struct RunReport {
    /// The command that was executed.
    pub command: String,
    /// The profile it was executed under.
    pub profile: String,
    /// Which tool produced it.
    pub tool: ToolIdentity,
    /// What the execution did.
    pub receipt: ExecutionReceipt,
    /// What it produced.
    pub outputs: Vec<OutputReference>,
}

/// What recording a result left, for a caller that reads what the run wrote.
#[derive(Clone, Debug)]
pub struct Recorded {
    /// The result, as it was recorded.
    pub result: MaterialisationResult,
    /// What the re-read read of each declared output that was there, in path order: the same
    /// reading the result's references were taken from.
    pub declared: Vec<DeclaredOutput>,
}

/// Records one result against one materialisation, after establishing what was tested.
///
/// The run is declared to write `outputs`: those paths are left out of the comparison with the
/// version, and the result records a reference to each beside the outputs the report names.
/// `binding` is the record of the copy taken before the command started ([`crate::binding`]): a
/// result attests the version only when the copy still holds exactly the version **and** this host
/// saw nothing outside the outputs written while the command ran.
///
/// # Errors
///
/// Returns [`ChangeSetError::UnknownMaterialisation`] when there is no such materialisation.
pub fn record_result(
    service: &ChangeSetService,
    materialisation_id: MaterialisationId,
    report: &RunReport,
    outputs: &Outputs,
    binding: &RunBinding,
) -> Result<Recorded> {
    let (row, state, observed, declared) = reread_with(service, materialisation_id, outputs)?;
    let input_version = VersionRef {
        change_set_id: row.change_set_id,
        version: row.version,
    };
    let record = service.record(row.change_set_id, Some(row.version))?;
    // Evidence this host can check against the caller's own report: a file dated after the run
    // ended is taken for a write after it, since the host cannot tell which dates the command set,
    // so a result about that copy would be about something else.
    let written_after =
        latest_write(&observed).is_some_and(|written| written > report.receipt.ended_at_ms.get());
    let (tested_source, tested_version, derived, attestation) = match state {
        _ if written_after => (
            TestedSource::Indeterminate,
            None,
            None,
            "something wrote into this materialisation after the run the caller reported had \
             ended, so this host cannot establish what the run read and this result attests no \
             version"
                .to_owned(),
        ),
        Reread::Unmodified => match binding.settle(service, materialisation_id) {
            Bound::Undisturbed => (
                TestedSource::UnmodifiedVersion,
                Some(input_version),
                None,
                "this materialisation still held exactly the version that was written into it: the \
                 same paths, the same content, the same modes, and every file still the object this \
                 host wrote, of the same length, last written at the same instant. This host also \
                 recorded the change time of every file and directory of it before the command \
                 started and again when it had ended, and saw nothing outside the declared outputs \
                 written in between, as far as the platform records and reports it. That binds the \
                 result to the run within the limits the automation document states; it does \
                 not say what the command read, which can be anything on the machine"
                    .to_owned(),
            ),
            Bound::Disturbed(what) => (
                TestedSource::Indeterminate,
                None,
                None,
                format!(
                    "this materialisation holds exactly the version now, but something was written \
                     in it while the command ran ({what}) and put back, so this result attests no \
                     version: the command may have read what was written"
                ),
            ),
            Bound::Unestablished(why) => (
                TestedSource::Indeterminate,
                None,
                None,
                format!(
                    "this materialisation holds exactly the version now, but this host could not \
                     establish that nothing was written in it while the command ran, so this \
                     result attests no version: {why}"
                ),
            ),
        },
        Reread::Modified(found) => {
            let derived = derive_from(service, &record, &found, materialisation_id)?;
            (
                // What the directory holds now is not what the run read: a run that changed a
                // file, tested the change and put the file back would be attested against a
                // version it never used. So the source is indeterminate and the reading is
                // recorded beside it as a derived output version, which is what section 14 asks
                // for when a materialisation is modified.
                TestedSource::Indeterminate,
                None,
                Some(VersionRef {
                    change_set_id: derived.change_set_id,
                    version: derived.version,
                }),
                format!(
                    "this materialisation was changed while it was in use, so this result attests \
                     no version at all: it says nothing about version {}, and it does not say \
                     that version {} is what the run read either. Version {} is what the \
                     directory held when the result was recorded, read and stored then, and \
                     which of them a command actually read is not something this host can show",
                    row.version.get(),
                    derived.version.get(),
                    derived.version.get()
                ),
            )
        }
        Reread::Indeterminate(detail) => (
            TestedSource::Indeterminate,
            None,
            None,
            format!(
                "this host could not establish what was tested, so this result attests no \
                 version: {detail}"
            ),
        ),
    };
    let attestation = if declared.is_empty() {
        attestation
    } else {
        format!(
            "{attestation}{DECLARED_OUTPUTS_NOTE}{} were left out of that comparison and are \
             recorded as references",
            declared
                .iter()
                .map(|output| output.reference.label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let result = MaterialisationResult {
        materialisation_id,
        input_version,
        tested_source,
        tested_version: Nullable(tested_version),
        derived_output_version: Nullable(derived),
        command: report.command.clone(),
        profile: report.profile.clone(),
        environment_id: service.environment_id(),
        tool: report.tool.clone(),
        receipt: report.receipt.clone(),
        outputs: report
            .outputs
            .iter()
            .cloned()
            .chain(declared.iter().map(|output| output.reference.clone()))
            .collect(),
        attestation,
        recorded_at_ms: kr_ipc::now_ms(),
    };
    service.locked()?.insert_result(&ResultRow {
        materialisation_id,
        input_change_set_id: input_version.change_set_id,
        input_version: input_version.version,
        tested_source,
        tested_version: tested_version
            .map(|reference| (reference.change_set_id, reference.version)),
        derived_output_version: derived
            .map(|reference| (reference.change_set_id, reference.version)),
        record: encode_stored(&result)?,
        recorded_at_ms: result.recorded_at_ms,
    })?;
    Ok(Recorded { result, declared })
}

/// Returns the latest instant anything beneath one materialisation was written, in milliseconds.
///
/// Read from the observations the re-read itself made, which are the same objects it read. A
/// platform that reports no instant contributes nothing, and the rule that uses this then decides
/// nothing either, which is said where the limit is stated.
fn latest_write(observed: &[ObservedPath]) -> Option<u64> {
    observed
        .iter()
        .filter_map(|observed| {
            observed
                .written_at_nanos
                .0
                .map(|value| value.get() / 1_000_000)
        })
        .max()
}

/// Records the version a changed materialisation actually held.
///
/// The manifest is the one the walk built, whose every byte it already put in the content store,
/// so nothing is read a second time and no field can come to describe different bytes from the
/// digest beside it.
fn derive_from(
    service: &ChangeSetService,
    from: &ChangeSetVersionRecord,
    found: &Manifest,
    materialisation_id: MaterialisationId,
) -> Result<ChangeSetVersionRecord> {
    let provenance = Provenance {
        actor_id: from.provenance.actor_id.clone(),
        method: "changeset.materialize".to_owned(),
        session_id: from.provenance.session_id,
        workflow_run_id: from.provenance.workflow_run_id,
        derived_from: Nullable(Some(VersionRef {
            change_set_id: from.change_set_id,
            version: from.version,
        })),
        derivation: format!(
            "materialisation {materialisation_id} was changed while it was in use, and this is \
             what it held"
        ),
        note: String::new(),
    };
    service.derive(
        from,
        found,
        provenance,
        // Read file by file from a live directory, whatever the input version's own class was: a
        // version's consistency is a fact about how **it** was read.
        SourceConsistency::PerFileCapture,
        "this version was read from a materialisation, one file at a time, rather than from a \
         working tree or a commit; it is a record of what that directory held when the result was \
         recorded"
            .to_owned(),
        // Recording a result is not one of the methods the daemon serves: it is reached from
        // inside this host, by the code that ran the command, and there is no admitted request
        // whose authority could be asked for. The method that does reach it carries its own.
        None,
    )
}

/// Takes away the empty directory a materialisation made before its record was written, when a
/// stop between the two left it.
///
/// A materialisation made under an identifier the caller chose is found again from that
/// identifier: [`release`] takes it away when it has a record, and this takes away what the stop
/// left when it has none. A directory with something in it is not removed, since nothing is
/// written into one before its record is.
///
/// # Errors
///
/// Returns [`ChangeSetError::StorageUnavailable`] when the directory could not be taken away.
pub fn discard_unrecorded(
    service: &ChangeSetService,
    materialisation_id: MaterialisationId,
) -> Result<()> {
    if service
        .locked()?
        .materialisation(materialisation_id)?
        .is_some()
    {
        return Ok(());
    }
    let parent = service
        .root()
        .subdirectory(&RelativeName::parse(MATERIALISATIONS_DIRECTORY)?)?;
    let name = materialisation_id.to_string();
    match parent.handle().remove_dir(&name) {
        Ok(()) => Ok(parent.sync(kr_flush::NameKind::Directory)?),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(ChangeSetError::storage(error)),
    }
}

/// Takes one materialisation's directory away and records that it is released.
///
/// Until this is called the materialisation is something a deletion of its version has to account
/// for, which is what [`ChangeSetService::holders`] reports.
///
/// The removal goes **through the handle** this host opened and checked the identity of: every
/// level is listed and emptied through its own open directory, and each name is taken away by the
/// parent that holds it. A directory somebody substituted at the materialisation's own name is
/// therefore not reached at all, rather than being emptied by a removal that resolved the name a
/// second time. A removal this host could not finish is a failure: the materialisation goes on
/// holding its version rather than losing that protection without its contents being gone.
///
/// What this does remove is **everything beneath that verified root**, including whatever the run
/// put there, because that is what releasing a materialisation means: the directory is one this
/// host made for one run and the run's output lives in it. It does not check each descendant
/// against a record of what this host wrote, so a directory a same-account writer substituted
/// *inside* the materialisation goes with it. That writer could have emptied it themselves; the
/// stronger rule the profile's own temporary directories carry is for a case where
/// this host cannot say it created the directory at all, and here it can.
///
/// # Errors
///
/// Returns [`ChangeSetError::UnknownMaterialisation`] when there is no such materialisation, and
/// [`ChangeSetError::StorageUnavailable`] when the directory could not be taken away.
pub fn release(
    service: &ChangeSetService,
    materialisation_id: MaterialisationId,
) -> Result<MaterialisationRecord> {
    let row = service
        .locked()?
        .materialisation(materialisation_id)?
        .ok_or_else(|| ChangeSetError::UnknownMaterialisation {
            detail: format!("no materialisation {materialisation_id}").into(),
        })?;
    let parent = service
        .root()
        .subdirectory(&RelativeName::parse(MATERIALISATIONS_DIRECTORY)?)?;
    let name = RelativeName::parse(&row.directory_name)?;
    match parent.subdirectory(&name) {
        Ok(directory) => {
            // Its record takes what the directory is now before anything is removed: a removal
            // that stops part way leaves a record that names the filesystem the directory was
            // found on, so a retry cannot take another filesystem's directory for it.
            match directory.check_recorded(row.identity) {
                Ok(settled) => {
                    if let Some((was, now)) = settled.revision() {
                        service
                            .locked()?
                            .settle_materialisation(materialisation_id, was, now)?;
                    }
                }
                Err(kr_transfer::Escape::IdentityChanged { .. }) => {
                    return Err(ChangeSetError::StorageUnavailable {
                        detail: "the directory at this materialisation's name is not the object \
                                 this host made, so nothing was removed and nothing is recorded \
                                 as released"
                            .into(),
                    });
                }
                // A read that failed says nothing about which object is there. Nothing is removed
                // on it either, and the record stays as it was.
                Err(error) => {
                    return Err(ChangeSetError::StorageUnavailable {
                        detail: format!(
                            "this host could not read whether the directory at this \
                             materialisation's name is the object it made ({error}), so nothing \
                             was removed and nothing is recorded as released"
                        )
                        .into(),
                    });
                }
            }
            // The identity is what establishes it, together with the two things the creation
            // established: the name was **made** rather than opened, and what the open reached
            // was **empty**. Everything beneath it is therefore this host's own writing and
            // whatever the run it served put there. Nothing is asked about the content, because a
            // run that rewrote, replaced or removed a file this host wrote is the ordinary case a
            // materialisation exists for. A run can have taken the owner's right to change a
            // directory away (a read-only tree is what some toolchains leave), and that is given
            // back to this host's own directories before they are emptied.
            let directory = directory.confined_to_one_mount()?;
            make_removable(&directory);
            // The project's removal for a directory it made: it stays on the directory's own
            // mount, enters each level without following a link, takes names this host would not
            // accept as input, and removes the name only once what it holds is gone.
            parent.remove_tree(&name, directory)?;
            parent.sync(kr_flush::NameKind::Directory)?;
        }
        // A plain absence is a release that already happened. Anything else is a failure: this
        // host does not record a release it could not establish.
        Err(kr_transfer::Escape::NotFound { .. }) => {}
        Err(error) => return Err(error.into()),
    }
    let mut record: MaterialisationRecord = decode_stored(&row.record)?;
    let now = kr_ipc::now_ms();
    record.released_at_ms = Nullable(Some(now));
    service
        .locked()?
        .release_materialisation(materialisation_id, &encode_stored(&record)?, now)?;
    Ok(record)
}

/// Gives the owner back the right to change every directory of a materialisation, through
/// descriptors this host opens beneath it: a run can leave a tree read-only, and a removal cannot
/// take a name out of a directory its owner cannot write.
///
/// Every name the tree holds is reached, whatever it is called: each directory is opened without
/// following a link, from the descriptor of the directory above it, and is entered only when it is
/// on the mount of the copy's root, compared as the project's authority compares one (a mount of
/// the same filesystem is another mount, and nothing in it is touched). The root's own mode is
/// given back through the library's handle, which needs no right to search the directory. Only
/// this host's own directories change. A directory below the root whose owner cannot read it, or
/// that another account owns, cannot be changed, so it is left as it is, and the removal that
/// follows takes it away only if this account's rights over it and over what it holds allow that,
/// and otherwise fails and says why.
#[cfg(unix)]
fn make_removable(directory: &AuthorisedDirectory) {
    use cap_std::fs::Dir;
    use kr_protocol::ids::EnvironmentId;
    use kr_transfer::authority::MountId;
    use rustix::fd::OwnedFd;
    use rustix::fs::{AtFlags, FileType, Mode, OFlags, fchmod, openat, statat};

    /// The mount a directory was resolved through, as the project's authority names it.
    fn mount_of(environment: EnvironmentId, descriptor: &OwnedFd) -> Option<MountId> {
        let held = Dir::from_std_file(std::fs::File::from(descriptor.try_clone().ok()?));
        AuthorisedDirectory::from_handle(environment, held, std::path::PathBuf::new())
            .ok()?
            .confined_to_one_mount()
            .ok()?
            .mount()
    }

    fn repair(environment: EnvironmentId, directory: &OwnedFd, mount: MountId, depth: usize) {
        let _ = fchmod(directory, Mode::RWXU);
        if depth >= kr_transfer::authority::MAX_REMOVAL_DEPTH {
            return;
        }
        // The names are read and the listing is let go before any descent, so a deep tree holds
        // one descriptor for each level and not two.
        let names: Vec<std::ffi::CString> = {
            let Ok(listing) = rustix::fs::Dir::read_from(directory) else {
                return;
            };
            listing
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name();
                    if name == c"." || name == c".." {
                        return None;
                    }
                    let is_directory = match entry.file_type() {
                        FileType::Directory => true,
                        FileType::Unknown => statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)
                            .is_ok_and(|about| {
                                FileType::from_raw_mode(about.st_mode) == FileType::Directory
                            }),
                        _ => false,
                    };
                    is_directory.then(|| name.to_owned())
                })
                .collect()
        };
        let opened = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        for name in names {
            if let Ok(child) = openat(directory, name.as_c_str(), opened, Mode::empty())
                && mount_of(environment, &child) == Some(mount)
            {
                repair(environment, &child, mount, depth + 1);
            }
        }
    }

    // The root first, through the library's own handle, so that a root the owner cannot search
    // can be opened below. Where the handle is a descriptor `fchmod` takes (macOS) that changes the
    // directory it holds; where it is a path descriptor (Linux) it is changed through the kernel's
    // name for the descriptor, which needs no right to search the directory.
    if fchmod(directory.handle(), Mode::RWXU).is_err() {
        give_back_through_proc(directory.handle());
    }
    let Some(mount) = directory.mount() else {
        return;
    };
    if let Ok(root) = openat(
        directory.handle(),
        c".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        repair(directory.environment_id(), &root, mount, 0);
    }
}

/// Gives the owner the right to change a directory that a path descriptor holds, through the name
/// the kernel gives that descriptor in `/proc/self/fd`: the name leads to the object the
/// descriptor holds and is not looked up beneath the directory, so the owner's right to search it
/// is not needed. Where `/proc` is not mounted nothing changes and the copy stays.
#[cfg(target_os = "linux")]
fn give_back_through_proc(handle: &impl std::os::fd::AsRawFd) {
    let _ = rustix::fs::chmod(
        format!("/proc/self/fd/{}", handle.as_raw_fd()),
        rustix::fs::Mode::RWXU,
    );
}

/// A descriptor `fchmod` refuses is left as it is where there is no `/proc`.
#[cfg(all(unix, not(target_os = "linux")))]
fn give_back_through_proc(_handle: &impl std::os::fd::AsRawFd) {}

/// Nothing to give back where a directory has no owner's right to lose.
#[cfg(not(unix))]
fn make_removable(_directory: &AuthorisedDirectory) {}

/// Returns every materialisation of one version that still holds it.
///
/// # Errors
///
/// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
pub fn outstanding(
    service: &ChangeSetService,
    version: VersionRef,
) -> Result<Vec<MaterialisationRecord>> {
    let rows = service
        .locked()?
        .materialisations(version.change_set_id, version.version, false)?;
    rows.iter().map(|row| decode_stored(&row.record)).collect()
}

/// Returns every materialisation of one version, released or not.
///
/// # Errors
///
/// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
pub fn every(
    service: &ChangeSetService,
    change_set_id: kr_protocol::ids::ChangeSetId,
    version: ChangeSetVersion,
) -> Result<Vec<MaterialisationRecord>> {
    let rows = service
        .locked()?
        .materialisations(change_set_id, version, true)?;
    rows.iter().map(|row| decode_stored(&row.record)).collect()
}

/// Returns every result recorded against one version's materialisations.
///
/// # Errors
///
/// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
pub fn results(
    service: &ChangeSetService,
    change_set_id: kr_protocol::ids::ChangeSetId,
    version: ChangeSetVersion,
) -> Result<Vec<MaterialisationResult>> {
    let rows = service.locked()?.results(change_set_id, version)?;
    rows.iter().map(|row| decode_stored(&row.record)).collect()
}

/// Returns every materialisation a result is recorded against, in one read.
///
/// # Errors
///
/// Returns [`ChangeSetError::StoreUnavailable`] when the read fails.
pub fn runs_with_a_result(
    service: &ChangeSetService,
) -> Result<std::collections::HashSet<MaterialisationId>> {
    service.locked()?.materialisations_with_a_result()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observed(device: u64) -> ObservedPath {
        ObservedPath {
            path: "a".to_owned(),
            device: U64::new(device),
            file_id: U64::new(7),
            byte_len: U64::new(3),
            written_at_nanos: Nullable(Some(U64::new(9))),
        }
    }

    /// A file is the one this host wrote when it is found on the device it was recorded under or
    /// on the device its directory has now, and not when it is found on another: the directory's
    /// own check ties the second to the filesystem the directory was made on, and a directory
    /// whose files are on other devices than itself, as an overlay of layers on different
    /// filesystems without `xino` has them, keeps the first.
    #[test]
    fn a_file_is_the_one_written_on_its_recorded_device_or_on_its_directorys_device_now() {
        let recorded = [observed(4)];
        assert!(
            same_objects(&recorded, &[observed(4)], 9),
            "the device it was recorded under, which is not its directory's"
        );
        assert!(
            same_objects(&recorded, &[observed(9)], 9),
            "its directory's device now, under an older record"
        );
        assert!(
            !same_objects(&recorded, &[observed(5)], 9),
            "neither device"
        );
    }
}
