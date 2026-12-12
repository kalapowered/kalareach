//! Local setup eligibility for a single catalogue snapshot.

use crate::{ActiveGeneration, BudgetLedger, Enrolled, Stage};
use kr_plugin_sdk::bundle::BundledPackage;
use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::catalogue::CatalogueIndex;
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::ids::PluginId;
use kr_plugin_sdk::package::Package;
use kr_plugin_sdk::plugin::PluginManifest;
use kr_protocol::agent_programs::{AgentSetupOffer, SetupPrior};
use kr_protocol::ids::EnvironmentId;
use std::collections::{BTreeMap, BTreeSet};

use crate::db::{Records, SetupHistory};
use crate::seed::{OFFICIAL, Permitted};
use crate::{
    Catalogue, CatalogueResult, Installation, InstallationGrant, RepositoryId, Store, ceiling,
    extract, tester,
};

/// Exact release files checked before setup takes the registration lock.
pub struct SetupFiles(Vec<(std::path::PathBuf, std::fs::Metadata)>);

impl SetupFiles {
    fn capture(directory: &std::path::Path, release: &BundledPackage) -> CatalogueResult<Self> {
        let files = release.files();
        if files.len() > kr_plugin_sdk::package::MAX_PACKAGE_FILES {
            return Err(changed());
        }
        let mut identities = Vec::with_capacity(files.len());
        for file in files {
            let path = directory.join(file.path.as_str());
            let metadata = std::fs::symlink_metadata(&path).map_err(|_| changed())?;
            if !metadata.is_file() {
                return Err(changed());
            }
            identities.push((path, metadata));
        }
        Ok(Self(identities))
    }

    /// Compare only the named files. This does not lock the filesystem against
    /// a local writer after each observation.
    ///
    /// # Errors
    ///
    /// Refuses a missing or changed file.
    pub fn check(&self) -> CatalogueResult<()> {
        for (path, before) in &self.0 {
            let after = std::fs::symlink_metadata(path).map_err(|_| changed())?;
            if !after.is_file()
                || before.len() != after.len()
                || before.modified().ok() != after.modified().ok()
            {
                return Err(changed());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                let identity =
                    |m: &std::fs::Metadata| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.mode());
                if identity(before) != identity(&after) {
                    return Err(changed());
                }
            }
        }
        Ok(())
    }
}

/// Verified release, before discovery.
pub struct Candidate {
    /// Version in the active index.
    pub version: String,
    /// Manifest digest.
    pub digest: String,
    /// Grant and prior state.
    pub offer: AgentSetupOffer,
    /// Checked files for a prospective connector.
    pub prospective: Option<Package>,
}

/// The installations and verified suggestions at one admission revision.
pub struct Discovery {
    /// Installations in this environment.
    pub installations: Vec<Installation>,
    /// Candidates before command selection.
    pub candidates: Vec<Candidate>,
    /// The facts to check after program resolution.
    pub evidence: Evidence,
}

/// The revision and histories that supplied discovery.
pub struct Evidence {
    /// Admission revision at the installation read.
    pub revision: u64,
    /// Failures that prevent checking a particular setup request.
    pub failures: BTreeMap<PluginId, kr_protocol::error::ErrorCode>,
    enrolled: Option<Enrolled>,
    prior: Vec<(PluginId, PayloadDigest, SetupHistory)>,
}

struct Index {
    enrolled: Enrolled,
    active: ActiveGeneration,
    store: Store,
    index: CatalogueIndex,
    ledger: BudgetLedger,
    capacity: std::cell::OnceCell<CatalogueResult<Capacity>>,
}

struct Capacity {
    ledger: BudgetLedger,
    cached: BTreeMap<PayloadDigest, u64>,
}

impl Index {
    fn capacity(&self) -> CatalogueResult<Capacity> {
        let mut ledger = self.ledger.clone();
        let cached = self.store.cached_payloads()?;
        for size in cached.values().chain(self.store.package_trees()?.values()) {
            ledger.add_payload_bytes(*size);
        }
        Ok(Capacity { ledger, cached })
    }

