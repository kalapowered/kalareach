//! Local setup eligibility for a single catalogue snapshot.

use kr_plugin_sdk::bundle::BundledPackage;
use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::plugin::PluginManifest;
use kr_protocol::agent_programs::{AgentSetupOffer, SetupPrior};
use kr_protocol::ids::EnvironmentId;

use crate::db::{Records, SetupHistory};
use crate::seed::{OFFICIAL, Permitted};
use crate::{
    Catalogue, CatalogueResult, Installation, InstallationGrant, RepositoryId, Store, ceiling,
    extract, publisher, tester,
};

/// Verified release, before discovery.
pub struct Candidate {
    /// Version in the active index.
    pub version: String,
    /// Manifest digest.
    pub digest: String,
    /// Grant and prior state.
    pub offer: AgentSetupOffer,
}

/// The installations and verified suggestions at one admission revision.
pub struct Discovery {
    /// Installations in this environment.
    pub installations: Vec<Installation>,
    /// Candidates before command selection.
    pub candidates: Vec<Candidate>,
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
            let mut candidates = Vec::new();
            if let Some(bundle) = &self.embedded
                && let Some(revision) = revision
                && records.admission_revision()? == revision
            {
                let source = SetupSource {
                    root: &self.root,
                    trust: &self.trust,
                    bundle,
                    allowed: self.allowed_adapters.as_ref(),
                    limits: &self.limits,
                };
                for package in bundle.packages() {
                    if let Some(candidate) = source.candidate(records, environment, package) {
                        candidates.push(candidate);
                    }
                }
            }
            Ok(Discovery {
                installations,
                candidates,
            })
        })
    }
}

impl SetupSource<'_> {
    pub(crate) fn candidate(
        &self,
        records: &Records<'_>,
        environment: EnvironmentId,
        package: &BundledPackage,
    ) -> Option<Candidate> {
        let bundle = self.bundle;
        let permission = self.trust.permit(bundle.highest_root()).ok()?;
        let enrolled = records
            .enrolment(&RepositoryId::new(OFFICIAL).ok()?)
            .ok()??;
        let repository = &enrolled.enrolment;
        let key = &enrolled.key;
        let plugin = &package.plugin_id;
        let digest = package.manifest.digest;
        let history = records
            .setup_history(environment, plugin, key, digest)
            .ok()??;
        let origin = tester::origin(records, key).ok()?;
        if origin == tester::Origin::Owner
            || (origin == tester::Origin::Tester) != (permission == Permitted::Tester)
            || self.trust.permit(&repository.root).ok()? != permission
            || !tester::honours(self.trust, records, key).ok()?
            || self
                .allowed
                .is_some_and(|allowed| !allowed.contains(plugin))
        {
            return None;
        }
        let active = enrolled.active?;
        let store = Store::at(self.root, key);
        let index = store.index(&active).ok()?;
        let entry = index.find(plugin, &package.version)?;
        if index.generation.get() != active.generation
            || entry.manifest_digest != digest
            || entry.revocation.0.is_some()
        {
            return None;
        }
        tester::refuse_unpinned(self.trust, records, key, entry).ok()?;
        publisher::check(
            records,
            self.root,
            key,
            &[&repository.root],
            &std::collections::BTreeSet::from([entry.publisher_id.to_string()]),
            publisher::Doing::Installing,
        )
        .ok()?;
        let ledger = crate::ledger_of(&store, &enrolled, self.limits.get().package).ok()?;
        extract::check_declared(entry, &ledger).ok()?;
        extract::check_sdk_range(entry).ok()?;
        let target = |path: &str, hash, size| {
            let name = format!(
                "{}{}/{}/{}",
                crate::trust::PACKAGE_PREFIX,
                plugin,
                entry.version,
                path
            );
            let signed = records
                .accepted_target(key, active.generation, &name)
                .ok()??;
            if signed.record.digest != hash || signed.record.length != size {
                return None;
            }
            bundle.payload(hash, size)
        };
        let bytes = target(
            kr_plugin_sdk::package::MANIFEST_FILE,
            digest,
            entry.manifest_size_bytes.get(),
        )?;
        let manifest: PluginManifest = serde_json::from_slice(bytes).ok()?;
        for payload in &entry.payloads {
            target(
                payload.path.as_str(),
                payload.digest,
                payload.size_bytes.get(),
            )?;
        }
        extract::reconcile(entry, &manifest, plugin.as_str()).ok()?;
        crate::this_host().check(&manifest.platforms).ok()?;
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
        if manifest.native_bridge.0.is_some() || grant.holds(PluginCapability::NativeBridgeInstall)
        {
            return None;
        }
        let previous = records.installation(environment, plugin).ok()?;
        let prior = match (history, previous.as_ref()) {
            (SetupHistory::NeverInstalled, None) => SetupPrior::NeverInstalled,
            (SetupHistory::UntouchedSeed, Some(item))
                if item.version == entry.version
                    && item.publisher_id == entry.publisher_id
                    && item.plugin_name == entry.plugin_name
                    && item.requested == entry.capabilities
                    && item.ceiling == repository.ceiling
                    && !grant.capabilities().is_empty() =>
            {
                SetupPrior::UntouchedSeed
            }
            _ => return None,
        };
        crate::check_installation(
            entry,
            &repository.ceiling,
            &grant,
            previous.as_ref(),
            true,
            true,
        )
        .ok()?;
        Some(Candidate {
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
        })
    }
}

