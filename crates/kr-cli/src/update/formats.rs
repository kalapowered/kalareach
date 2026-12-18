//! What a switch to a release needs of the stores the host keeps.
//!
//! Every store keeps the version of the format it is in, and a release lists each store its
//! programs read with the versions of it they read ([`ReleaseStore`]). A host switches to a release,
//! forward or back, only when every store it keeps is at a version that release reads: this reads
//! each one where the target's manifest says it is, with nothing of its own to say which stores
//! there are, so a store a release adds is found by an updater of an earlier release.
//!
//! One store is read whether or not the target lists it: the policies the owner applied for the
//! organisations the host is enrolled in. A release that names no such store ignores them, so a
//! switch to it would lift every adapter list they state; it is refused while one does, and the
//! owner ends the list with `kr organisation withdraw`.
//!
//! It runs once every daemon has stopped and every environment's lock is held, before anything is
//! brought forward, and changes nothing but what a daemon that ended by a signal left in a log,
//! which is taken into its file first. The one exception is a rollback's lowering of a transfers
//! journal ([`bring_the_journals_back`]), which comes first and stays done when a later journal or
//! store refuses the switch. What a command registered is read before that too, under the install
//! lock and before any daemon is told to stop ([`look_ahead`]), so a registration that cannot be
//! read refuses the switch with every daemon still serving.

use std::path::{Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_controller::grants::applied;
use kr_protocol::ids::{EnvironmentId, OrganisationId};
use kr_protocol::update::{Recording, ReleaseManifest, ReleaseStore, StoreScope};

use super::inventory::Environment;
use super::{LoweredJournal, Unreached};
use crate::barrier::COMMAND_WRITTEN_STORES;
use crate::error::CliError;

/// A store the target cannot read as it is, and where.
pub struct Refusal {
    store: String,
    environment: Option<EnvironmentId>,
    place: PathBuf,
    why: Why,
}

enum Why {
    /// It records a version the target does not read.
    Version {
        found: u32,
        /// The reader version required by catalogue setup records after a downgrade.
        setup: Option<u32>,
        /// What an update would bring it to before the switch, where that differs.
        brought_to: Option<u32>,
        lowest: u32,
        highest: u32,
        /// Whether the store is a database, which records a schema version.
        schema: bool,
    },
    /// Its version cannot be read.
    Unreadable(Shown),
    /// The target lists it in a way this build does not know.
    Unknown(&'static str),
    /// The store of applied organisation policies states an adapter list for each of these
    /// organisations, and the target names no store that would apply it.
    AppliedLists(Vec<OrganisationId>),
    /// The record of terminal profiles names these programs, and the target lists no store of that
    /// name: a window of one of them would open a command the target cannot run.
    ProfilesRecorded(Vec<&'static str>),
    /// The target does not read a member of the configuration document, and one of the places it
    /// would read the document from sets it.
    MemberSet(DocumentMember, Held),
}

/// A member of the configuration document that a release from before it refuses whole, whatever it
/// holds, so that a switch to such a release is refused while the document sets it.
#[derive(Clone, Copy)]
enum DocumentMember {
    /// The owner's limits, `ceilings.limits`.
    Limits,
    /// The switch that follows the machine's proxy settings, `network.platform_proxy`.
    PlatformProxy,
}

impl DocumentMember {
    /// The members, in the order a refusal meets them.
    const ALL: [Self; 2] = [Self::Limits, Self::PlatformProxy];

    /// The first version of the configuration document that may hold the member.
    fn first_version(self) -> u64 {
        use kr_protocol::hostinfo::configuration::{
            FIRST_VERSION_WITH_LIMITS, FIRST_VERSION_WITH_PLATFORM_PROXY,
        };

        match self {
            Self::Limits => FIRST_VERSION_WITH_LIMITS,
            Self::PlatformProxy => FIRST_VERSION_WITH_PLATFORM_PROXY,
        }
    }

    /// Whether the document `text` names the member in any form, or why that is not known.
    fn named_in(self, text: &[u8]) -> Result<bool, serde_json::Error> {
        use kr_protocol::hostinfo::configuration::{holds_limits, holds_platform_proxy};

        match self {
            Self::Limits => holds_limits(text),
            Self::PlatformProxy => holds_platform_proxy(text),
        }
    }

    /// How a refusal names it.
    fn called(self) -> &'static str {
        match self {
            Self::Limits => "limits (ceilings.limits)",
            Self::PlatformProxy => "the platform proxy switch (network.platform_proxy)",
        }
    }

    /// What it says of the release that does not read it.
    fn read_as(self) -> &'static str {
        match self {
            Self::Limits => "them",
            Self::PlatformProxy => "it",
        }
    }

    /// What a person does to the file to have the switch made.
    fn removal(self) -> &'static str {
        match self {
            Self::Limits => "remove the limits member from ceilings",
            Self::PlatformProxy => "remove the platform_proxy member from network",
        }
    }
}

/// Where the owner's limits are set.
enum Held {
    /// In a configuration file.
    File,
    /// In the configuration the registry records as accepted.
    AcceptedCopy,
}

impl Refusal {
    /// What the store is called, with the environment it is in.
    fn called(&self) -> Shown {
        let store = crate::shown::store_name(&self.store);
        match self.environment {
            Some(environment) => shown!("{} of environment {}", store, environment),
            None => store,
        }
    }

    /// What a person is told of it.
    fn said(&self, target: &ReleaseManifest) -> Shown {
        let release = crate::shown::release(&target.release);
        match &self.why {
            Why::Version {
                found,
                setup,
                brought_to,
                lowest,
                highest,
                schema,
            } => {
                let recorded = if *schema { "schema version" } else { "version" };
                let brought = match (brought_to, setup) {
                    (Some(to), _) => shown!(", which this command would first bring to {}", *to),
                    (_, Some(required)) => {
                        shown!(", but package setup requires schema version {}", *required)
                    }
                    _ => shown!(""),
                };
                let said = shown!(
                    "{} at {} records {} {}{}, and {} reads versions {} to {}",
                    self.called(),
                    Shown::root(&self.place),
                    recorded,
                    *found,
                    brought,
                    release,
                    *lowest,
                    *highest
                );
                if self.store == PROFILE_STORE {
                    shown!("{}; {}", said, PROFILE_REMEDY)
                } else {
                    said
                }
            }
            Why::ProfilesRecorded(programs) => shown!(
                "{} at {} records profiles for {}, and {} lists no store of that name, so a new \
                 window would open a command that release cannot run; {}",
                self.called(),
                Shown::root(&self.place),
                Shown::joined(programs.iter().copied().map(Shown::said), ", "),
                release,
                PROFILE_REMEDY
            ),
            Why::Unreadable(reason) => shown!(
                "{} at {} cannot be read: {}",
                self.called(),
                Shown::root(&self.place),
                reason.clone()
            ),
            Why::Unknown(what) => shown!(
                "{} is listed by {} with {} this kr does not know, so what it needs of that store cannot be checked",
                self.called(),
                release,
                *what
            ),
            Why::AppliedLists(organisations) => shown!(
                "{} at {} states an adapter list for these organisations: {}; {} lists no store of \
                 that name, so it would admit every adapter. `kr organisation withdraw <id>` ends \
                 an organisation's list, after `kr organisation exclusive off` on a host that is \
                 exclusively organisation-managed; an organisation that `kr organisation list` \
                 does not show is dropped when the control daemon of that environment starts, and \
                 then the switch can be made again",
                self.called(),
                Shown::root(&self.place),
                Shown::joined(
                    organisations
                        .iter()
                        .map(|organisation| shown!("{}", *organisation)),
                    ", "
                ),
                release
            ),
            Why::MemberSet(member, Held::File) => shown!(
                "{} at {} sets {}, and the target release {} does not read {}: it would refuse \
                 that file whole and keep the last copy it accepted, so nothing set in the file \
                 would take effect; {} in the file, keeping a file this release reads as a \
                 document, run `kr doctor` with the control daemon running so that it accepts the \
                 file, and then the switch can be made again",
                self.called(),
                Shown::root(&self.place),
                member.called(),
                release,
                member.read_as(),
                member.removal()
            ),
            Why::MemberSet(member, Held::AcceptedCopy) => shown!(
                "the {} at {} records an accepted configuration that sets {}, and the target \
                 release {} does not read {}: it would refuse that copy whole, and the control \
                 daemon would not start; {} in the configuration file, keeping a file this \
                 release reads as a document, run `kr doctor` with the control daemon running so \
                 that it records the file as accepted, and then the switch can be made again",
                self.called(),
                Shown::root(&self.place),
                member.called(),
                release,
                member.read_as(),
                member.removal()
            ),
        }
    }
}

/// The name a release lists the registry under.
const REGISTRY_STORE: &str = "registry";

/// The name a release lists the record of terminal profiles under.
const PROFILE_STORE: &str =
    kr_shell_integration::host::terminal_profile::record::PROFILE_WRITTEN.store;

/// What a person does to have a switch made while profiles are recorded: the profile is taken out
/// from a place that is not one of the programs it is in, since a program that has the profile as
/// its default rewrites its settings when it quits. The record is gone once nothing is recorded.
const PROFILE_REMEDY: &str = "run `kr host terminal-profile remove` from an ssh login or a terminal \
     that has no KalaReach profile, and when `kr host terminal-profile status` shows no profile \
     left, the switch can be made again";

/// The name a release lists the store of the binding revisions of drafts under. A release that does
/// not list it keeps no binding revision for a draft.
pub const DRAFT_REVISIONS_STORE: &str = "draft-revisions";

/// The entry for the transfers journal in `target`'s manifest, when the release reads the journal
/// below the schema version that keeps each draft's binding revision in the journal.
///
/// Such a release keeps that revision in no column of the journal: a journal at that version is one
/// it cannot take as it is, and what it records for a prompt that names a draft is the one the
/// rollback states the limit of, when the release also lists no store of binding revisions. A
/// release that reads that version, as one does that reads the journal through it, is not one of
/// them, and neither is one that lists no transfers journal.
#[must_use]
pub fn reads_the_journal_below_the_column(target: &ReleaseManifest) -> Option<&ReleaseStore> {
    reads_the_journal_below(
        target,
        kr_controller::transfer::JOURNAL_VERSION_WITH_THE_COLUMN,
    )
}

/// The entry for the transfers journal in `target`'s manifest, when the release reads the journal
/// below `version`.
fn reads_the_journal_below(target: &ReleaseManifest, version: i64) -> Option<&ReleaseStore> {
    target
        .stores
        .iter()
        .find(|listed| {
            listed.store == "transfers"
                && listed.scope == StoreScope::Environment
                && listed.records().is_none()
        })
        .filter(|listed| i64::from(listed.reads_through.unwrap_or(listed.version)) < version)
}