    fn fits(&self, package: &BundledPackage) -> CatalogueResult<()> {
        // Discovery never assumes it can evict another package.
        let capacity = self
            .capacity
            .get_or_init(|| self.capacity())
            .as_ref()
            .map_err(Clone::clone)?;
        let mut needed = 0_u64;
        let mut unseen = BTreeSet::new();
        for file in package.files() {
            let size = file.size_bytes.get();
            needed = needed.checked_add(size).ok_or_else(changed)?;
            if unseen.insert(file.digest)
                && !(capacity.cached.get(&file.digest) == Some(&size)
                    && self.store.holds_payload(file.digest, size)?)
            {
                needed = needed.checked_add(size).ok_or_else(changed)?;
            }
        }
        capacity
            .ledger
            .check_payload_bytes(needed, Stage::Declared, package.plugin_id.as_str())
            .map_err(Into::into)
    }
}

pub(crate) struct SetupSource<'a> {
    pub(crate) root: &'a std::path::Path,
    pub(crate) trust: &'a crate::SeedTrust,
    pub(crate) bundle: &'a crate::SeedBundle,
    pub(crate) allowed: Option<&'a std::collections::BTreeSet<kr_plugin_sdk::ids::PluginId>>,
    pub(crate) limits: &'a crate::LimitsInForce,
}

impl Catalogue {
    /// Reads the local catalogue for discovery.
    ///
    /// # Errors
    ///
    /// Returns a storage error for unreadable installations.
    pub fn discovery(
        &self,
        environment: EnvironmentId,
        revision: Option<u64>,
    ) -> CatalogueResult<Discovery> {
        self.db.read(|records| {
            let installations = records
                .installations()?
                .into_iter()
                .filter(|item| item.environment_id == environment)
                .collect();
            let mut evidence = Evidence {
                revision: records.admission_revision()?,
                failures: BTreeMap::new(),
                enrolled: None,
                prior: Vec::new(),
            };
            let mut candidates = Vec::new();
            if let Some(bundle) = &self.embedded
                && let Some(revision) = revision
                && evidence.revision == revision
            {
                let source = SetupSource {
                    root: &self.root,
                    trust: &self.trust,
                    bundle,
                    allowed: self.allowed_adapters.as_ref(),
                    limits: &self.limits,
                };
                let checked = source.prepare(records);
                for package in bundle.packages() {
                    let result = checked
                        .as_ref()
                        .map_err(Clone::clone)
                        .and_then(|index| source.candidate(records, environment, package, index));
                    match result {
                        Ok((candidate, history)) => {
                            evidence.prior.push((
                                package.plugin_id.clone(),
                                package.manifest.digest,
                                history,
                            ));
                            candidates.push(candidate);
                        }
                        Err(error) => {
                            use kr_protocol::error::ErrorCode;
                            let code = error.code();
                            if matches!(
                                code,
                                ErrorCode::StorageUnavailable
                                    | ErrorCode::ResourceUnavailable
                                    | ErrorCode::QuotaExceeded
                            ) {
                                evidence.failures.insert(package.plugin_id.clone(), code);
                            }
                        }
                    }
                }
                evidence.enrolled = checked.ok().map(|index| index.enrolled);
            }
            Ok(Discovery {
                installations,
                candidates,
                evidence,
            })
        })
    }

