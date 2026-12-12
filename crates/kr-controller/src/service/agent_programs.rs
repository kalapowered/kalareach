//! `host.search_path.report` and `host.agent_programs.list`: the search path a `kr` command in the
//! person's own terminal tells this daemon, and what the daemon finds of the agent programs on it.
//!
//! The report is kept in the daemon's memory and written nowhere. The read starts no program and
//! writes nothing, and its answer holds no path.

use std::sync::Arc;
use std::time::Instant;

use kr_plugin_sdk::digest::PayloadDigest;
use kr_protocol::agent_programs::{
    AgentAdmission, HostAgentProgramsListParams, HostAgentProgramsListResult,
    HostSearchPathReportParams, HostSearchPathReportResult,
};
use kr_protocol::catalogue::{PluginAdmission, PluginLeftOutReason};
use kr_protocol::envelope::{MutationRequest, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::hostinfo::CommandIntegrationState;
use kr_protocol::ids::PluginId;
use kr_protocol::scalars::U64;

use super::workers::WORKER_EXCHANGE;
use super::{Controller, encode, parse};
use crate::authority::AdmittedMutation;
use crate::catalogue::admissions::Snapshot;
use crate::catalogue::agent_programs::{self, Inputs, Installed};
use crate::catalogue::integrations;
use crate::error::{ControllerError, Result};

/// How long the read of the installed packages and the look for their programs may take before the
/// answer is given up. The thread that does it goes on to its end.
const READS: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether the admissions in force let new bindings use the installation of `plugin_id` at
/// `package_digest`, and why not where they do not; none for one they do not name. The join is the
/// snapshot's own, by the identifier and the hash together: an admission of another release of the
/// package, which an upgrade between the two reads can leave, is joined to nothing.
fn admission_of(
    snapshot: &Snapshot,
    plugin_id: &PluginId,
    package_digest: PayloadDigest,
) -> Option<AgentAdmission> {
    snapshot
        .admission_of(plugin_id, package_digest)
        .map(|admission| match admission {
            PluginAdmission::Admitted => AgentAdmission::Admitted,
            PluginAdmission::LeftOut { reason, .. } => AgentAdmission::LeftOut { reason },
        })
}

/// A count as the protocol writes one.
fn counted(count: usize) -> U64 {
    U64::new(u64::try_from(count).unwrap_or(u64::MAX))
}

fn setup_revision(snapshot: Option<&Snapshot>, device_manages_host: bool) -> Option<u64> {
    snapshot
        .filter(|_| device_manages_host)
        .map(|state| state.revision)
}

fn matching_snapshot(snapshot: Option<Snapshot>, revision: u64) -> Option<Snapshot> {
    snapshot.filter(|state| state.revision == revision)
}

impl Controller {
    /// Answers `host.search_path.report`: keeps the directories of the request in place of the
    /// record the daemon held, under the registration the request was admitted under. Nothing is
    /// written to disk.
    ///
    /// # Errors
    ///
    /// Returns an invalid argument for a request that does not parse and for a report over a bound,
    /// and the refusal of the registration check.
    pub(super) fn host_search_path_report(
        &self,
        mutation: &MutationRequest,
        carried: &AdmittedMutation,
    ) -> Result<ParamsValue> {
        let params: HostSearchPathReportParams = parse(&mutation.params)?;
        let search_path = self.catalogue.search_path();
        let kept = self
            .under_registration(carried, || {
                search_path.report_at(&params.directories, Instant::now())
            })?
            .map_err(|refused| match refused {
                crate::search_path::Refused::Busy => {
                    ControllerError::supervision(refused.to_string())
                }
                _ => ControllerError::InvalidArgument(refused.to_string()),
            })?;
        encode(&HostSearchPathReportResult {
            kept: counted(kept.kept),
            dropped: counted(kept.dropped),
        })
    }

    /// Answers `host.agent_programs.list`: for each agent package the daemon holds or its build
    /// carries, whether a program of the package is found in the known search paths, and what
    /// stands of the package. It starts no program and writes nothing.
    ///
    /// # Errors
    ///
    /// Returns an invalid argument for parameters that are not the list's closed type, the
    /// retryable `RESOURCE_UNAVAILABLE` refusal when another look is still running or the
    /// catalogue is busy, a registry error when the catalogue's records cannot be read, and a
    /// supervision error when the read of the installed packages does not finish in time.
    pub(super) async fn host_agent_programs_list(
        self: &Arc<Self>,
        params: &ParamsValue,
        device_manages_host: bool,
    ) -> Result<ParamsValue> {
        // The parameters are checked before anything is read: a member the list does not take is
        // refused, and no look starts for it.
        let HostAgentProgramsListParams {} = parse(params)?;
        let (answer, _, _) = self.agent_programs(device_manages_host, None).await?;
        encode(&answer)
    }

    pub(crate) async fn setup_winner(
        self: &Arc<Self>,
        params: &kr_protocol::catalogue::PluginSetupParams,
    ) -> Result<(u64, agent_programs::Selection)> {
        let (answer, revision, mut selections) =
            self.agent_programs(true, Some(&params.plugin_id)).await?;
        let revision = revision.ok_or_else(|| {
            ControllerError::supervision("the setup catalogue is busy; try again".to_owned())
        })?;
        if let Some(row) = answer
            .packages
            .iter()
            .find(|row| row.plugin_id == params.plugin_id && row.installed)
        {
            let code = match row.admission.0 {
                Some(AgentAdmission::LeftOut {
                    reason: PluginLeftOutReason::Incomplete | PluginLeftOutReason::Unrecordable,
                }) => Some(ErrorCode::StorageUnavailable),
                Some(AgentAdmission::LeftOut {
                    reason: PluginLeftOutReason::PastALimit,
                }) => Some(ErrorCode::QuotaExceeded),
                _ if row.integration == CommandIntegrationState::Unreadable => {
                    Some(ErrorCode::StorageUnavailable)
                }
                _ => None,
            };
            if let Some(code) = code {
                return Err(ControllerError::Refused {
                    code,
                    detail: "the host cannot verify the installed package".to_owned(),
                });
            }
        }
        selections
            .remove(&params.plugin_id)
            .map(|selection| (revision, selection))
            .filter(|_| {
                answer.setup.iter().any(|offer| {
                    offer.plugin_id == params.plugin_id
                        && offer.prior == params.prior
                        && offer.grant == params.grant
                })
            })
            .ok_or_else(|| ControllerError::PermissionDenied {
                detail: "this agent has no matching setup offer".to_owned(),
            })
    }

    async fn agent_programs(
        self: &Arc<Self>,
        device_manages_host: bool,
        requested: Option<&PluginId>,
    ) -> Result<(
        HostAgentProgramsListResult,
        Option<u64>,
        std::collections::BTreeMap<PluginId, agent_programs::Selection>,
    )> {
        // One look at a time. The blocking thread of the look holds the permit until it ends, so a
        // look whose caller gave up leaves no room for a second one on a stalled disk.
        let permit = Arc::clone(&self.agent_program_look)
            .try_acquire_owned()
            .map_err(|_| {
                ControllerError::supervision(
                    "another look for agent programs is still running; ask again when it has ended",
                )
            })?;
        let start = tokio::time::Instant::now();
        let snapshot = self.current_snapshot(start).await;
        let revision = setup_revision(snapshot.as_ref(), device_manages_host);
        let (standings, candidates, evidence) = self
            .catalogue
            .standings_within(start + WORKER_EXCHANGE, revision)
            .await
            .map_err(|error| {
                // A busy catalogue gives the code that a busy look gives.
                if error.code == ErrorCode::ResourceUnavailable {
                    ControllerError::refused(&error)
                } else {
                    ControllerError::RegistryUnavailable {
                        detail: format!(
                            "the catalogue's records could not be read: {}",
                            error.message
                        ),
                    }
                }
            })?;
        if let Some(code) = requested.and_then(|id| evidence.failures.get(id)) {
            return Err(ControllerError::Refused {
                code: *code,
                detail: "the catalogue cannot verify this package for setup".to_owned(),
            });
        }
        // What is in force, as the last acceptance put it. A document edited since is not put into
        // force by a read, which would write records.
        let enabled = self.in_force().command_integrations;

        let search_path = self.catalogue.search_path();
        #[cfg(any(feature = "testing", all(test, unix)))]
        let module = Arc::clone(&self.catalogue);
        let revision = revision.filter(|revision| *revision == evidence.revision);
        let snapshot = matching_snapshot(snapshot, evidence.revision);
        let deadline = tokio::time::Instant::now() + READS;
        let answered = tokio::task::spawn_blocking(move || {
            #[cfg(feature = "testing")]
            module.reached(crate::catalogue::TestingPoint::Look);
            let reading = snapshot
                .as_ref()
                .map(|snapshot| integrations::Integrations::new().read(&snapshot.packages));
            let left_out = snapshot
                .as_ref()
                .map_or(&[][..], |snapshot| snapshot.left_out.as_slice());
            let candidates =
                agent_programs::worker_candidates(reading.as_ref(), &standings, candidates);
            let installed = standings
                .iter()
                .map(|standing| Installed {
                    integration: integrations::state_of(
                        reading.as_ref(),
                        left_out,
                        &enabled,
                        &standing.plugin_id,
                        kr_protocol::scalars::Digest256::from_bytes(
                            *standing.package_digest.as_bytes(),
                        ),
                    ),
                    admission: snapshot.as_ref().and_then(|snapshot| {
                        admission_of(snapshot, &standing.plugin_id, standing.package_digest)
                    }),
                    plugin_id: standing.plugin_id.clone(),
                    manifest: standing.manifest.clone(),
                    enabled: standing.enabled,
                    grant_held: standing.grant_held,
                })
                .collect();
            let walk = agent_programs::Walk::of_this_host();
            #[cfg(all(unix, any(test, all(feature = "testing", debug_assertions))))]
            let walk = module.program_walk.get().cloned().or(walk);
            let result = agent_programs::resolve_programs(
                &Inputs {
                    installed,
                    generation: agent_programs::compiled_generation(),
                    trusts_a_signing_root: kr_plugin_catalogue::SeedTrust::compiled()
                        .names_a_root(),
                    search_path: &search_path,
                    walk: walk.as_ref(),
                    now: Instant::now(),
                },
                candidates,
                snapshot.map_or_else(|| Arc::from([]), |state| Arc::from(state.packages)),
                Arc::from(standings),
            );
            #[cfg(feature = "testing")]
            module.reached(crate::catalogue::TestingPoint::Resolved);
            (result, permit)
        });
        let ((mut answer, mut selections), permit) =
            match tokio::time::timeout_at(deadline, answered).await {
                Ok(Ok(answer)) => answer,
                Ok(Err(error)) => return Err(ControllerError::supervision(error.to_string())),
                Err(_) => {
                    return Err(ControllerError::supervision(
                        "the look for agent programs did not finish in time".to_owned(),
                    ));
                }
            };
        let current = self
            .catalogue
            .discovery_current(deadline, evidence)
            .await
            .unwrap_or(false);
        let revision = revision.filter(|_| current);
        if !current {
            answer.setup.clear();
            for row in &mut answer.packages {
                if row.installed {
                    row.admission = kr_protocol::scalars::Nullable::null();
                    row.integration = kr_protocol::hostinfo::CommandIntegrationState::Unknown;
                }
            }
        }
        if current && !selections.is_empty() {
            let checked = tokio::task::spawn_blocking(move || {
                let _look = permit;
                let unavailable = agent_programs::Selection::retain_current(&mut selections);
                (selections, unavailable)
            });
            let (verified, unavailable) = tokio::time::timeout_at(deadline, checked)
                .await
                .map_err(|_| {
                    ControllerError::supervision("the final setup check timed out".to_owned())
                })?
                .map_err(|error| ControllerError::supervision(error.to_string()))?;
            selections = verified;
            for row in &mut answer.packages {
                if row.installed
                    && unavailable
                        .get(&row.plugin_id)
                        .is_some_and(|error| error.code == ErrorCode::StorageUnavailable)
                {
                    row.integration = CommandIntegrationState::Unreadable;
                }
            }
            if let Some(error) = requested.and_then(|id| unavailable.get(id)) {
                return Err(ControllerError::refused(error));
            }
            answer
                .setup
                .retain(|offer| selections.contains_key(&offer.plugin_id));
        } else {
            selections.clear();
        }
        Ok((answer, revision, selections))
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::scalars::Digest256;
    use kr_worker::broker::catalogue::testing::admitted;
    use kr_worker::broker::connectors::fixture;

    use super::*;

    #[test]
    fn only_a_paired_manager_gets_the_current_setup_revision() {
        let snapshot = Snapshot::nothing(7);
        assert_eq!(setup_revision(Some(&snapshot), true), Some(7));
        assert_eq!(setup_revision(Some(&snapshot), false), None);
        assert_eq!(setup_revision(None, true), None);
        assert!(matching_snapshot(Some(Snapshot::nothing(7)), 7).is_some());
        assert!(matching_snapshot(Some(Snapshot::nothing(6)), 7).is_none());
        assert!(matching_snapshot(Some(Snapshot::nothing(8)), 7).is_none());
    }

    /// An admission of one release is joined to the installation of that release and to no other:
    /// after an upgrade between the two reads, the admission of the old hash names nothing of the
    /// new installation.
    #[test]
    fn an_admission_of_another_hash_is_not_joined_to_the_installation() {
        let directory = tempfile::tempdir().expect("a directory");
        let source = fixture::package(
            directory.path(),
            &directory.path().join("kr-hook"),
            &fixture::Shape::gemini_cli(&[]),
        )
        .expect("the package is written");
        let mut package = admitted(&source);
        let held = PayloadDigest::of(b"the release the admissions name");
        let upgraded = PayloadDigest::of(b"the release installed since");
        package.package_digest = Digest256::from_bytes(*held.as_bytes());
        let plugin_id = package.plugin_id.clone();
        let mut snapshot = Snapshot::nothing(1);
        snapshot.packages = vec![package];

        assert_eq!(
            admission_of(&snapshot, &plugin_id, held),
            Some(AgentAdmission::Admitted),
            "the release the admissions name is admitted"
        );
        assert_eq!(
            admission_of(&snapshot, &plugin_id, upgraded),
            None,
            "an admission of another release was joined to the installation"
        );
        snapshot.packages.clear();
        snapshot
            .left_out
            .push(crate::catalogue::admissions::LeftOut {
                plugin_id: plugin_id.clone(),
                package_digest: Digest256::from_bytes(*held.as_bytes()),
                reason: kr_protocol::catalogue::PluginLeftOutReason::Disabled,
                detail: "disabled".to_owned(),
                tester_not_trusted: false,
                tester_repository_removed: false,
                index_unread: false,
            });
        assert!(matches!(
            admission_of(&snapshot, &plugin_id, held),
            Some(AgentAdmission::LeftOut { .. })
        ));
        assert_eq!(admission_of(&snapshot, &plugin_id, upgraded), None);
    }
}