/// Brings every environment's transfers journal that is at a schema version `target` does not read
/// back to the schema `target` reads, before the stores are checked, so the check reads the journal
/// as the release will.
///
/// A journal at the version that holds the settlements of pastes is brought back for a `target`
/// that reads the journal below that version; only the version moves. A journal at the version
/// that keeps each draft's binding revision in the journal is brought back for a `target` that
/// [`reads_the_journal_below_the_column`]: a release that reads that version, as a release that
/// reads it through does, takes the journal as it is, and the revisions the journal holds are kept
/// beside it before the version moves. In both the version is read first and a journal is opened
/// only at exactly that version, a journal that is not there is left alone, and a failure leaves
/// the journal at the version it was. Each journal brought back is added to `done` as it is, so a
/// refusal that follows says what was already done, and a journal that was brought back stays at
/// the version it was brought back to when a later journal or store refuses the switch.
///
/// Every daemon has stopped and every environment's lock is held.
///
/// # Errors
///
/// Returns the refusal of the rollback when a journal cannot be brought back; nothing is switched.
pub fn bring_the_journals_back(
    target: &ReleaseManifest,
    environments: &[&Environment],
    done: &mut Vec<LoweredJournal>,
) -> Result<(), CliError> {
    let mut steps = Vec::new();
    if let Some(listed) = reads_the_journal_below(
        target,
        kr_controller::transfer::JOURNAL_VERSION_WITH_THE_PASTES,
    ) {
        steps.push((
            listed,
            kr_controller::transfer::JOURNAL_VERSION_WITH_THE_PASTES,
        ));
    }
    if let Some(listed) = reads_the_journal_below_the_column(target) {
        steps.push((
            listed,
            kr_controller::transfer::JOURNAL_VERSION_WITH_THE_COLUMN,
        ));
    }
    for (listed, at) in steps {
        for environment in environments {
            let journal = environment.paths.state_dir().join(&listed.path);
            let brought = if at == kr_controller::transfer::JOURNAL_VERSION_WITH_THE_COLUMN {
                kr_controller::transfer::bring_the_journal_back(
                    &journal,
                    environment.environment_id,
                )
            } else {
                kr_controller::transfer::bring_the_journal_back_from_the_pastes(&journal)
            };
            match brought {
                Ok(true) => done.push(LoweredJournal {
                    environment: environment.environment_id,
                    from: at,
                    to: kr_controller::transfer::JOURNAL_VERSION_BROUGHT_BACK_TO,
                }),
                Ok(false) => {}
                Err(refusal) => {
                    return Err(CliError::Other(shown!(
                        "the transfers journal of environment {} at {} could not be brought back \
                         to schema version {}, which {} reads, so the switch was not made: {}",
                        environment.environment_id,
                        Shown::root(&journal),
                        kr_controller::transfer::JOURNAL_VERSION_BROUGHT_BACK_TO,
                        crate::shown::release(&target.release),
                        Shown::protocol(&refusal)
                    )));
                }
            }
        }
    }
    Ok(())
}

/// The refusal of a switch to `target`, naming every store it cannot read.
#[must_use]
pub fn refusal(target: &ReleaseManifest, refusals: &[Refusal]) -> CliError {
    let said = Shown::joined(refusals.iter().map(|refusal| refusal.said(target)), "; ");
    CliError::Other(shown!(
        "the switch to {} was not made, and no store was brought forward, because the stores cannot be checked, or are not ones it reads, as they are: {}",
        crate::shown::release(&target.release),
        said
    ))
}

/// The stores `target` lists in a way this build cannot look for: a scope or a way of recording a
/// later release names. Nothing on disk changes that, so a switch to it is refused before anything
/// is stopped.
#[must_use]
pub fn unlookable(target: &ReleaseManifest) -> Vec<Refusal> {
    target
        .stores
        .iter()
        .filter_map(|listed| {
            let what = if listed.scope == StoreScope::Unknown {
                "a scope"
            } else if listed.recording == Recording::Unknown {
                "a way of recording its version"
            } else {
                return None;
            };
            Some(Refusal {
                store: listed.store.clone(),
                environment: None,
                place: PathBuf::new(),
                why: Why::Unknown(what),
            })
        })
        .collect()
}

/// What looking at the stores found.
pub struct Checked {
    /// Each store the target cannot read as it is.
    pub refusals: Vec<Refusal>,
    /// The roots a command of this store registered that could not be looked at, which the update
    /// names and goes on without.
    pub unreached: Vec<Unreached>,
}

/// A root that only a command of this store registered: no control daemon of the store served it,
/// so the update looks at what a command writes there and does nothing else with it.
struct Registered {
    host: kr_ipc::paths::HostPaths,
    /// The environment the root's identity names, when it has one.
    environment: Option<Environment>,
}

/// Looks at every store `target` lists, where the manifest says it is, and returns each that is at
/// a version the target does not read, with those [`unlookable`] too, and with the adapter lists a
/// target that names no store of applied organisation policies would lift ([`lifted_lists`]).
///
/// `environments` are the environments whose daemons have stopped and whose locks are held.
/// `published` are the directories the daemons said they read their configuration documents in,
/// by environment: each is looked at beside the places this command's own environment gives.
/// `carries` is whether the switch brings a registry that is behind forward before the target meets
/// it, which an update does and a rollback does not. `_writers` is the writers' lock, held
/// exclusively: no command writes a stored record between this look and the switch that follows it.
///
/// The roots commands registered ([`Store::registered_roots`]) and the configuration documents
/// recorded ([`Store::recorded_documents`]) are read here, under that lock, which every command
/// holds from before it registers to after it has written: a root that did not exist when the
/// survey was made can exist now, and is looked at. In a root only a command registered the stores
/// a command writes are looked at, by name, and nothing else: a daemon's store there, of this
/// store's or another's, is not this update's to refuse a switch for.
#[must_use]
pub fn check(
    target: &ReleaseManifest,
    install: &kr_ipc::install::Store,
    environments: &[&Environment],
    published: &[(EnvironmentId, PathBuf)],
    carries: bool,
    _writers: &kr_ipc::install::ExclusiveWriters,
) -> Checked {
    let mut refusals = unlookable(target);
    let unread = unread_members(target);
    let mut unreached = Vec::new();
    let registered = registered(install, environments, &mut refusals, &mut unreached);
    let documents = install.recorded_documents().unwrap_or_else(|error| {
        refusals.push(unreadable_records(
            "the configuration documents the store recorded",
            install,
            &error,
        ));
        Vec::new()
    });
    for listed in &target.stores {
        if listed.scope == StoreScope::Unknown || listed.recording == Recording::Unknown {
            continue;
        }
        let places = Places {
            install,
            environments,
            published,
            registered: &registered,
            documents: &documents,
        };
        for (environment, directory) in places.of(listed) {
            let mut refuse = |place: PathBuf, why: Why| {
                refusals.push(Refusal {
                    store: listed.store.clone(),
                    environment,
                    place,
                    why,
                });
            };
            match files(&directory, listed) {
                Ok(found) => {
                    for file in found {
                        if let Some(why) = look(listed, &file, carries) {
                            refuse(file.clone(), why);
                        }
                        if !unread.is_empty()
                            && let Some(why) = sets_member(listed, &file, &unread)
                        {
                            refuse(file, why);
                        }
                    }
                }
                Err(reason) => refuse(directory.join(&listed.path), Why::Unreadable(reason)),
            }
        }
    }
    let state_dirs: Vec<(EnvironmentId, &Path)> = environments
        .iter()
        .map(|environment| (environment.environment_id, environment.paths.state_dir()))
        .collect();
    refusals.extend(lifted_lists(target, &state_dirs));
    // The record of terminal profiles is command-written, so a root only a command registered holds
    // one too.
    let mut state_roots: Vec<&Path> = environments
        .iter()
        .map(|environment| environment.host.state_root())
        .chain(registered.iter().map(|root| root.host.state_root()))
        .collect();
    state_roots.sort();
    state_roots.dedup();
    refusals.extend(unread_profiles(target, &state_roots));
    Checked {
        refusals,
        unreached,
    }
}

/// The members of the configuration document that `target` does not read: it lists the
/// configuration store below the version where each arrived, read from its manifest and not from a
/// release number, so a release that lists the version where a member arrived or a later one is
/// never refused for it.
fn unread_members(target: &ReleaseManifest) -> Vec<DocumentMember> {
    DocumentMember::ALL
        .into_iter()
        .filter(|member| {
            target.stores.iter().any(|listed| {
                listed.store == crate::doctor::configuration::WRITTEN.store
                    && u64::from(listed.version) < member.first_version()
            })
        })
        .collect()
}

/// Says why a switch to a release that does not read the `unread` members of the configuration
/// document is refused for `file`, a place of the store `listed`, when it sets one of them: the
/// member in any form, in a configuration file, and in the accepted copy of a registry.
///
/// Only those two stores hold a document. A file that is not there has none to refuse for; one that
/// cannot be read, or is not JSON, is refused, because whether it sets a member is not known,
/// unlike the version of a configuration document, which a daemon that cannot read it fails closed
/// on. One refusal for each file, whatever the number of copies it holds or members it sets: it
/// names the first member of `unread` that the file sets, and the switch is refused again for the
/// next once that one is removed.
fn sets_member(listed: &ReleaseStore, file: &Path, unread: &[DocumentMember]) -> Option<Why> {
    let unknown = |what: &'static str| {
        let first = unread.first().map_or("a member", |member| member.called());
        shown!("{}, so whether it sets {} is not known", what, first)
    };
    if listed.store == crate::doctor::configuration::WRITTEN.store {
        let bytes = match kr_ipc::install::read_regular_file(file, super::RECORD_LIMIT) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Some(Why::Unreadable(Shown::said(
                    "it is not a regular file, or is larger than a record of its kind",
                )));
            }
            Err(error) => {
                return Some(Why::Unreadable(shown!(
                    "it could not be read: {}",
                    Shown::io(&error)
                )));
            }
        };
        return match set_in(&bytes, unread, Held::File) {
            Ok(why) => why,
            Err(_) => Some(Why::Unreadable(unknown("it is not JSON"))),
        };
    }
    if listed.store == REGISTRY_STORE {
        let copies = match kr_controller::registry::recorded_accepted_documents(file) {
            Ok(copies) => copies,
            Err(refusal) => return Some(Why::Unreadable(unread_copy(refusal))),
        };
        for copy in copies {
            match set_in(copy.as_bytes(), unread, Held::AcceptedCopy) {
                Ok(Some(why)) => return Some(why),
                Ok(None) => {}
                Err(_) => {
                    return Some(Why::Unreadable(unknown(
                        "the configuration it records as accepted is not JSON",
                    )));
                }
            }
        }
    }
    None
}

/// Why a switch is refused for the document `text` held in `held`: the first of `unread` that it
/// sets, or nothing when it sets none.
///
/// # Errors
///
/// Returns the reason when `text` is not JSON: whether it sets a member is not known.
fn set_in(
    text: &[u8],
    unread: &[DocumentMember],
    held: Held,
) -> Result<Option<Why>, serde_json::Error> {
    for &member in unread {
        if member.named_in(text)? {
            return Ok(Some(Why::MemberSet(member, held)));
        }
    }
    Ok(None)
}

/// What a registry's refusal to give the configuration it accepted says.
fn unread_copy(refusal: kr_controller::registry::VersionRefusal) -> Shown {
    use kr_controller::registry::VersionRefusal;

    match refusal {
        VersionRefusal::NoTable | VersionRefusal::Unread => {
            Shown::said("the configuration it records as accepted could not be read")
        }
        other => refused(other),
    }
}