use crate::{CatalogueError, Change, InstallationView, Transition, Why};
use kr_protocol::catalogue::PluginSetupParams;
use kr_protocol::confirmation::PluginSetupPlan;
use kr_protocol::ids::{ActorId, DeviceId};
use kr_protocol::scalars::{Digest256, Nullable, U64};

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
    ) -> CatalogueResult<PluginSetupPlan> {
        let package = self
            .bundle
            .packages()
            .iter()
            .find(|package| package.plugin_id == params.plugin_id)
            .ok_or_else(changed)?;
        let candidate = self
            .candidate(records, params.environment_id, package)
            .ok_or_else(changed)?;
        if params.catalogue_id != OFFICIAL
            || params.version != candidate.version
            || params.package_digest != candidate.digest
            || params.prior != candidate.offer.prior
            || params.grant != candidate.offer.grant
        {
            return Err(changed());
        }
        let enrolled = records
            .enrolment(&RepositoryId::new(OFFICIAL)?)?
            .ok_or_else(changed)?;
        let active = enrolled.active.ok_or_else(changed)?;
        let index = Store::at(self.root, &enrolled.key).index(&active)?;
        let entry = index
            .find(&package.plugin_id, &package.version)
            .ok_or_else(changed)?;
        let manifest: PluginManifest = serde_json::from_slice(
            self.bundle
                .payload(entry.manifest_digest, entry.manifest_size_bytes.get())
                .ok_or_else(changed)?,
        )
        .map_err(|_| changed())?;
        let grant = setup_grant(params)?;
        let statement =
            Catalogue::manifest_statement(&manifest, &grant, None, package.plugin_id.as_str())?;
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
    ) -> CatalogueResult<PluginSetupPlan> {
        let source = SetupSource {
            root: &self.root,
            trust: &self.trust,
            bundle: self.embedded.as_ref().ok_or_else(changed)?,
            allowed: self.allowed_adapters.as_ref(),
            limits: &self.limits,
        };
        self.db
            .read(|records| source.plan(records, params, host, actor, pairing_digest))
    }

    /// Applies the confirmed plan and settles its receipt in the same transaction.
    ///
    /// # Errors
    ///
    /// Refuses a stale plan, absent receipt, lost authority or unverifiable bundle.
    pub async fn setup_with(
        &mut self,
        plan: &PluginSetupPlan,
        change: &mut Change<'_>,
    ) -> CatalogueResult<InstallationView> {
        let authority = change.authority;
        authority.check()?;
        let params = &plan.params;
        let key = crate::ReceiptKey::new(plan.actor_id.as_str(), params.action_id.to_string());
        if !authority.owner_confirmed()
            || authority.setup_digest() != Some(plan.action_digest().map_err(|_| changed())?)
            || change
                .settlement
                .as_ref()
                .is_none_or(|item| item.key != key)
            || self.setup_plan(
                params,
                plan.host_device_id,
                &plan.actor_id,
                plan.pairing_digest,
            )? != *plan
        {
            return Err(changed());
        }
        let bundle = self.embedded.clone().ok_or_else(changed)?;
        let release = bundle
            .packages()
            .iter()
            .find(|item| item.plugin_id == params.plugin_id)
            .ok_or_else(changed)?;
        let id = RepositoryId::new(OFFICIAL)?;
        let (store, _lock, enrolled) = self.locked(&self.enrolled(&id)?)?;
        if enrolled.key.as_str() != plan.enrolment {
            return Err(changed());
        }
        let ready = self
            .activate_locked(
                &enrolled,
                &store,
                Some(params.environment_id),
                &params.plugin_id,
                &release.version,
                Some(release.manifest.digest),
                Why::Seed(&bundle),
                authority,
            )
            .await?;
        let source = SetupSource {
            root: &self.root,
            trust: &self.trust,
            bundle: &bundle,
            allowed: self.allowed_adapters.as_ref(),
            limits: &self.limits,
        };
        crate::committing_checked(
            &mut self.db,
            &*self.broker,
            change,
            |records| {
                if !records.receipt(&key)?.is_some_and(|record| {
                    record.claim.method == "plugin.setup"
                        && record.state == kr_protocol::receipt::ReceiptState::Dispatching
                }) || source.plan(
                    records,
                    params,
                    plan.host_device_id,
                    &plan.actor_id,
                    plan.pairing_digest,
                )? != *plan
                {
                    return Err(changed());
                }
                Ok(())
            },
            |changes| {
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
            },
        )
    }
}
