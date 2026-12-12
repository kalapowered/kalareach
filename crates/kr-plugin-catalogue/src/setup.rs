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