    /// Checks the read after program resolution, including changes outside admission rounds.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the records are unavailable.
    pub fn discovery_current(
        &self,
        environment: EnvironmentId,
        evidence: &Evidence,
    ) -> CatalogueResult<bool> {
        self.db.read(|records| {
            if records.admission_revision()? != evidence.revision {
                return Ok(false);
            }
            if let Some(previous) = &evidence.enrolled {
                if records.enrolment_by_key(&previous.key)?.as_ref() != Some(previous) {
                    return Ok(false);
                }
                for (plugin, digest, prior) in &evidence.prior {
                    if records.setup_history(environment, plugin, &previous.key, *digest)?
                        != Some(*prior)
                    {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        })
    }
}

impl SetupSource<'_> {
    fn prepare(&self, records: &Records<'_>) -> CatalogueResult<Index> {
        let bundle = self.bundle;
        let permission = self.trust.permit(bundle.highest_root())?;
        let enrolled = records
            .enrolment(&RepositoryId::new(OFFICIAL)?)?
            .ok_or_else(changed)?;
        let repository = &enrolled.enrolment;
        let key = &enrolled.key;
        let origin = tester::origin(records, key)?;
        if origin == tester::Origin::Owner
            || (origin == tester::Origin::Tester) != (permission == Permitted::Tester)
            || self
                .trust
                .permit_met(&repository.root, crate::trust::Met::Rotation)?
                != permission
        {
            return Err(changed());
        }
        let active = enrolled.active.ok_or_else(changed)?;
        let signed = records
            .accepted_target(key, active.generation, crate::trust::INDEX_TARGET)?
            .ok_or_else(missing_evidence)?;
        if signed.record.length == 0
            || signed.record.length > repository.budgets.metadata_bytes.get()
        {
            return Err(changed());
        }
        if active.generation == bundle.generation().get() {
            let original = bundle.file("targets/index.json").ok_or_else(changed)?;
            if active.index_digest != bundle.index_digest()
                || signed.record.digest != PayloadDigest::of(original)
                || signed.record.length != original.len() as u64
            {
                return Err(changed());
            }
        }
        let store = Store::at(self.root, key);
        let index = store.index(&active)?;
        if index.generation.get() != active.generation
            || index.entries.len() as u64 != active.entries
        {
            return Err(changed());
        }
        let ledger =
            BudgetLedger::new(repository.budgets).with_package_limits(self.limits.get().package);
        Ok(Index {
            enrolled,
            active,
            store,
            index,
            ledger,
            capacity: std::cell::OnceCell::new(),
        })
    }

    fn candidate(
        &self,
        records: &Records<'_>,
        environment: EnvironmentId,
        package: &BundledPackage,
        checked: &Index,
    ) -> CatalogueResult<(Candidate, SetupHistory)> {
        let bundle = self.bundle;
        let active = checked.active;
        let repository = &checked.enrolled.enrolment;
        let key = &checked.enrolled.key;
        let plugin = &package.plugin_id;
        let digest = package.manifest.digest;
        let history = records
            .setup_history(environment, plugin, key, digest)?
            .ok_or_else(changed)?;
        if self
            .allowed
            .is_some_and(|allowed| !allowed.contains(plugin))
        {
            return Err(changed());
        }
        let entry = checked
            .index
            .find(plugin, &package.version)
            .ok_or_else(changed)?;
        if entry.manifest_digest != digest || entry.revocation.0.is_some() {
            return Err(changed());
        }
        extract::check_sdk_range(entry)?;
        crate::publisher::check(
            records,
            self.root,
            key,
            &[&repository.root],
            &BTreeSet::from([entry.publisher_id.to_string()]),
            crate::publisher::Doing::Installing,
        )?;
        tester::refuse_unpinned(self.trust, records, key, entry)?;
        extract::check_declared(entry, &checked.ledger)?;
        let mut files = BTreeMap::new();
        for file in package.files() {
            let name = format!(
                "{}{}/{}/{}",
                crate::trust::PACKAGE_PREFIX,
                plugin,
                entry.version,
                file.path
            );
            let signed = records
                .accepted_target(key, active.generation, &name)?
                .ok_or_else(missing_evidence)?;
            if signed.record.digest != file.digest || signed.record.length != file.size_bytes.get()
            {
                return Err(changed());
            }
            let bytes = bundle
                .payload(file.digest, file.size_bytes.get())
                .ok_or_else(changed)?;
            files.insert(file.path, bytes);
        }
        let validated = kr_plugin_sdk::validate::validate_package_bytes(&files);
        if !validated.report.is_valid() {
            return Err(changed());
        }
        let verified = validated.package.ok_or_else(changed)?;
        let manifest = &verified.manifest;
        if manifest.native_bridge.0.is_some() {
            return Err(changed());
        }
        extract::reconcile(entry, manifest, plugin.as_str())?;
        if entry.manifest_size_bytes != package.manifest.size_bytes {
            return Err(changed());
        }
        crate::this_host()
            .check(&manifest.platforms)
            .map_err(|_| changed())?;
        let grant = InstallationGrant::with(
            ceiling::decide(
                &entry.capabilities,
                &repository.ceiling,
                &InstallationGrant::none(),
            )
            .into_iter()
            .filter(|decision| !decision.permitted)
            .map(|decision| decision.capability),
        );
        if grant.holds(PluginCapability::NativeBridgeInstall) {
            return Err(changed());
        }
        let previous = records.installation(environment, plugin)?;
        let prior = match (history, previous.as_ref()) {
            (SetupHistory::NeverInstalled, None) => {
                match checked
                    .store
                    .check_package(digest, self.limits.get().package)?
                {
                    PackageCheck::Complete(_) => {}
                    PackageCheck::PastALimit(limit) => return Err(limit.into()),
                    PackageCheck::Missing { .. }
                        if !checked.store.package_dir(digest).try_exists().map_err(
                            |error| {
                                CatalogueError::storage(&checked.store.package_dir(digest), &error)
                            },
                        )? =>
                    {
                        checked.fits(package)?
                    }
                    _ => {
                        return Err(CatalogueError::StorageUnavailable {
                            detail: "the existing package needs repair".to_owned(),
                        });
                    }
                }
                SetupPrior::NeverInstalled
            }
            (SetupHistory::UntouchedSeed, Some(item))
                if item.version == entry.version
                    && item.publisher_id == entry.publisher_id
                    && item.plugin_name == entry.plugin_name
                    && item.requested == entry.capabilities
                    && item
                        .payloads
                        .iter()
                        .copied()
                        .eq(manifest.payloads.iter().map(|payload| payload.digest))
                    && item.ceiling == repository.ceiling
                    && !grant.capabilities().is_empty() =>
            {
                SetupPrior::UntouchedSeed
            }
            _ => return Err(changed()),
        };
        crate::check_installation(
            entry,
            &repository.ceiling,
            &grant,
            previous.as_ref(),
            true,
            true,
        )?;
        Ok((
            Candidate {
                prospective: (prior == SetupPrior::NeverInstalled).then_some(verified),
                version: entry.version.to_string(),
                digest: digest.to_string(),
                offer: AgentSetupOffer {
                    plugin_id: plugin.clone(),
                    prior,
                    grant: grant
                        .capabilities()
                        .into_iter()
                        .map(|cap| cap.to_string())
                        .collect(),
                },
            },
            history,
        ))
    }
}

use crate::{CatalogueError, Change, Effect, InstallationView, PackageCheck, Transition};
use kr_protocol::catalogue::PluginSetupParams;
use kr_protocol::confirmation::PluginSetupPlan;
use kr_protocol::ids::{ActorId, DeviceId};
use kr_protocol::scalars::{Digest256, Nullable, U64};

fn missing_evidence() -> CatalogueError {
    CatalogueError::StorageUnavailable {
        detail: "the catalogue has no accepted target for this release".to_owned(),
    }
}

fn changed() -> CatalogueError {
    CatalogueError::InvalidArgument {
        detail: "the verified setup offer no longer matches this action".to_owned(),
    }
}

impl SetupSource<'_> {
    fn plan(
        &self,
        records: &Records<'_>,
        params: &PluginSetupParams,
        host_device_id: DeviceId,
        actor_id: &ActorId,
        pairing_digest: Digest256,
        selection_digest: Digest256,
    ) -> CatalogueResult<PluginSetupPlan> {
        let package = self
            .bundle
            .packages()
            .iter()
            .find(|package| package.plugin_id == params.plugin_id)
            .ok_or_else(changed)?;
        let checked = self.prepare(records)?;
        let (candidate, _) = self.candidate(records, params.environment_id, package, &checked)?;
        if params.catalogue_id != OFFICIAL
            || params.version != candidate.version
            || params.package_digest != candidate.digest
            || params.prior != candidate.offer.prior
            || params.grant != candidate.offer.grant
        {
            return Err(changed());
        }
        let enrolled = &checked.enrolled;
        let active = checked.active;
        let entry = checked
            .index
            .find(&package.plugin_id, &package.version)
            .ok_or_else(changed)?;
        let manifest: PluginManifest = serde_json::from_slice(
            self.bundle
                .payload(entry.manifest_digest, entry.manifest_size_bytes.get())
                .ok_or_else(changed)?,
        )
        .map_err(|_| changed())?;
        let grant = setup_grant(params)?;
        let subject = package.plugin_id.as_str();
        let publisher = Catalogue::publisher_statement(&manifest, &grant, subject)?;
        let statement =
            Catalogue::manifest_statement(&manifest, &grant, publisher.as_deref(), None, subject)?;
        let mut requested: Vec<_> = entry
            .capabilities
            .iter()
            .map(|request| request.capability.to_string())
            .collect();
        requested.sort();
        let mut ceiling: Vec<_> = enrolled
            .enrolment
            .ceiling
            .capabilities()
            .into_iter()
            .map(|cap| cap.to_string())
            .collect();
        ceiling.sort();
        Ok(PluginSetupPlan {
            params: params.clone(),
            host_device_id,
            actor_id: actor_id.clone(),
            pairing_digest,
            selection_digest,
            enrolment: enrolled.key.to_string(),
            root_digest: enrolled.enrolment.root_digest().to_string(),
            generation: U64::new(active.generation),
            index_digest: active.index_digest.to_string(),
            admission_revision: U64::new(records.admission_revision()?),
            publisher_id: entry.publisher_id.to_string(),
            ceiling,
            requested,
            grant_statement: Nullable(statement),
            notices: kr_protocol::confirmation::install_notices(&params.grant)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            enabled: true,
        })
    }
}

fn setup_grant(params: &PluginSetupParams) -> CatalogueResult<InstallationGrant> {
    params
        .grant
        .iter()
        .map(|name| ceiling::capability_from_str(name))
        .collect::<CatalogueResult<Vec<_>>>()
        .map(InstallationGrant::with)
}

impl Catalogue {
    /// Describes a single offer from verified local bytes.
    ///
    /// # Errors
    ///
    /// Refuses any mismatch with the current catalogue.
    pub fn setup_plan(
        &self,
        params: &PluginSetupParams,
        host: DeviceId,
        actor: &ActorId,
        pairing_digest: Digest256,
        selection_digest: Digest256,
    ) -> CatalogueResult<PluginSetupPlan> {
        let source = SetupSource {
            root: &self.root,
            trust: &self.trust,
            bundle: self.embedded.as_ref().ok_or_else(changed)?,
            allowed: self.allowed_adapters.as_ref(),
            limits: &self.limits,
        };
        self.db.read(|records| {
            source.plan(
                records,
                params,
                host,
                actor,
                pairing_digest,
                selection_digest,
            )
        })
    }

