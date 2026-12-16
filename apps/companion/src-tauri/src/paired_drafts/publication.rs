//! A connection can finish a draft write after disconnect. Forget ends that right for
//! every connection of the pairing, including operations still waiting for an account.
use std::collections::HashMap;
use std::sync::{Arc, MutexGuard, PoisonError, Weak};

use kr_client::Session;
use kr_protocol::ids::{DeviceId, EnvironmentId};

use super::{Drafts, Read, unkept};
use crate::connection::{Connection, Standing};
use crate::contact::ContactOwner;
use crate::error::{CommandError, Result};
use crate::open_transfers::Paired;

struct Publisher {
    device: DeviceId,
    environment: EnvironmentId,
    session: Weak<Session>,
}

#[derive(Default)]
pub(super) struct Connections {
    live: HashMap<u64, Publisher>,
    cleaning: HashMap<DeviceId, usize>,
}

fn withdrawn() -> CommandError {
    CommandError::refused("This connection can no longer save drafts for this pairing.")
}

impl Connections {
    fn register(
        &mut self,
        link: u64,
        device: DeviceId,
        environment: EnvironmentId,
        session: &Arc<Session>,
    ) -> Result<()> {
        if self.cleaning.contains_key(&device) {
            return Err(withdrawn());
        }
        self.live
            .retain(|_, owner| owner.session.strong_count() != 0);
        self.live.insert(
            link,
            Publisher {
                device,
                environment,
                session: Arc::downgrade(session),
            },
        );
        Ok(())
    }

    fn permits(&self, paired: &Paired) -> bool {
        self.live.get(&paired.link).is_some_and(|owner| {
            owner.device == paired.device_id
                && owner.environment == paired.environment_id
                && std::ptr::eq(owner.session.as_ptr(), Arc::as_ptr(&paired.session))
        })
    }
}

impl Drafts {
    #[cfg(all(test, feature = "testing", target_os = "linux"))]
    pub(super) fn registered_links(&self) -> usize {
        self.connections().live.len()
    }
    fn connections(&self) -> MutexGuard<'_, Connections> {
        self.publication
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    // Read the slot under the publication lock. Only contact can supply the connection.
    // Contact releases its own lock before registration. Neither lock crosses an await.
    pub(crate) fn capture(&self, owner: &ContactOwner) -> Result<(u64, Connection)> {
        let mut connections = self.connections();
        let (link, connection) = owner.installed().ok_or_else(CommandError::not_connected)?;
        if let Standing::Paired { device_id, .. } = connection.standing() {
            let admitted = connections.register(
                link,
                *device_id,
                connection.environment_id(),
                &connection.session(),
            );
            // The rejected connection could hold the last session reference.
            drop(connections);
            admitted?;
        }
        Ok((link, connection))
    }

    fn permission(&self, paired: &Paired) -> Result<MutexGuard<'_, Connections>> {
        let connections = self.connections();
        if connections.permits(paired) {
            Ok(connections)
        } else {
            Err(withdrawn())
        }
    }

    pub(super) fn publish(
        &self,
        paired: &Paired,
        path: &std::path::Path,
        bytes: &[u8],
    ) -> Result<()> {
        drop(self.permission(paired)?);
        if let Some(root) = path.parent() {
            std::fs::create_dir_all(root).map_err(unkept)?;
        }
        let staged = crate::drafts::stage(path, bytes).map_err(unkept)?;
        #[cfg(all(test, feature = "testing", target_os = "linux"))]
        if let Some(hold) = self.staged.get() {
            hold.arrive(true);
        }
        let mut refusal = None;
        let placed = crate::drafts::place_if(&staged, path, || {
            let permission = self.permission(paired).map_err(|error| {
                refusal = Some(error);
                std::io::ErrorKind::NotConnected.into()
            });
            #[cfg(all(test, feature = "testing", target_os = "linux"))]
            if let Some(hold) = self.permitted.get() {
                hold.arrive(true);
            }
            permission
        });
        placed.map_err(|fault| refusal.unwrap_or_else(|| unkept(fault.error)))
    }

    // Contact has ended. Revoke earlier captures before the choice gate opens.
    pub(crate) fn withdraw(&self, device: DeviceId) -> Withdrawal<'_> {
        #[cfg(all(test, feature = "testing", target_os = "linux"))]
        if let Some(hold) = self.withdrawing.get() {
            hold.arrive(false);
        }

        let mut connections = self.connections();
        connections.live.retain(|_, owner| owner.device != device);
        *connections.cleaning.entry(device).or_default() += 1;
        Withdrawal {
            drafts: self,
            device,
        }
    }

    pub(super) fn may_publish(&self, paired: &Paired) -> bool {
        self.connections().permits(paired)
    }

    /// Whether this captured connection can still publish a draft.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn may_publish_for_test(&self, paired: &Paired) -> bool {
        self.may_publish(paired)
    }

    #[cfg(all(test, feature = "testing", target_os = "linux"))]
    pub(super) fn admit_fixture(&self, paired: &Paired) {
        self.connections()
            .register(
                paired.link,
                paired.device_id,
                paired.environment_id,
                &paired.session,
            )
            .unwrap();
    }
}

// No lock is held while the directory is read or flushed. A new connection of
// the same pairing can register only once the last scan has finished.
pub(crate) struct Withdrawal<'a> {
    drafts: &'a Drafts,
    device: DeviceId,
}

impl Withdrawal<'_> {
    pub(crate) fn clean(self) {
        #[cfg(all(test, feature = "testing", target_os = "linux"))]
        if let Some(hold) = self.drafts.scanning.get() {
            hold.arrive(true);
        }
        let Ok(root) = self.drafts.root() else { return };
        let listing = match std::fs::read_dir(root) {
            Ok(listing) => listing,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                tracing::warn!(%error,"could not list paired drafts after Forget");
                return;
            }
        };
        for item in listing {
            let path = match item {
                Ok(item) => item.path(),
                Err(error) => {
                    tracing::warn!(%error,"could not inspect a paired draft after Forget");
                    continue;
                }
            };
            if let Read::Entry(file) = Drafts::read_file(&path)
                && file.device_id == self.device
                && let Err(error) = {
                    #[cfg(all(test, feature = "testing", target_os = "linux"))]
                    if let Some(hold) = self.drafts.removing.get() {
                        hold.arrive(true);
                    }
                    crate::drafts::remove_durably(&path)
                }
            {
                tracing::warn!(%error,"could not confirm removal of a paired draft");
            }
        }
    }
}

impl Drop for Withdrawal<'_> {
    fn drop(&mut self) {
        let mut connections = self.drafts.connections();
        if let Some(count) = connections.cleaning.get_mut(&self.device) {
            *count -= 1;
            if *count == 0 {
                connections.cleaning.remove(&self.device);
            }
        }
    }
}