/// The refusals for the adapter lists a switch to `target` would lift, one for each environment
/// whose applied organisation policies state a list.
///
/// A release reads the store of applied policies only when its manifest names it, so for a target
/// that does not, the lists stand in a file nothing would read and every adapter would be
/// admitted. The file is read here, with every daemon stopped and the environment's lock held, by
/// the reader a daemon starts with. A policy that states no list lifts nothing. A file that cannot
/// be read is refused, because what it states is not known, as is every store that cannot be read.
/// An entry of an enrolment the host no longer holds is named too; a daemon drops it when it
/// starts. An environment the survey did not reach is not read.
fn lifted_lists(target: &ReleaseManifest, state_dirs: &[(EnvironmentId, &Path)]) -> Vec<Refusal> {
    if target
        .stores
        .iter()
        .any(|listed| listed.store == applied::STORE_NAME)
    {
        return Vec::new();
    }
    state_dirs
        .iter()
        .filter_map(|(environment, state_dir)| {
            let why = match applied::read(state_dir) {
                Ok(policies) => {
                    let stating: Vec<OrganisationId> = policies
                        .iter()
                        .filter(|policy| policy.adapter_allowlist.0.is_some())
                        .map(|policy| policy.organisation_id)
                        .collect();
                    if stating.is_empty() {
                        return None;
                    }
                    Why::AppliedLists(stating)
                }
                Err(_) => Why::Unreadable(Shown::said(
                    "it is not a record of applied organisation policies that this release reads \
                     (it is damaged or of another format, names an organisation twice, is larger \
                     than a record may be, belongs to another account, is wider than owner-only, \
                     is a link or not a regular file, or could not be read), so the adapter lists \
                     it states are not known",
                )),
            };
            Some(Refusal {
                store: applied::STORE_NAME.to_owned(),
                environment: Some(*environment),
                place: applied::file_in(state_dir),
                why,
            })
        })
        .collect()
}

/// The refusals for the terminal profiles a switch to `target` would leave behind, one for each
/// state root whose record names a profile.
///
/// A release reads the record only when its manifest lists it. For one that lists none, a profile
/// that is a program's default would open a command that release cannot run in every new window,
/// so the switch is refused while the record names a profile, and goes on once the last removal
/// has taken the record away. A record that cannot be read is refused too, since what it names is
/// not known. A release that lists the record is decided by its version, as every store is.
fn unread_profiles(target: &ReleaseManifest, state_roots: &[&Path]) -> Vec<Refusal> {
    use kr_shell_integration::host::terminal_profile::record::ProfileRecord;

    if target
        .stores
        .iter()
        .any(|listed| listed.store == PROFILE_STORE)
    {
        return Vec::new();
    }
    state_roots
        .iter()
        .filter_map(|root| {
            let record = ProfileRecord::in_state_directory(root);
            let why = match record.profiles() {
                Ok(profiles) if profiles.is_empty() => return None,
                Ok(profiles) => Why::ProfilesRecorded(
                    profiles
                        .iter()
                        .map(|profile| profile.terminal.name())
                        .collect(),
                ),
                Err(_) => Why::Unreadable(Shown::said(
                    "it is not a record of terminal profiles that this release reads (it is \
                     damaged or of a later format, is larger than a record may be, belongs to \
                     another account, is wider than owner-only, is a link or not a regular \
                     file, or could not be read), so the profiles it names are not known",
                )),
            };
            Some(Refusal {
                store: PROFILE_STORE.to_owned(),
                environment: None,
                place: record.path().to_path_buf(),
                why,
            })
        })
        .collect()
}

/// What can be known of the registrations and recorded documents before anything is stopped: the
/// refusal for one that cannot be read, which the records, unchanged while the update holds the
/// install lock, will give again under the writers' lock, and a first look at each place they name.
///
/// The first look moves a place that hangs when it is looked at to before the update has stopped
/// anything. It is a look at the root and at the directory of each document and no more: a hang
/// later, in searching the root or reading a record, is not bounded by it.
#[must_use]
pub fn look_ahead(install: &kr_ipc::install::Store) -> Vec<Refusal> {
    let mut refusals = Vec::new();
    match install.registered_roots() {
        Ok(recorded) => {
            for roots in recorded {
                let _ = std::fs::metadata(&roots.state_root);
            }
        }
        Err(error) => refusals.push(unreadable_records(
            "the roots the store's commands registered",
            install,
            &error,
        )),
    }
    match install.recorded_documents() {
        Ok(documents) => {
            for document in documents {
                if let Some(directory) = document.path.parent() {
                    let _ = std::fs::metadata(directory);
                }
            }
        }
        Err(error) => refusals.push(unreadable_records(
            "the configuration documents the store recorded",
            install,
            &error,
        )),
    }
    refusals
}

/// The refusal for records in `roots/` that cannot be read, named by what they record. The error
/// names the file, and the refusal says what to do: a record that is only wider than owner-only is
/// made owner-only, and any other is removed and written again by the command or the daemon that
/// works there next. Until it is written again, the update does not look at what it named.
fn unreadable_records(
    what: &str,
    install: &kr_ipc::install::Store,
    error: &kr_ipc::install::InstallError,
) -> Refusal {
    Refusal {
        store: what.to_owned(),
        environment: None,
        place: install.roots(),
        why: Why::Unreadable(shown!(
            "{}; make the record it names owner-only, or remove it: until the command or daemon \
             that works there next writes it again, the update does not look at what it named",
            super::said(error)
        )),
    }
}

/// The roots only a command registered, each looked at now: one that is not there holds nothing, and
/// one that cannot be looked at is named and left. A registration that cannot be read refuses the
/// switch, as an unreadable record of a document does: it names a root nobody can say is safe.
fn registered(
    install: &kr_ipc::install::Store,
    environments: &[&Environment],
    refusals: &mut Vec<Refusal>,
    unreached: &mut Vec<Unreached>,
) -> Vec<Registered> {
    let recorded = match install.registered_roots() {
        Ok(recorded) => recorded,
        Err(error) => {
            refusals.push(unreadable_records(
                "the roots the store's commands registered",
                install,
                &error,
            ));
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    for roots in recorded {
        if environments
            .iter()
            .any(|known| known.host.state_root() == roots.state_root)
        {
            continue;
        }
        let not_reached = |reason: Shown| Unreached {
            runtime_root: roots.runtime_root.clone(),
            state_root: roots.state_root.clone(),
            reason,
        };
        match std::fs::metadata(&roots.state_root) {
            Ok(about) if about.is_dir() => {}
            Ok(_) => {
                unreached.push(not_reached(Shown::said("it is not a directory")));
                continue;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                unreached.push(not_reached(shown!(
                    "it could not be looked at: {}",
                    Shown::io(&error)
                )));
                continue;
            }
        }
        // The records of a root are opened by name, so what decides whether they can be looked at is
        // whether the root can be searched, not whether it can be listed. A root that cannot be
        // searched holds nothing that can be looked at: named, and left whole. Asking for a name no
        // store uses answers "not there" for a root that can be searched.
        if let Err(error) = std::fs::symlink_metadata(roots.state_root.join(".looked-at"))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            unreached.push(not_reached(shown!(
                "it could not be searched: {}",
                Shown::io(&error)
            )));
            continue;
        }
        let Ok(host) = kr_ipc::paths::HostPaths::new(&roots.runtime_root, &roots.state_root) else {
            unreached.push(not_reached(Shown::said("its roots cannot be resolved")));
            continue;
        };
        let environment = match host.recorded_environment_id() {
            Ok(Some(environment_id)) => {
                kr_ipc::paths::HostPaths::new(&roots.runtime_root, &roots.state_root)
                    .ok()
                    .map(|again| Environment {
                        environment_id,
                        paths: host.environment(environment_id),
                        host: again,
                    })
            }
            Ok(None) => None,
            // The records of the state root itself are still looked at; only the environment's own
            // directory cannot be placed without its identity.
            Err(error) => {
                unreached.push(not_reached(shown!(
                    "its environment identity could not be looked at: {}",
                    Shown::ipc(&error)
                )));
                None
            }
        };
        found.push(Registered { host, environment });
    }
    found
}

/// What a store's places are looked for in.
struct Places<'a> {
    install: &'a kr_ipc::install::Store,
    environments: &'a [&'a Environment],
    published: &'a [(EnvironmentId, PathBuf)],
    registered: &'a [Registered],
    documents: &'a [kr_ipc::install::RecordedDocument],
}

impl Places<'_> {
    /// Where a store's paths start, for each thing of its scope there is, with the environment it is
    /// an environment's.
    fn of(&self, listed: &ReleaseStore) -> Vec<(Option<EnvironmentId>, PathBuf)> {
        let command_written = COMMAND_WRITTEN_STORES.contains(&listed.store.as_str());
        let mut found: Vec<(Option<EnvironmentId>, PathBuf)> = Vec::new();
        match listed.scope {
            StoreScope::Install => found.push((None, self.install.root().to_path_buf())),
            StoreScope::StateRoot => {
                for environment in self.environments {
                    found.push((None, environment.host.state_root().to_path_buf()));
                }
                if command_written {
                    for registered in self.registered {
                        found.push((None, registered.host.state_root().to_path_buf()));
                    }
                }
            }
            StoreScope::Environment => {
                for environment in self.environments {
                    found.push((
                        Some(environment.environment_id),
                        environment.paths.state_dir().to_path_buf(),
                    ));
                }
                if command_written {
                    for environment in self
                        .registered
                        .iter()
                        .filter_map(|r| r.environment.as_ref())
                    {
                        found.push((
                            Some(environment.environment_id),
                            environment.paths.state_dir().to_path_buf(),
                        ));
                    }
                }
            }
            StoreScope::Configuration => {
                for environment in self.environments {
                    for directory in configuration_directories(environment) {
                        found.push((Some(environment.environment_id), directory));
                    }
                    for (published_for, directory) in self.published {
                        if *published_for == environment.environment_id {
                            found.push((Some(environment.environment_id), directory.clone()));
                        }
                    }
                }
                if command_written {
                    for environment in self
                        .registered
                        .iter()
                        .filter_map(|r| r.environment.as_ref())
                    {
                        for directory in configuration_directories(environment) {
                            found.push((Some(environment.environment_id), directory));
                        }
                    }
                }
                // Every document a daemon or a command recorded, wherever its variables put it
                // and whether or not the environment it belongs to was surveyed.
                for document in self.documents {
                    if let Some(directory) = document.path.parent() {
                        found.push((Some(document.environment), directory.to_path_buf()));
                    }
                }
            }
            StoreScope::Unknown => {}
        }
        found.sort_by(|left, right| left.1.cmp(&right.1));
        found.dedup();
        found
    }
}

/// Where an environment's configuration document can be, apart from where its daemon said: with the
/// rest of its state, where this process's own environment says, and where an account with a home
/// puts it by default.
///
/// A daemon is started again with the variables it had, so it reads where it said. These are the
/// places a daemon started later by a command of this process's environment, or by the account's
/// service manager, reads it, which are looked at for the same reason: the document that daemon
/// loads decides the owner's ceilings. A daemon that is not running said nothing, and one started
/// later with variables that are neither this process's nor the account's is not covered.
fn configuration_directories(environment: &Environment) -> Vec<PathBuf> {
    let mut found = vec![environment.paths.state_dir().to_path_buf()];
    let documented = kr_protocol::hostinfo::configuration::document_path(
        environment.paths.state_dir(),
        environment.host.state_root(),
        environment.environment_id,
    );
    if let Some(directory) = documented.parent() {
        found.push(directory.to_path_buf());
    }
    if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        found.push(
            PathBuf::from(home)
                .join(".config")
                .join("kalareach")
                .join("environments")
                .join(kr_ipc::paths::short_prefix(environment.environment_id)),
        );
    }
    found
}