    /// Applies the confirmed plan and settles its receipt in the same transaction.
    ///
    /// # Errors
    ///
    /// Refuses a stale plan, absent receipt, lost authority or unverifiable bundle.
    pub fn setup_with(
        &mut self,
        plan: &PluginSetupPlan,
        expected: &crate::ReceiptClaim,
        change: &mut Change<'_>,
    ) -> CatalogueResult<InstallationView> {
        let authority = change.authority;
        let params = &plan.params;
        let key = crate::ReceiptKey::new(plan.actor_id.as_str(), params.action_id.to_string());
        if expected.key != key
            || expected.method != "plugin.setup"
            || change
                .settlement
                .as_ref()
                .is_none_or(|item| item.key != key)
        {
            return Err(changed());
        }
        let bundle = self.embedded.as_ref().ok_or_else(changed)?;
        let release = bundle
            .packages()
            .iter()
            .find(|item| item.plugin_id == params.plugin_id)
            .ok_or_else(changed)?;
        let id = RepositoryId::new(OFFICIAL)?;
        let (store, _lock, enrolled) = self.locked(&self.enrolled(&id)?)?;
        let source = SetupSource {
            root: &self.root,
            trust: &self.trust,
            bundle,
            allowed: self.allowed_adapters.as_ref(),
            limits: &self.limits,
        };
        let validate = |records: &Records<'_>| -> CatalogueResult<()> {
            if !records.receipt(&key)?.is_some_and(|record| {
                record.claim == *expected
                    && record.state == kr_protocol::receipt::ReceiptState::Dispatching
            }) || source.plan(
                records,
                params,
                plan.host_device_id,
                &plan.actor_id,
                plan.pairing_digest,
                plan.selection_digest,
            )? != *plan
            {
                return Err(changed());
            }
            Ok(())
        };
        // The repository and database write locks exclude both a sync and an owner
        // edit between proof consumption and publication. No network or reclaim.
        let pending = self.db.begin()?;
        pending.read(validate)?;
        let digest = release.manifest.digest;
        let limits = self.limits.get().package;
        let subject = params.plugin_id.as_str();
        let present = match store.check_package(digest, limits)? {
            PackageCheck::Complete(package) => Some(crate::admit_kept(&store, *package, subject)?),
            PackageCheck::PastALimit(limit) => return Err(limit.into()),
            PackageCheck::Missing { .. } | PackageCheck::Corrupt { .. }
                if params.prior == SetupPrior::NeverInstalled =>
            {
                None
            }
            _ => return Err(changed()),
        };
        authority.confirm_setup(plan.action_digest().map_err(|_| changed())?)?;
        authority.check()?;
        let ready = if let Some(package) = present {
            package
        } else {
            let mut staged = store.stage_package(digest)?;
            for file in release.files() {
                let bytes = bundle
                    .payload(file.digest, file.size_bytes.get())
                    .ok_or_else(changed)?;
                staged.write(&file.path, bytes)?;
            }
            let verified = extract::check_staged(staged.path(), subject)?;
            let checked = pending.read(|records| source.prepare(records))?;
            let entry = checked
                .index
                .find(&params.plugin_id, &release.version)
                .ok_or_else(changed)?;
            extract::check_actual(
                entry,
                &verified,
                staged.staged_bytes(),
                staged.staged_files(),
                &checked.ledger,
            )?;
            pending.read(validate)?;
            staged.publish_setup(authority)?;
            match store.check_package(digest, limits)? {
                PackageCheck::Complete(package) => crate::admit_kept(&store, *package, subject)?,
                _ => return Err(changed()),
            }
        };
        drop(pending);
        authority.check()?;
        let pending = self.db.begin()?;
        pending.read(validate)?;
        let view = pending.prepare(|changes| {
            crate::finish_change(changes, &*self.broker, &mut change.settlement, |changes| {
                if changes.admission_revision()? != plan.admission_revision.get()
                    || changes.setup_history(
                        params.environment_id,
                        &params.plugin_id,
                        &enrolled.key,
                        digest,
                    )? != Some(match params.prior {
                        SetupPrior::NeverInstalled => SetupHistory::NeverInstalled,
                        SetupPrior::UntouchedSeed => SetupHistory::UntouchedSeed,
                    })
                {
                    return Err(changed());
                }
                let mut installation = Installation::from_package(
                    &ready,
                    enrolled.key,
                    id,
                    params.environment_id,
                    setup_grant(params)?,
                    enrolled.enrolment.ceiling,
                );
                installation.enabled = true;
                changes.install(&installation)?;
                let view = crate::installation_view(source.root, changes, installation)?;
                Ok((view.clone(), Transition::Installed(view)))
            })
        })?;
        let files = SetupFiles::capture(&store.package_dir(digest), release)?;
        authority.prepare_setup(Some(files))?;
        if !matches!(
            store.check_package(digest, limits)?,
            PackageCheck::Complete(_)
        ) {
            return Err(changed());
        }
        crate::committed(authority, &Effect::Records, move |permit| {
            pending.run(permit, |_| Ok(view))
        })
    }
}
