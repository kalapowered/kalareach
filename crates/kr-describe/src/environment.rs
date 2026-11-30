//! Execution environments, and the model each one has mapped.
//!
//! Section 22 puts one shared inference process and model mapping in each execution environment,
//! never one per session. A WSL2 distribution is an environment of its own, as a Linux host is: its
//! installation runs its own inference process, and nothing in this crate sends a prompt to another
//! environment. [`ModelMapping`] holds one record per environment.
//!
//! [`ModelMapping`] is bookkeeping, and saying so matters. It holds no process, no weights and no
//! runtime handle, so it unloads nothing by itself: what it records is *which* profile an
//! environment has mapped, which is what decides whether a result is late. The weights belong to
//! [`crate::service::DescriptionService`], which owns exactly one mapping and one runtime and
//! calls `unload` on the runtime **before** it maps another. Two `ModelMapping` values would be
//! two records of one fact, which is why nothing but the service builds one.

use std::collections::BTreeMap;

use kr_protocol::ids::EnvironmentId;
use kr_protocol::scalars::TimestampMs;

use crate::error::{DescribeError, Result};
use crate::profile::catalogue::MetGates;
use crate::profile::{ModelProfile, ProfileRevision};

/// How many unload records this map keeps.
const MAX_UNLOAD_RECORDS: usize = 32;

/// Returns the target triple this build was compiled for, which a profile has to list.
#[must_use]
pub const fn build_target() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        "aarch64-pc-windows-msvc"
    } else if cfg!(all(windows, target_arch = "x86_64", target_env = "gnu")) {
        "x86_64-pc-windows-gnu"
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else {
        "unknown"
    }
}

/// A logical grouping of machines a person sees as one.
///
/// It exists so a person can be shown their hosts together. It grants nothing: two environments in
/// one group have their own mapping, their own context and their own transcripts, and this type
/// says so in the only way that cannot be forgotten, by having no method that returns access.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MachineGroup(String);

impl MachineGroup {
    /// Names a group.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// Returns the group's name.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn name(&self) -> &str {
        &self.0
    }
}

/// One execution environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionEnvironment {
    id: EnvironmentId,
    group: Option<MachineGroup>,
}

impl ExecutionEnvironment {
    /// Builds an environment.
    #[must_use]
    pub const fn new(id: EnvironmentId) -> Self {
        Self { id, group: None }
    }

    /// Puts this environment in a logical group, which grants it nothing.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn in_group(mut self, group: MachineGroup) -> Self {
        self.group = Some(group);
        self
    }

    /// Returns the environment's identifier.
    #[must_use]
    pub const fn id(&self) -> &EnvironmentId {
        &self.id
    }

    /// Returns the logical group this environment is shown in, if any.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn group(&self) -> Option<&MachineGroup> {
        self.group.as_ref()
    }
}

/// The one model an environment has mapped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappedModel {
    /// The profile that is mapped.
    pub profile_id: String,
    /// The revision of that profile. A result produced under an older revision is late.
    pub revision: ProfileRevision,
    /// When it was mapped.
    pub mapped_at_ms: TimestampMs,
}

/// What replacing a mapping did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remapped {
    /// The mapping that was unloaded first, when there was one.
    pub unloaded: Option<MappedModel>,
    /// The mapping now in force.
    pub mapped: MappedModel,
}

/// The record of which model each environment has mapped.
///
/// Section 22's "one shared inference process and model mapping per execution environment" is this
/// map: one entry per environment, replaced rather than added to, and no session key anywhere, so
/// there is nowhere for a per-session model to be recorded.
///
/// It is a record, not an owner. Replacing an entry returns the entry it replaced so its owner can
/// release the weights, and [`crate::service::DescriptionService`] is the caller
/// that does: it unloads its runtime first and maps second.
#[derive(Debug, Default)]
pub struct ModelMapping {
    mapped: BTreeMap<EnvironmentId, MappedModel>,
    unloaded: Vec<MappedModel>,
}