/// The files a store names under a directory: the one file, or every record of an extension in a
/// directory. A directory that is not there holds no record; one that cannot be listed is a store
/// that cannot be read.
fn files(directory: &Path, listed: &ReleaseStore) -> Result<Vec<PathBuf>, Shown> {
    let Some((inner, extension)) = listed.records() else {
        return Ok(vec![directory.join(&listed.path)]);
    };
    let entries = match std::fs::read_dir(directory.join(inner)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(shown!(
                "the directory of its records could not be listed: {}",
                Shown::io(&error)
            ));
        }
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            shown!(
                "the directory of its records could not be listed: {}",
                Shown::io(&error)
            )
        })?;
        let path = entry.path();
        let record = path
            .extension()
            .is_some_and(|candidate| candidate == extension)
            && path
                .file_name()
                .is_some_and(|name| !name.to_string_lossy().starts_with('.'));
        if record {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// Reads the version one file records and says why the target does not read it, when it does not.
fn look(listed: &ReleaseStore, file: &Path, carries: bool) -> Option<Why> {
    let versions =
        if listed.store == "catalogue" && listed.recording == Recording::SqliteUserVersion {
            kr_controller::registry::catalogue_versions(file).map_err(refused)
        } else {
            read(listed, file).map(|version| version.map(|number| (number, number)))
        };
    let (found, required) = match versions {
        Ok(None) => return None,
        Ok(Some(pair)) => pair,
        Err(reason) => return Some(Why::Unreadable(reason)),
    };
    // The one store an update itself migrates: it brings a registry that is behind forward to the
    // version it reads, so that is the version the target meets. A rollback brings nothing forward.
    let brought_to = (carries
        && listed.store == REGISTRY_STORE
        && (kr_controller::registry::OLDEST_SCHEMA_VERSION
            ..kr_controller::registry::SCHEMA_VERSION)
            .contains(&i64::from(found)))
    .then(|| u32::try_from(kr_controller::registry::SCHEMA_VERSION).unwrap_or(u32::MAX));
    let met = brought_to.unwrap_or(found);
    // A release reads a store up to the version it writes, and, for one it says so of, as far as it
    // reads through without writing it. The transfers journal is the exception to "without writing
    // it": a daemon of the release brings a journal at the version it reads through to the version
    // it writes. A journal that a rollback has already brought back is read here at the version it
    // was brought to.
    let highest = listed.reads_through.unwrap_or(listed.version);
    if (listed.migrates_from..=highest).contains(&met) && required <= highest {
        None
    } else {
        Some(Why::Version {
            found,
            setup: (required > found).then_some(required),
            brought_to,
            lowest: listed.migrates_from,
            highest,
            schema: matches!(
                listed.recording,
                Recording::SqliteTable { .. } | Recording::SqliteUserVersion
            ),
        })
    }
}

/// The version one file records, or `None` where there is no such file.
fn read(listed: &ReleaseStore, file: &Path) -> Result<Option<u32>, Shown> {
    use kr_controller::registry::{RecordedIn, recorded_version};

    let number = |found: Option<i64>| {
        found
            .map(|found| {
                u32::try_from(found)
                    .map_err(|_| Shown::said("it records a version that is not a number"))
            })
            .transpose()
    };
    match &listed.recording {
        Recording::SqliteTable { table } => {
            number(recorded_version(file, RecordedIn::Table(table)).map_err(refused)?)
        }
        Recording::SqliteUserVersion => {
            number(recorded_version(file, RecordedIn::UserVersion).map_err(refused)?)
        }
        Recording::JsonMember { member, absent } => json(
            file,
            member,
            *absent,
            listed.scope == StoreScope::Configuration,
        ),
        Recording::CborMember { member, absent } => cbor(file, member, *absent),
        Recording::Unknown => Err(Shown::said("its way of recording its version is not known")),
    }
}

/// What a database's refusal to say its version says.
fn refused(refusal: kr_controller::registry::VersionRefusal) -> Shown {
    use kr_controller::registry::VersionRefusal;

    match refusal {
        VersionRefusal::NotARegularFile => Shown::said("it is not a regular file"),
        VersionRefusal::SharedMemoryNotARegularFile => {
            Shown::said("the shared-memory file beside it is not a regular file")
        }
        VersionRefusal::Unlooked(error) => {
            shown!("it could not be looked at: {}", Shown::io(&error))
        }
        VersionRefusal::LogNotTaken => Shown::said(
            "its write-ahead log could not be taken into it, so what a daemon left in the log is \
             not known",
        ),
        VersionRefusal::Unopened => Shown::said("it could not be opened to be read"),
        VersionRefusal::NoTable => {
            Shown::said("it has no table that records a version, or is not a database")
        }
        VersionRefusal::NoVersion => Shown::said("it records no version"),
        VersionRefusal::SeveralVersions => Shown::said("it records more than one version"),
        VersionRefusal::NotAVersion => Shown::said("it records a version that is not a number"),
        VersionRefusal::Unread => Shown::said("its version could not be read"),
    }
}

/// A member of a record: a whole number, or anything else.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Member {
    Number(u64),
    Other(serde::de::IgnoredAny),
}

/// Reads the version a JSON record states in `member`; `absent` where it states none. A record that
/// cannot be read as a JSON object with a whole number there is refused, unless `lenient`, which is
/// the configuration document: no release can use one it cannot read (a release that holds the
/// fail-closed rule fails closed on it, and an earlier one took the product defaults), so a
/// document that states no version it can make out has none to refuse a switch for. A whole number it can
/// make out is a version like any other, and one outside the range, or too large to be any
/// release's, is refused.
fn json(file: &Path, member: &str, absent: u32, lenient: bool) -> Result<Option<u32>, Shown> {
    let bytes = match kr_ipc::install::read_regular_file(file, super::RECORD_LIMIT) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) if lenient => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            return Err(Shown::said(
                "it is not a regular file, or is larger than a record of its kind",
            ));
        }
        Err(error) => {
            return Err(shown!("it could not be read: {}", Shown::io(&error)));
        }
    };
    let Ok(document) = serde_json::from_slice::<std::collections::BTreeMap<String, Member>>(&bytes)
    else {
        return if lenient {
            Ok(None)
        } else {
            Err(Shown::said("it is not a JSON object"))
        };
    };
    match document.get(member) {
        None => Ok(Some(absent)),
        Some(Member::Number(stated)) => u32::try_from(*stated).map(Some).map_err(|_| {
            Shown::said("it records a version larger than any version a release reads")
        }),
        Some(Member::Other(_)) if lenient => Ok(None),
        Some(Member::Other(_)) => Err(Shown::said(
            "the member that records its version is not a whole number",
        )),
    }
}