impl ModelMapping {
    /// Builds an empty mapping.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns what is mapped in an environment, if anything.
    #[must_use]
    pub fn mapped(&self, environment_id: &EnvironmentId) -> Option<&MappedModel> {
        self.mapped.get(environment_id)
    }

    /// Returns how many environments have a model mapped.
    #[must_use]
    pub fn mapped_environments(&self) -> usize {
        self.mapped.len()
    }

    /// Answers whether a profile may be mapped on this target, recording nothing.
    ///
    /// It is the check [`Self::map`] makes, separated so a caller can ask before it loads weights:
    /// refusing after a two-gigabyte read would be doing the thing the refusal exists to prevent.
    ///
    /// # Errors
    ///
    /// The same two refusals [`Self::map`] returns.
    pub fn admits(&self, profile: &ModelProfile, met: &MetGates, target: &str) -> Result<()> {
        if !profile.supports_target(target) {
            return Err(DescribeError::IncompatibleTarget {
                profile: profile.profile_id().to_owned(),
                target: target.to_owned(),
            });
        }
        let outstanding = met.outstanding(profile);
        if !outstanding.is_empty() {
            return Err(DescribeError::GatesOutstanding {
                profile: profile.profile_id().to_owned(),
                gates: outstanding
                    .iter()
                    .map(|gate| gate.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            });
        }
        Ok(())
    }

    /// Records a profile as this environment's mapping, returning whatever it replaced.
    ///
    /// Two things are checked here because this is the boundary a profile crosses to become the
    /// thing a host runs: the profile lists this target, and every gate the profile declares has
    /// been met on this host. The second is what stops a caller that obtained a candidate profile
    /// some other way from running it without the platform, resource and quality gates section 22
    /// requires.
    ///
    /// # Errors
    ///
    /// Returns [`DescribeError::IncompatibleTarget`] when the profile does not list this target,
    /// and [`DescribeError::GatesOutstanding`] when a candidate's gates have not been met.
    pub fn map(
        &mut self,
        environment: &ExecutionEnvironment,
        profile: &ModelProfile,
        met: &MetGates,
        target: &str,
        now_ms: TimestampMs,
    ) -> Result<Remapped> {
        self.admits(profile, met, target)?;
        // The previous record comes out before the new one goes in, and it is returned so its
        // owner releases the weights before it loads more. Section 22 states that order, and the
        // order is what keeps the process ceiling a ceiling: two sets of weights resident at once
        // would exceed it for as long as the changeover took.
        let unloaded = self.mapped.remove(environment.id());
        if let Some(previous) = unloaded.clone() {
            self.note_unloaded(previous);
        }
        let mapped = MappedModel {
            profile_id: profile.profile_id().to_owned(),
            revision: profile.revision(),
            mapped_at_ms: now_ms,
        };
        self.mapped.insert(*environment.id(), mapped.clone());
        Ok(Remapped { unloaded, mapped })
    }

    /// Unloads whatever an environment has mapped, and returns it.
    pub fn unload(&mut self, environment_id: &EnvironmentId) -> Option<MappedModel> {
        let unloaded = self.mapped.remove(environment_id);
        if let Some(previous) = unloaded.clone() {
            self.note_unloaded(previous);
        }
        unloaded
    }

    /// Keeps the newest unload records, and only those.
    ///
    /// A host runs for weeks and unloads on every idle interval and every pressure event, so the
    /// whole history would grow without a bound. What a reader needs is the recent ones.
    fn note_unloaded(&mut self, mapping: MappedModel) {
        self.unloaded.push(mapping);
        while self.unloaded.len() > MAX_UNLOAD_RECORDS {
            self.unloaded.remove(0);
        }
    }

    /// Returns every mapping this environment set has unloaded, oldest first.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn unloaded(&self) -> &[MappedModel] {
        &self.unloaded
    }
}