/// Reads the version a record in KR-CBOR-1 states in `member`; `absent` where it states none. A
/// record that cannot be read as a map with a whole number there is refused.
fn cbor(file: &Path, member: &str, absent: u32) -> Result<Option<u32>, Shown> {
    use kr_cbor::CanonicalValue;

    let bytes = match kr_ipc::install::read_regular_file(file, super::RECORD_LIMIT) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            return Err(Shown::said(
                "it is not a regular file, or is larger than a record of its kind",
            ));
        }
        Err(error) => {
            return Err(shown!("it could not be read: {}", Shown::io(&error)));
        }
    };
    let limits = kr_cbor::Limits {
        max_message_len: bytes.len(),
        max_items: bytes.len(),
        max_collection_len: bytes.len(),
        ..kr_cbor::Limits::DEFAULT
    };
    let Ok(CanonicalValue::Map(members)) = kr_cbor::decode(&bytes, &limits) else {
        return Err(Shown::said("it is not a map in the canonical encoding"));
    };
    match members.get(member) {
        None => Ok(Some(absent)),
        Some(CanonicalValue::Integer(stated)) => stated
            .as_u64()
            .ok_or_else(|| Shown::said("the member that records its version is not a whole number"))
            .and_then(|stated| {
                u32::try_from(stated).map(Some).map_err(|_| {
                    Shown::said("it records a version larger than any version a release reads")
                })
            }),
        Some(_) => Err(Shown::said(
            "the member that records its version is not a whole number",
        )),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn record(directory: &Path, name: &str, text: &str) -> PathBuf {
        let path = directory.join(name);
        std::fs::write(&path, text).expect("a record");
        path
    }

    /// A release that lists `shell-entries` and `machine-group`, at versions 1 to 1.
    fn target() -> ReleaseManifest {
        target_listing(&[
            ("shell-entries", "state_root", "shell-entries.json"),
            ("machine-group", "environment", "machine-group"),
        ])
    }

    /// A release that lists the stores `stores` names, each as a name, a scope and a path, at
    /// versions 1 to 1.
    fn target_listing(stores: &[(&str, &str, &str)]) -> ReleaseManifest {
        let listed = |name: &str, scope: &str, path: &str| {
            serde_json::json!({
                "store": name,
                "scope": scope,
                "path": path,
                "recording": { "kind": "json_member", "member": "version", "absent": 0 },
                "version": 1,
                "migrates_from": 1,
            })
        };
        manifest_of(
            stores
                .iter()
                .map(|(name, scope, path)| listed(name, scope, path))
                .collect(),
        )
    }

    /// A release that lists the configuration store at `version`, reading through `reads_through`,
    /// and the registry at the schema version this build writes.
    fn target_reading_configuration(version: u32, reads_through: u32) -> ReleaseManifest {
        manifest_of(vec![
            serde_json::json!({
                "store": "configuration",
                "scope": "configuration",
                "path": "config.json",
                "recording": { "kind": "json_member", "member": "version", "absent": 1 },
                "version": version,
                "migrates_from": 1,
                "reads_through": reads_through,
            }),
            serde_json::json!({
                "store": "registry",
                "scope": "environment",
                "path": "registry.sqlite",
                "recording": { "kind": "sqlite_table", "table": "schema_version" },
                "version": kr_controller::registry::SCHEMA_VERSION,
                "migrates_from": 1,
            }),
        ])
    }

    /// A release that lists the stores `stores` gives, as JSON.
    fn manifest_of(stores: Vec<serde_json::Value>) -> ReleaseManifest {
        let document = serde_json::json!({
            "signed": {
                "_type": "kalareach-release",
                "release": "0.2.0+bbbbbbbbbbbb",
                "sequence": "2",
                "commit": "4254aa6e62e585478ff8dcff5518f23c7263f4ce",
                "target": "aarch64-apple-darwin",
                "os_floor": { "system": "macos", "version": "14.0" },
                "protocol_version": { "major": 0, "minor": 48, "patch": 0 },
                "public_majors": [1],
                "retained_levels": ["0.48"],
                "shells": [],
                "agents": [],
                "dependencies": { "lock_sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "pinned": [], "vectors": [] },
                "stores": stores,
                "files": [],
            },
            "signatures": [],
        });
        ReleaseManifest::read_document(document.to_string().as_bytes()).expect("a manifest")
    }

    /// KR-REQ-26.10: a root only a command registered is looked at when the check runs, under the
    /// writers' lock, and not when it was listed: a root that did not exist then can exist now. In it
    /// the stores a command writes are read by name, and a daemon's store of the same recording kind
    /// is not; a root that cannot be looked at is named and does not refuse the switch.
    #[test]
    fn a_registered_root_is_looked_at_when_the_check_runs_and_only_for_the_stores_a_command_writes()
    {
        use std::os::unix::ffi::OsStrExt as _;

        let directory = tempfile::tempdir().expect("a directory");
        let store = kr_ipc::install::Store::at(directory.path().join("host"));
        store.create_directories().expect("the store");
        let state = directory.path().join("state");
        let mut registration = directory.path().join("run").as_os_str().as_bytes().to_vec();
        registration.push(0);
        registration.extend_from_slice(state.as_os_str().as_bytes());
        kr_ipc::paths::create_private_directory(&store.roots()).expect("the records");
        kr_ipc::paths::write_owner_only_file(
            &store.roots().join("0123456789abcdef.registered"),
            &registration,
        )
        .expect("a registration");
        let target = target();
        let writers = store
            .try_lock_writers()
            .expect("asks")
            .expect("no command is writing");

        // Registered when the root was not there: nothing to look at, and nothing to name.
        let checked = check(&target, &store, &[], &[], true, &writers);
        assert!(checked.refusals.is_empty() && checked.unreached.is_empty());

        // The command made the root and wrote its record after that: the check, which runs later,
        // finds it. A daemon's store in the same root, at a version the target does not read, is not
        // this store's to refuse a switch for.
        kr_ipc::paths::create_private_directory(&state).expect("the root");
        let environment_id = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        kr_ipc::paths::write_owner_only_file(
            &state.join("environment-id"),
            format!("{environment_id}\n").as_bytes(),
        )
        .expect("an identity");
        let paths = kr_ipc::paths::HostPaths::new(directory.path().join("run"), &state)
            .expect("the roots")
            .environment(environment_id);
        kr_ipc::paths::create_private_directory(&state.join("environments"))
            .expect("the environments");
        kr_ipc::paths::create_private_directory(paths.state_dir()).expect("the environment");
        kr_ipc::paths::write_owner_only_file(
            &state.join("shell-entries.json"),
            br#"{"version": 5}"#,
        )
        .expect("a record");
        kr_ipc::paths::write_owner_only_file(
            &paths.state_dir().join("machine-group"),
            br#"{"version": 9}"#,
        )
        .expect("a daemon's");
        let checked = check(&target, &store, &[], &[], true, &writers);
        assert_eq!(checked.refusals.len(), 1, "one record is out of range");
        assert!(
            checked.refusals[0].place.ends_with("shell-entries.json"),
            "and it is the command's"
        );

        // An identity that cannot be read puts the environment out of reach, named, and the records
        // of the state root itself are still looked at.
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                state.join("environment-id"),
                std::fs::Permissions::from_mode(0o666),
            )
            .expect("wider than owner-only");
        }
        let checked = check(&target, &store, &[], &[], true, &writers);
        assert_eq!(checked.refusals.len(), 1, "the state root's record is read");
        assert!(checked.refusals[0].place.ends_with("shell-entries.json"));
        assert_eq!(checked.unreached.len(), 1, "and the identity is named");

        // A root that is a file cannot be looked at: named, not refused.
        std::fs::remove_dir_all(&state).expect("the root goes");
        std::fs::write(&state, b"not a directory").expect("a file");
        let checked = check(&target, &store, &[], &[], true, &writers);
        assert!(checked.refusals.is_empty());
        assert_eq!(checked.unreached.len(), 1);
        assert_eq!(checked.unreached[0].state_root, state);

        // A registration that cannot be read refuses the switch, whatever the others say: the root
        // it names is not known to be safe.
        let damaged = store.roots().join("fedcba9876543210.registered");
        std::fs::write(&damaged, &registration).expect("a registration");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&damaged, std::fs::Permissions::from_mode(0o666))
                .expect("wider than owner-only");
        }
        let checked = check(&target, &store, &[], &[], true, &writers);
        assert_eq!(checked.refusals.len(), 1, "{:?}", checked.refusals.len());
        assert!(checked.refusals[0].store.contains("registered"));
        assert!(
            checked.refusals[0].place.ends_with("roots"),
            "and it names the records' directory"
        );
        assert!(matches!(&checked.refusals[0].why, Why::Unreadable(_)));
    }

    /// A JSON record states its version in its member; one that states none is at the version the
    /// manifest gives for that, and one whose member is not a whole number, or that is not JSON or
    /// not an object, cannot be shown to be in range and is refused. The configuration document is
    /// the exception, which no release can use when it cannot read it. A file that is
    /// not there is not checked.
    #[test]
    fn a_json_record_is_read_by_its_member_and_what_cannot_be_read_is_refused() {
        let directory = tempfile::tempdir().expect("a directory");
        let at = |text: &str| record(directory.path(), "record.json", text);
        let version =
            |path: &Path, absent: u32, lenient: bool| json(path, "version", absent, lenient);

        let read = |path: &Path, absent: u32, lenient: bool| version(path, absent, lenient).ok();
        assert_eq!(read(&at(r#"{"version": 3}"#), 0, false), Some(Some(3)));
        assert_eq!(read(&at(r#"{"other": 1}"#), 0, false), Some(Some(0)));
        assert_eq!(read(&at(r#"{"other": 1}"#), 1, true), Some(Some(1)));
        for refused in [
            r#"{"version": "3"}"#,
            r#"{"version": -1}"#,
            "[1]",
            "{ not JSON",
        ] {
            assert!(
                version(&at(refused), 0, false).is_err(),
                "{refused} cannot be read"
            );
            assert_eq!(
                read(&at(refused), 1, true),
                Some(None),
                "the configuration document is not refused for it: {refused}"
            );
        }
        // A whole number too large for any release to read is refused, not read as no version or as
        // the largest there is, which a range may reach.
        for lenient in [false, true] {
            assert!(
                version(&at(r#"{"version": 4294967296}"#), 0, lenient).is_err(),
                "a version no release reads is refused (lenient: {lenient})"
            );
        }
        assert_eq!(
            read(&directory.path().join("absent.json"), 0, false),
            Some(None)
        );
        let link = directory.path().join("link.json");
        std::os::unix::fs::symlink(at(r#"{"version": 1}"#), &link).expect("a link");
        assert!(
            version(&link, 0, false).is_err(),
            "a link is refused, not followed"
        );
    }

    /// A database records its version in a table or in SQLite's own `user_version`; one that
    /// records none, several, or is not a database cannot be shown to be in range and is refused,
    /// and one that is not there is not checked.
    #[test]
    fn a_database_is_read_by_its_table_or_its_user_version_and_what_cannot_be_read_is_refused() {
        use kr_controller::registry::{RecordedIn, recorded_version};

        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("store.sqlite");
        let connection = rusqlite_open(&path);
        connection
            .execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES (4);
                 PRAGMA user_version = 9;",
            )
            .expect("a database");
        drop(connection);
        let table = || recorded_version(&path, RecordedIn::Table("schema_version"));
        assert_eq!(table().expect("reads"), Some(4));
        assert_eq!(
            recorded_version(&path, RecordedIn::UserVersion).expect("reads"),
            Some(9)
        );
        let both = rusqlite_open(&path);
        both.execute("INSERT INTO schema_version (version) VALUES (5)", [])
            .expect("a second row");
        drop(both);
        assert!(table().is_err(), "two versions are refused");
        assert!(
            recorded_version(&path, RecordedIn::Table("no_such_table")).is_err(),
            "a table that is not there is refused"
        );
        let empty = directory.path().join("empty.sqlite");
        std::fs::write(&empty, b"").expect("an empty file");
        assert!(recorded_version(&empty, RecordedIn::Table("schema_version")).is_err());
        assert_eq!(
            recorded_version(
                &directory.path().join("absent.sqlite"),
                RecordedIn::Table("schema_version")
            )
            .expect("reads"),
            None
        );
    }

    /// A directory of records is listed, by the extension the store names, and one that cannot be
    /// listed is a store that cannot be read: only a directory that is not there holds no record.
    #[test]
    fn a_directory_of_records_that_cannot_be_listed_is_refused_and_one_that_is_not_there_is_not() {
        let listed = |path: &str| ReleaseStore {
            store: "records".to_owned(),
            scope: StoreScope::StateRoot,
            path: path.to_owned(),
            recording: Recording::JsonMember {
                member: "version".to_owned(),
                absent: 0,
            },
            version: 1,
            migrates_from: 0,
            reads_through: None,
        };
        let directory = tempfile::tempdir().expect("a directory");
        let records = directory.path().join("records");
        assert!(
            files(directory.path(), &listed("records/*.json"))
                .expect("no directory holds no record")
                .is_empty()
        );
        std::fs::create_dir(&records).expect("a directory");
        record(&records, "one.json", "{}");
        record(&records, "two.answer", "");
        record(&records, ".hidden.json", "{}");
        record(&records, "note.txt", "");
        assert_eq!(
            files(directory.path(), &listed("records/*.json")).expect("lists"),
            vec![records.join("one.json")]
        );
        assert_eq!(
            files(directory.path(), &listed("records/*.answer")).expect("lists"),
            vec![records.join("two.answer")]
        );
        // A file where the directory belongs cannot be listed.
        std::fs::remove_dir_all(&records).expect("removed");
        std::fs::write(&records, b"not a directory").expect("a file");
        assert!(files(directory.path(), &listed("records/*.json")).is_err());
    }

    /// A record in KR-CBOR-1 states its version in its member, as a JSON record does: one that
    /// states none is at the version the manifest gives for that, and one that is not a map, whose
    /// member is not a whole number or is larger than any release reads cannot be shown to be in
    /// range and is refused. A file that is not there is not checked.
    #[test]
    fn a_cbor_record_is_read_by_its_member_and_what_cannot_be_read_is_refused() {
        use kr_cbor::{CanonicalMap, CanonicalValue, encode};

        let directory = tempfile::tempdir().expect("a directory");
        let written = |name: &str, value: CanonicalValue| {
            let path = directory.path().join(name);
            std::fs::write(&path, encode(&value)).expect("a record");
            path
        };
        let map = |entries: Vec<(&str, CanonicalValue)>| {
            CanonicalValue::Map(
                CanonicalMap::from_entries(
                    entries
                        .into_iter()
                        .map(|(key, value)| (key.to_owned(), value)),
                )
                .expect("a map"),
            )
        };
        let integer = |value: i128| CanonicalValue::integer(value).expect("an integer");
        let read = |path: &Path| cbor(path, "version", 0).ok();
        assert_eq!(
            read(&written("one", map(vec![("version", integer(3))]))),
            Some(Some(3))
        );
        assert_eq!(
            read(&written("none", map(vec![("other", integer(1))]))),
            Some(Some(0))
        );
        for (name, refused) in [
            ("text", map(vec![("version", CanonicalValue::text("3"))])),
            ("negative", map(vec![("version", integer(-1))])),
            ("large", map(vec![("version", integer(4_294_967_296))])),
            ("array", CanonicalValue::Array(vec![integer(1)])),
        ] {
            assert!(
                cbor(&written(name, refused), "version", 0).is_err(),
                "{name} cannot be read"
            );
        }
        let torn = directory.path().join("torn");
        std::fs::write(&torn, [0xa1, 0x67]).expect("a torn record");
        assert!(cbor(&torn, "version", 0).is_err());
        assert_eq!(
            cbor(&directory.path().join("absent"), "version", 0).ok(),
            Some(None)
        );
    }

    /// KR-REQ-18.06, KR-REQ-26.10: a release that names no store of applied organisation policies
    /// ignores them, so a switch to it is refused for each environment whose policies state an
    /// adapter list, naming the organisations. A release that names the store, a policy that
    /// states no list and an environment with no policy lift nothing; a file that cannot be read
    /// is refused, because the lists it states are not known.
    #[test]
    fn a_release_that_would_ignore_an_applied_adapter_list_is_refused_naming_its_organisations() {
        use kr_protocol::ids::{AuthorityRevision, OrganisationPolicyRevision, PluginId};
        use kr_protocol::scalars::{CanonicalSet, Nullable, Uuid};

        let policy = |byte: u8, list: Option<&str>| applied::StoredAppliedPolicy {
            organisation_id: OrganisationId::new(Uuid::from_bytes([byte; 16])),
            enrolment_revision: AuthorityRevision::new(1),
            organisation_policy_revision: OrganisationPolicyRevision::new(1),
            adapter_allowlist: Nullable(list.map(|name| {
                std::iter::once(PluginId::new(name).expect("a plugin identifier"))
                    .collect::<CanonicalSet<_>>()
            })),
        };
        let without = target();
        let with = target_listing(&[(
            applied::STORE_NAME,
            "environment",
            "organisation-policy.json",
        )]);
        let environment = EnvironmentId::new(kr_ipc::new_uuid());
        let directory = tempfile::tempdir().expect("a directory");
        let state = directory.path();
        let looked = |target: &ReleaseManifest| lifted_lists(target, &[(environment, state)]);

        assert!(looked(&without).is_empty(), "an environment with no policy");

        applied::write(state, &[policy(1, None)]).expect("a policy that states no list");
        assert!(looked(&without).is_empty(), "a policy that states no list");

        applied::write(
            state,
            &[policy(1, None), policy(2, Some("kalareach/codex"))],
        )
        .expect("two policies");
        let refused = looked(&without);
        assert_eq!(refused.len(), 1, "one environment is refused");
        assert!(
            matches!(&refused[0].why, Why::AppliedLists(named) if *named == [policy(2, None).organisation_id]),
            "and names the organisation that states a list, not the one that states none"
        );
        assert_eq!(refused[0].environment, Some(environment));
        assert_eq!(refused[0].place, applied::file_in(state));
        assert!(
            looked(&with).is_empty(),
            "a release that names the store applies the list"
        );

        kr_ipc::paths::write_owner_only_file(&applied::file_in(state), b"{ not a record")
            .expect("a damaged file");
        let refused = looked(&without);
        assert!(
            matches!(refused.as_slice(), [one] if matches!(one.why, Why::Unreadable(_))),
            "a file that cannot be read is refused"
        );
        assert!(looked(&with).is_empty());
    }

    /// KR-REQ-13.11: a release that names no store of saved launch commands ignores the file, so a
    /// switch to it is not refused for it, whatever the file holds. A release that names the store
    /// reads it at the version it writes, and refuses a file above that, so the case would fail if
    /// the check looked at the store without the target naming it.
    #[test]
    fn a_release_that_does_not_name_the_launch_commands_store_ignores_it_and_is_not_refused() {
        let directory = tempfile::tempdir().expect("a directory");
        let store = kr_ipc::install::Store::at(directory.path().join("host"));
        store.create_directories().expect("the store");
        let state = directory.path().join("state");
        let environment_id = EnvironmentId::new(kr_ipc::new_uuid());
        let host =
            kr_ipc::paths::HostPaths::new(directory.path().join("run"), &state).expect("the roots");
        let environment = Environment {
            environment_id,
            paths: host.environment(environment_id),
            host,
        };
        kr_ipc::paths::create_private_directory(&state).expect("the root");
        kr_ipc::paths::create_private_directory(&state.join("environments"))
            .expect("the environments");
        kr_ipc::paths::create_private_directory(environment.paths.state_dir())
            .expect("the environment");
        let writers = store
            .try_lock_writers()
            .expect("asks")
            .expect("no command is writing");
        let without = target();
        let with = target_listing(&[(
            kr_controller::launch_commands::STORE_NAME,
            "environment",
            kr_controller::launch_commands::FILE_NAME,
        )]);
        let looked = |target: &ReleaseManifest| {
            check(target, &store, &[&environment], &[], false, &writers).refusals
        };

        // Two saved commands: the file is at the version the code writes.
        let command = |label: &str, arguments: &[&str]| kr_protocol::launch_commands::NamedLaunch {
            label: label.to_owned(),
            program: "claude".to_owned(),
            arguments: arguments.iter().map(|word| (*word).to_owned()).collect(),
        };
        let first = kr_controller::launch_commands::save(
            environment.paths.state_dir(),
            0,
            &command("Claude", &["--resume"]),
        )
        .expect("a first save");
        kr_controller::launch_commands::save(
            environment.paths.state_dir(),
            first.stored.revision,
            &command("Second", &[]),
        )
        .expect("a second save");
        let file = environment
            .paths
            .state_dir()
            .join(kr_controller::launch_commands::FILE_NAME);
        assert!(looked(&without).is_empty(), "a release that names no store");
        assert!(looked(&with).is_empty(), "and one that reads this version");

        // A file at a version above what any release writes: only the release that names the
        // store looks at it.
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).expect("the file")).expect("a record");
        assert_eq!(
            record["version"], 1,
            "the file states its version as a member"
        );
        record["version"] = serde_json::json!(2);
        kr_ipc::paths::write_owner_only_file(&file, &serde_json::to_vec(&record).expect("bytes"))
            .expect("a later file");
        assert!(
            looked(&without).is_empty(),
            "a release that names no store is not refused for a file it never reads"
        );
        let refused = looked(&with);
        assert!(
            matches!(
                refused.as_slice(),
                [one] if one.store == kr_controller::launch_commands::STORE_NAME
                    && one.place == file
            ),
            "a release that names the store refuses a version it does not read"
        );
    }

    fn rusqlite_open(path: &Path) -> rusqlite::Connection {
        rusqlite::Connection::open(path).expect("opens")
    }

    /// A release reads a store up to the version it writes and, for a store it says so of, the one
    /// version above that it reads through without writing it; a version above either is refused
    /// and names the highest the release reads.
    #[test]
    fn a_store_one_version_above_what_a_release_writes_is_read_when_it_reads_through_and_not_otherwise()
     {
        let directory = tempfile::tempdir().expect("a directory");
        let file = directory.path().join("delivery.sqlite3");
        let connection = rusqlite_open(&file);
        connection
            .execute_batch(
                "CREATE TABLE delivery_schema (version INTEGER NOT NULL);
                 INSERT INTO delivery_schema (version) VALUES (11);",
            )
            .expect("a database");
        drop(connection);
        let listed = |reads_through| ReleaseStore {
            store: "delivery".to_owned(),
            scope: StoreScope::Environment,
            path: "delivery.sqlite3".to_owned(),
            recording: Recording::SqliteTable {
                table: "delivery_schema".to_owned(),
            },
            version: 10,
            migrates_from: 6,
            reads_through,
        };
        // Not read by a release that writes 10 and says nothing of 11.
        let Some(Why::Version { found, highest, .. }) = look(&listed(None), &file, false) else {
            panic!("a store above the release's version was accepted");
        };
        assert_eq!((found, highest), (11, 10));
        // Read by one that reads through 11, and the version above that is not.
        assert!(look(&listed(Some(11)), &file, false).is_none());
        let connection = rusqlite_open(&file);
        connection
            .execute("UPDATE delivery_schema SET version = 12", [])
            .expect("a newer version");
        drop(connection);
        let Some(Why::Version { found, highest, .. }) = look(&listed(Some(11)), &file, false)
        else {
            panic!("a store above what the release reads through was accepted");
        };
        assert_eq!((found, highest), (12, 11));
    }

    /// A surveyed environment under `temp`.
    fn environment_of(temp: &kr_ipc::testing::TempHost) -> Environment {
        Environment {
            environment_id: temp.environment_id(),
            paths: temp.environment(),
            host: temp.paths().clone(),
        }
    }

    /// A journal the release before this one cannot read is at the current version, and no step
    /// brings it back. The journal at the version of the paste settlements is the one a rollback
    /// lowers, and only its version moves.
    #[test]
    fn a_reader_through_six_needs_only_seven_lowered_and_a_failed_write_is_retryable() {
        use kr_transfer::store::{BEFORE_OFFERS_VERSION, BEFORE_PASTES_VERSION, SCHEMA_VERSION};

        let temp = kr_ipc::testing::TempHost::create();
        let environment = environment_of(&temp);
        let target = manifest_of(vec![serde_json::json!({
            "store": "transfers",
            "scope": "environment",
            "path": "transfers/transfers.sqlite",
            "recording": { "kind": "sqlite_table", "table": "schema_version" },
            "version": 5,
            "migrates_from": 1,
            "reads_through": 6,
        })]);
        let listed = &target.stores[0];
        let journal = environment.paths.state_dir().join(&listed.path);
        let mut done = Vec::new();
        let lower = |done: &mut Vec<LoweredJournal>| {
            bring_the_journals_back(&target, &[&environment], done)
        };
        lower(&mut done).expect("missing journal");
        assert!(done.is_empty() && !journal.exists());
        std::fs::create_dir_all(journal.parent().expect("parent")).expect("transfers");
        let open = || {
            kr_transfer::store::Store::open(&journal, environment.environment_id).expect("opens")
        };
        drop(open());
        let version = || {
            rusqlite_open(&journal)
                .query_row("SELECT version FROM schema_version", [], |row| {
                    row.get::<_, i64>(0)
                })
                .expect("version")
        };
        let execute = |sql: &str| rusqlite_open(&journal).execute_batch(sql).expect("fixture");
        assert_eq!(version(), SCHEMA_VERSION);
        execute(
            "INSERT INTO paste_settlements
                 (actor_id, action_id, session_id, draft_id, transfer_id, attempt,
                  payload_digest, product, foreground_group, outcome, draft_revision,
                  recorded_at_ms, shown_revision, binding_occurrence, open_request)
             VALUES ('a', zeroblob(16), zeroblob(16), zeroblob(16), zeroblob(16), 1,
                     zeroblob(32), 'test', 1, 'pasted', 8, 1000, 7, 4, 1);",
        );
        let retained = || {
            let count: i64 = rusqlite_open(&journal)
                .query_row(
                    "SELECT COUNT(*) FROM paste_settlements WHERE outcome = 'pasted'
                     AND draft_revision = 8 AND shown_revision = 7
                     AND binding_occurrence = 4 AND open_request = 1",
                    [],
                    |row| row.get(0),
                )
                .expect("settlement");
            assert_eq!(count, 1);
        };
        // At the current version no step goes back: the release refuses the journal, and lowering
        // it moves nothing.
        assert!(matches!(
            look(listed, &journal, false),
            Some(Why::Version { .. })
        ));
        lower(&mut done).expect("no step back from the current version");
        assert!(done.is_empty());
        assert_eq!(version(), SCHEMA_VERSION);
        assert!(matches!(
            look(listed, &journal, false),
            Some(Why::Version { .. })
        ));
        retained();
        // At the version of the paste settlements the journal is lowered, and a failed write
        // leaves it where it was.
        execute(&format!(
            "UPDATE schema_version SET version = {BEFORE_OFFERS_VERSION};
             CREATE TRIGGER refuse_lower BEFORE UPDATE ON schema_version
             BEGIN SELECT RAISE(ABORT, 'refuse version write'); END;"
        ));
        assert!(matches!(
            look(listed, &journal, false),
            Some(Why::Version { .. })
        ));
        assert!(lower(&mut done).is_err());
        assert!(done.is_empty());
        assert_eq!(version(), BEFORE_OFFERS_VERSION);
        retained();
        execute("DROP TRIGGER refuse_lower;");
        lower(&mut done).expect("retry");
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].environment, environment.environment_id);
        assert_eq!(
            (done[0].from, done[0].to),
            (BEFORE_OFFERS_VERSION, BEFORE_PASTES_VERSION)
        );
        assert_eq!(version(), BEFORE_PASTES_VERSION);
        assert!(look(listed, &journal, false).is_none());
        retained();
        lower(&mut done).expect("already lowered");
        assert_eq!(done.len(), 1);
        drop(open());
        assert_eq!(version(), SCHEMA_VERSION);
        retained();
        execute("UPDATE schema_version SET version = 6;");
        lower(&mut done).expect("reads through six");
        assert_eq!(done.len(), 1);
        assert_eq!(version(), 6);
        assert!(look(listed, &journal, false).is_none());
    }

    /// What a person is told of each refusal in `checked`.
    fn told(checked: &Checked, target: &ReleaseManifest) -> Vec<String> {
        checked
            .refusals
            .iter()
            .map(|refusal| refusal.said(target).to_string())
            .collect()
    }

    /// KR-REQ-26.10, KR-REQ-09.22: a release that lists the configuration store below the version
    /// where the owner's limits arrived refuses a document with the `limits` member whole, in any
    /// form, so a switch to it is refused for each configuration file the check finds that has the
    /// member: the one in the environment's own directory, one in a directory its daemon said, one a
    /// command recorded and one in an environment only a command registered. A file without the
    /// member, and a release that reads the member, are not refused.
    #[test]
    fn a_release_that_does_not_read_the_limits_is_refused_for_each_configuration_file_that_names_them()
     {
        let directory = tempfile::tempdir().expect("a directory");
        let store = kr_ipc::install::Store::at(directory.path().join("host"));
        store.create_directories().expect("the store");
        let temp = kr_ipc::testing::TempHost::create();
        let environment = environment_of(&temp);
        let published = directory.path().join("published");
        let recorded = directory.path().join("recorded");
        for place in [&published, &recorded] {
            std::fs::create_dir_all(place).expect("a directory");
        }
        store
            .record_document(environment.environment_id, &recorded.join("config.json"))
            .expect("a recorded document");
        let registered = kr_ipc::testing::TempHost::create();
        {
            use std::os::unix::ffi::OsStrExt as _;

            let mut registration = registered
                .paths()
                .runtime_root()
                .as_os_str()
                .as_bytes()
                .to_vec();
            registration.push(0);
            registration.extend_from_slice(registered.paths().state_root().as_os_str().as_bytes());
            kr_ipc::paths::create_private_directory(&store.roots()).expect("the records");
            kr_ipc::paths::write_owner_only_file(
                &store.roots().join("0123456789abcdef.registered"),
                &registration,
            )
            .expect("a registration");
        }
        let writers = store
            .try_lock_writers()
            .expect("asks")
            .expect("no command is writing");
        let published_for = [(environment.environment_id, published.clone())];
        let looked = |target: &ReleaseManifest| {
            check(
                target,
                &store,
                &[&environment],
                &published_for,
                false,
                &writers,
            )
        };

        let places = [
            (
                environment.paths.state_dir().join("config.json"),
                environment.environment_id,
            ),
            (published.join("config.json"), environment.environment_id),
            (recorded.join("config.json"), environment.environment_id),
            (
                registered.environment().state_dir().join("config.json"),
                registered.environment_id(),
            ),
        ];
        let write = |texts: [&str; 4]| {
            for ((place, _), text) in places.iter().zip(texts) {
                kr_ipc::paths::write_owner_only_file(place, text.as_bytes()).expect("a document");
            }
        };
        let without = target_reading_configuration(4, 5);
        let reading = target_reading_configuration(5, 6);

        write([r#"{"version": 5}"#; 4]);
        let checked = looked(&without);
        assert!(
            checked.refusals.is_empty(),
            "no member, no refusal: {:?}",
            told(&checked, &without)
        );

        // The member in a form for each place: a value, null, an empty object, and with no version.
        write([
            r#"{"version": 5, "ceilings": {"limits": {"outstanding_mutations": 8}}}"#,
            r#"{"version": 5, "ceilings": {"limits": null}}"#,
            r#"{"version": 4, "ceilings": {"limits": {}}}"#,
            r#"{"ceilings": {"session_limit": 2, "limits": {"send_queue_bytes": 1048576}}}"#,
        ]);
        let checked = looked(&without);
        let said = told(&checked, &without);
        assert_eq!(checked.refusals.len(), 4, "one for each file: {said:?}");
        for (place, environment_id) in &places {
            let refusals: Vec<_> = said
                .iter()
                .filter(|said| said.contains(&place.display().to_string()))
                .collect();
            assert_eq!(
                refusals.len(),
                1,
                "{} is refused once: {said:?}",
                place.display()
            );
            for part in [
                format!("configuration of environment {environment_id} at "),
                "sets limits (ceilings.limits)".to_owned(),
                "0.2.0+bbbbbbbbbbbb".to_owned(),
                "run `kr doctor` with the control daemon running".to_owned(),
            ] {
                assert!(refusals[0].contains(&part), "{part}: {}", refusals[0]);
            }
        }
        let checked = looked(&reading);
        assert!(
            checked.refusals.is_empty(),
            "a release that lists the version where the limits arrived reads them: {:?}",
            told(&checked, &reading)
        );
    }

    /// KR-REQ-26.10, KR-REQ-09.22: a release that does not read the limits is refused for the
    /// accepted copy that the registry records when it names them, as it is for the file: the daemon
    /// of that release would refuse the copy whole and not start. The copy is read after what a
    /// daemon that ended by a signal left in the registry's log is taken in, so a copy that stands
    /// in the log alone is found. A copy without the member, no copy, a registry of a shape before
    /// the copy was kept and a release that reads the member are not refused.
    #[test]
    fn a_release_that_does_not_read_the_limits_is_refused_for_an_accepted_copy_that_names_them() {
        use kr_controller::registry::{AcceptedConfiguration, Registry};

        let directory = tempfile::tempdir().expect("a directory");
        let store = kr_ipc::install::Store::at(directory.path().join("host"));
        store.create_directories().expect("the store");
        let temp = kr_ipc::testing::TempHost::create();
        let environment = environment_of(&temp);
        let database = environment.paths.registry_database();
        let writers = store
            .try_lock_writers()
            .expect("asks")
            .expect("no command is writing");
        let without = target_reading_configuration(4, 5);
        let reading = target_reading_configuration(5, 6);
        let looked =
            |target: &ReleaseManifest| check(target, &store, &[&environment], &[], false, &writers);
        let accept = |document: Option<&str>| {
            let mut registry =
                Registry::open(&database, environment.environment_id).expect("a registry");
            registry
                .record_accepted_configuration(&AcceptedConfiguration {
                    revision: 1,
                    document: document.map(str::to_owned),
                })
                .expect("records the copy");
        };
        let clean = r#"{"version": 5, "ceilings": {"session_limit": 2}}"#;
        let holding = r#"{"version": 5, "ceilings": {"limits": {"outstanding_mutations": 8}}}"#;

        accept(None);
        assert!(looked(&without).refusals.is_empty(), "no copy");
        accept(Some(clean));
        assert!(
            looked(&without).refusals.is_empty(),
            "a copy without the member"
        );

        // The copy in the registry's log alone, as a daemon that a signal ended leaves it: the
        // file holds the copy without the member.
        let mut registry =
            Registry::open(&database, environment.environment_id).expect("a registry");
        registry
            .record_accepted_configuration(&AcceptedConfiguration {
                revision: 2,
                document: Some(holding.to_owned()),
            })
            .expect("records the copy");
        let beside = |suffix: &str| {
            let mut named = database.as_os_str().to_owned();
            named.push(suffix);
            PathBuf::from(named)
        };
        let log = beside("-wal");
        let image = directory.path().join("image");
        std::fs::create_dir_all(&image).expect("a directory");
        let bytes = |from: &Path, to: &Path| {
            std::fs::write(to, std::fs::read(from).expect("reads")).expect("writes");
        };
        bytes(&database, &image.join("registry"));
        bytes(&log, &image.join("registry-wal"));
        drop(registry);
        bytes(&image.join("registry"), &database);
        bytes(&image.join("registry-wal"), &log);
        let _ = std::fs::remove_file(beside("-shm"));
        assert!(
            std::fs::metadata(&log).expect("the log").len() > 0,
            "the copy is in the log"
        );
        let file_alone: Option<String> = kr_controller::registry::open_immutable(&database)
            .expect("opens")
            .query_row("SELECT accepted_document FROM environment", [], |row| {
                row.get(0)
            })
            .expect("reads");
        assert_eq!(
            file_alone.as_deref(),
            Some(clean),
            "the file alone has none"
        );

        let checked = looked(&without);
        let said = told(&checked, &without);
        assert_eq!(checked.refusals.len(), 1, "{said:?}");
        for part in [
            format!("registry of environment {} at ", environment.environment_id),
            database.display().to_string(),
            "records an accepted configuration that sets limits (ceilings.limits)".to_owned(),
            "0.2.0+bbbbbbbbbbbb".to_owned(),
            "the control daemon would not start".to_owned(),
            "records the file as accepted".to_owned(),
        ] {
            assert!(said[0].contains(&part), "{part}: {}", said[0]);
        }
        assert!(
            looked(&reading).refusals.is_empty(),
            "a release that reads the member is not refused"
        );

        // A registry of a shape before the copy was kept has none to refuse for.
        rusqlite_open(&database)
            .execute_batch("ALTER TABLE environment DROP COLUMN accepted_document;")
            .expect("an earlier shape");
        assert!(
            looked(&without).refusals.is_empty(),
            "{:?}",
            told(&looked(&without), &without)
        );
    }

    /// KR-REQ-26.10, KR-REQ-09.22: a source that cannot be checked for the limits is refused, and
    /// never taken to have none: a configuration file and an accepted copy that are not JSON, and
    /// a registry that has no table of environments. A release that reads every member of the
    /// document, the limits and the platform proxy switch, does not need to know.
    #[test]
    fn a_source_that_cannot_be_checked_for_the_limits_is_refused() {
        use kr_controller::registry::{AcceptedConfiguration, Registry};

        let directory = tempfile::tempdir().expect("a directory");
        let store = kr_ipc::install::Store::at(directory.path().join("host"));
        store.create_directories().expect("the store");
        let temp = kr_ipc::testing::TempHost::create();
        let environment = environment_of(&temp);
        let writers = store
            .try_lock_writers()
            .expect("asks")
            .expect("no command is writing");
        let without = target_reading_configuration(4, 5);
        let reading = target_reading_configuration(6, 7);
        let looked =
            |target: &ReleaseManifest| check(target, &store, &[&environment], &[], false, &writers);
        let file = environment.paths.state_dir().join("config.json");
        let database = environment.paths.registry_database();

        kr_ipc::paths::write_owner_only_file(&file, b"{ not a document").expect("a file");
        let checked = looked(&without);
        let said = told(&checked, &without);
        assert_eq!(checked.refusals.len(), 1, "{said:?}");
        for part in [
            file.display().to_string(),
            "cannot be read".to_owned(),
            "whether it sets limits (ceilings.limits) is not known".to_owned(),
        ] {
            assert!(said[0].contains(&part), "{part}: {}", said[0]);
        }
        assert!(
            looked(&reading).refusals.is_empty(),
            "a release that reads every member does not need to know"
        );
        std::fs::remove_file(&file).expect("the file goes");
        assert!(looked(&without).refusals.is_empty(), "no file, no refusal");

        let mut registry =
            Registry::open(&database, environment.environment_id).expect("a registry");
        registry
            .record_accepted_configuration(&AcceptedConfiguration {
                revision: 1,
                document: Some("{ not a document".to_owned()),
            })
            .expect("records the copy");
        drop(registry);
        let checked = looked(&without);
        let said = told(&checked, &without);
        assert_eq!(checked.refusals.len(), 1, "{said:?}");
        for part in [
            database.display().to_string(),
            "cannot be read".to_owned(),
            "whether it sets limits (ceilings.limits) is not known".to_owned(),
        ] {
            assert!(said[0].contains(&part), "{part}: {}", said[0]);
        }
        assert!(looked(&reading).refusals.is_empty());

        // A registry that records a version and has no table of environments.
        std::fs::remove_file(&database).expect("the registry goes");
        rusqlite_open(&database)
            .execute_batch(&format!(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES ({});",
                kr_controller::registry::SCHEMA_VERSION
            ))
            .expect("a database");
        let checked = looked(&without);
        let said = told(&checked, &without);
        assert_eq!(checked.refusals.len(), 1, "{said:?}");
        assert!(said[0].contains("cannot be read"), "{}", said[0]);
        assert!(looked(&reading).refusals.is_empty());
    }

    /// KR-REQ-10.02: a release that lists the configuration store below the version where the
    /// platform proxy switch arrived refuses a document with the `platform_proxy` member in
    /// `network` whole, in any form, so a switch to it is refused for a configuration file that has
    /// the member. A file without it, one that names the owner's limits and nothing else, and a
    /// release that lists the version where the switch arrived, are not refused. A release that
    /// reads neither member refuses a file that holds both once, for the member it met first.
    #[test]
    fn a_release_that_does_not_read_the_platform_proxy_switch_is_refused_for_a_configuration_file_that_names_it()
     {
        let directory = tempfile::tempdir().expect("a directory");
        let store = kr_ipc::install::Store::at(directory.path().join("host"));
        store.create_directories().expect("the store");
        let temp = kr_ipc::testing::TempHost::create();
        let environment = environment_of(&temp);
        let writers = store
            .try_lock_writers()
            .expect("asks")
            .expect("no command is writing");
        let without = target_reading_configuration(5, 6);
        let reading = target_reading_configuration(6, 7);
        let looked =
            |target: &ReleaseManifest| check(target, &store, &[&environment], &[], false, &writers);
        let file = environment.paths.state_dir().join("config.json");
        let write = |text: &str| {
            kr_ipc::paths::write_owner_only_file(&file, text.as_bytes()).expect("a document");
        };

        for text in [
            r#"{"version": 6}"#,
            r#"{"version": 6, "network": {}}"#,
            r#"{"version": 6, "ceilings": {"limits": {"outstanding_mutations": 8}}}"#,
            r#"{"version": 6, "voice": {"platform_proxy": true}}"#,
        ] {
            write(text);
            let checked = looked(&without);
            assert!(
                checked.refusals.is_empty(),
                "{text} names no switch: {:?}",
                told(&checked, &without)
            );
        }

        // The member in a form each: a value either way, null, an empty object, and with no version
        // and with the version before it arrived.
        for text in [
            r#"{"version": 6, "network": {"platform_proxy": true}}"#,
            r#"{"version": 6, "network": {"platform_proxy": false}}"#,
            r#"{"version": 6, "network": {"platform_proxy": null}}"#,
            r#"{"version": 6, "network": {"platform_proxy": {}}}"#,
            r#"{"network": {"platform_proxy": true}}"#,
            r#"{"version": 5, "ceilings": {"session_limit": 2}, "network": {"platform_proxy": true}}"#,
        ] {
            write(text);
            let checked = looked(&without);
            let said = told(&checked, &without);
            assert_eq!(checked.refusals.len(), 1, "{text}: {said:?}");
            for part in [
                format!(
                    "configuration of environment {} at ",
                    environment.environment_id
                ),
                file.display().to_string(),
                "sets the platform proxy switch (network.platform_proxy)".to_owned(),
                "0.2.0+bbbbbbbbbbbb".to_owned(),
                "run `kr doctor` with the control daemon running".to_owned(),
            ] {
                assert!(said[0].contains(&part), "{part}: {}", said[0]);
            }
            let checked = looked(&reading);
            assert!(
                checked.refusals.is_empty(),
                "a release that lists the version where the switch arrived reads it: {:?}",
                told(&checked, &reading)
            );
        }

        write(r#"{"version": 5, "ceilings": {"limits": {}}, "network": {"platform_proxy": true}}"#);
        let neither = target_reading_configuration(4, 5);
        let checked = looked(&neither);
        let said = told(&checked, &neither);
        assert_eq!(checked.refusals.len(), 1, "once for the file: {said:?}");
        assert!(
            said[0].contains("sets limits (ceilings.limits)"),
            "the member met first: {}",
            said[0]
        );
        let checked = looked(&without);
        let said = told(&checked, &without);
        assert_eq!(checked.refusals.len(), 1, "{said:?}");
        assert!(
            said[0].contains("sets the platform proxy switch (network.platform_proxy)"),
            "{}",
            said[0]
        );
    }

    /// KR-REQ-10.02: a release that does not read the platform proxy switch is refused for the
    /// accepted copy that the registry records when it names the member, as it is for the file: the
    /// daemon of that release would refuse the copy whole and not start. A copy without the member,
    /// no copy, a copy that names only the owner's limits and a release that reads the member are
    /// not refused.
    #[test]
    fn a_release_that_does_not_read_the_platform_proxy_switch_is_refused_for_an_accepted_copy_that_names_it()
     {
        use kr_controller::registry::{AcceptedConfiguration, Registry};

        let directory = tempfile::tempdir().expect("a directory");
        let store = kr_ipc::install::Store::at(directory.path().join("host"));
        store.create_directories().expect("the store");
        let temp = kr_ipc::testing::TempHost::create();
        let environment = environment_of(&temp);
        let database = environment.paths.registry_database();
        let writers = store
            .try_lock_writers()
            .expect("asks")
            .expect("no command is writing");
        let without = target_reading_configuration(5, 6);
        let reading = target_reading_configuration(6, 7);
        let looked =
            |target: &ReleaseManifest| check(target, &store, &[&environment], &[], false, &writers);
        let accept = |document: Option<&str>| {
            let mut registry =
                Registry::open(&database, environment.environment_id).expect("a registry");
            registry
                .record_accepted_configuration(&AcceptedConfiguration {
                    revision: 1,
                    document: document.map(str::to_owned),
                })
                .expect("records the copy");
        };

        accept(None);
        assert!(looked(&without).refusals.is_empty(), "no copy");
        for copy in [
            r#"{"version": 6, "ceilings": {"session_limit": 2}}"#,
            r#"{"version": 6, "ceilings": {"limits": {"outstanding_mutations": 8}}}"#,
        ] {
            accept(Some(copy));
            assert!(
                looked(&without).refusals.is_empty(),
                "{copy} names no switch"
            );
        }

        accept(Some(
            r#"{"version": 6, "network": {"platform_proxy": false}}"#,
        ));
        let checked = looked(&without);
        let said = told(&checked, &without);
        assert_eq!(checked.refusals.len(), 1, "{said:?}");
        for part in [
            format!("registry of environment {} at ", environment.environment_id),
            database.display().to_string(),
            "records an accepted configuration that sets the platform proxy switch \
             (network.platform_proxy)"
                .to_owned(),
            "0.2.0+bbbbbbbbbbbb".to_owned(),
            "the control daemon would not start".to_owned(),
            "records the file as accepted".to_owned(),
        ] {
            assert!(said[0].contains(&part), "{part}: {}", said[0]);
        }
        assert!(
            looked(&reading).refusals.is_empty(),
            "a release that reads the member is not refused"
        );
    }

    /// KR-REQ-10.02: a source that cannot be checked for the platform proxy switch is refused, and
    /// never taken to have none: a configuration file and an accepted copy that are not JSON.
    #[test]
    fn a_source_that_cannot_be_checked_for_the_platform_proxy_switch_is_refused() {
        use kr_controller::registry::{AcceptedConfiguration, Registry};

        let directory = tempfile::tempdir().expect("a directory");
        let store = kr_ipc::install::Store::at(directory.path().join("host"));
        store.create_directories().expect("the store");
        let temp = kr_ipc::testing::TempHost::create();
        let environment = environment_of(&temp);
        let writers = store
            .try_lock_writers()
            .expect("asks")
            .expect("no command is writing");
        let without = target_reading_configuration(5, 6);
        let reading = target_reading_configuration(6, 7);
        let looked =
            |target: &ReleaseManifest| check(target, &store, &[&environment], &[], false, &writers);
        let file = environment.paths.state_dir().join("config.json");
        let database = environment.paths.registry_database();
        let unknown =
            "whether it sets the platform proxy switch (network.platform_proxy) is not known";

        kr_ipc::paths::write_owner_only_file(&file, b"{ not a document").expect("a file");
        let checked = looked(&without);
        let said = told(&checked, &without);
        assert_eq!(checked.refusals.len(), 1, "{said:?}");
        for part in [
            file.display().to_string(),
            "cannot be read".to_owned(),
            unknown.to_owned(),
        ] {
            assert!(said[0].contains(&part), "{part}: {}", said[0]);
        }
        assert!(
            looked(&reading).refusals.is_empty(),
            "a release that reads the member does not need to know"
        );
        std::fs::remove_file(&file).expect("the file goes");
        assert!(looked(&without).refusals.is_empty(), "no file, no refusal");

        let mut registry =
            Registry::open(&database, environment.environment_id).expect("a registry");
        registry
            .record_accepted_configuration(&AcceptedConfiguration {
                revision: 1,
                document: Some("{ not a document".to_owned()),
            })
            .expect("records the copy");
        drop(registry);
        let checked = looked(&without);
        let said = told(&checked, &without);
        assert_eq!(checked.refusals.len(), 1, "{said:?}");
        for part in [
            database.display().to_string(),
            "cannot be read".to_owned(),
            unknown.to_owned(),
        ] {
            assert!(said[0].contains(&part), "{part}: {}", said[0]);
        }
        assert!(looked(&reading).refusals.is_empty());
    }
}
