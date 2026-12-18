//! A connection can finish a draft write after disconnect. Forget ends that right for
//! every connection of the pairing, including operations still waiting for an account.
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, MutexGuard, PoisonError, Weak};

use kr_client::Session;
use kr_protocol::ids::{ActionId, DeviceId, EnvironmentId, SessionId};

use super::{
    DraftFile, Drafts, NEWER_DRAFT, Read, Retired, ShownDraft, changed_draft, key_of_file, unkept,
};
use crate::connection::{Connection, Standing};
use crate::contact::ContactOwner;
use crate::error::{CommandError, Result};
use crate::open_transfers::{Paired, Who};

#[derive(Clone, Copy)]
pub(super) enum Record<'a> {
    Active(&'a DraftFile),
    Retired(&'a Retired),
}

impl Read {
    pub(super) fn record(&self) -> Option<Record<'_>> {
        match self {
            Self::Entry(file) => Some(Record::Active(file)),
            Self::Retired(proof) => Some(Record::Retired(proof)),
            _ => None,
        }
    }
}

impl Record<'_> {
    fn identity(self) -> Result<(super::Uuid, DeviceId)> {
        match self {
            Self::Active(file) => Ok((key_of_file(file), file.device_id)),
            Self::Retired(proof) => Ok((proof.key().ok_or_else(changed_draft)?, proof.device_id)),
        }
    }
}

// Compare the entry and change its name in one critical section. This file
// lives beside open-transfers and survives removal of that directory.
struct StoreLock(std::fs::File);

impl StoreLock {
    fn acquire(path: &Path) -> Result<Self> {
        let root = path.parent().ok_or_else(changed_draft)?;
        let data = root
            .parent()
            .filter(|dir| crate::open_transfers::kept_in(dir) == root)
            .unwrap_or(root);
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options
            .open(data.join("paired-drafts.lock"))
            .map_err(unkept)?;
        kr_flush::lock::exclusive(&file).map_err(unkept)?;
        Ok(Self(file))
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        if let Err(error) = kr_flush::lock::release(&self.0) {
            tracing::warn!(%error, "could not release the paired draft lock");
        }
    }
}

#[derive(Clone, Copy)]
enum Authority<'a> {
    Main(&'a Paired),
    Worker(&'a dyn Fn() -> bool),
    Forget(DeviceId),
}

struct Publisher {
    device: DeviceId,
    environment: EnvironmentId,
    session: Weak<Session>,
}

#[derive(Default)]
pub(super) struct Connections {
    live: HashMap<u64, Publisher>,
    cleaning: HashMap<DeviceId, usize>,
    sends: HashMap<DeviceId, Arc<()>>,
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

    // The submitter may use a dedicated session while the main link is down.
    // Forget invalidates all pending sends for that device, including equal copies.
    pub(super) fn pending_send(&self, device: DeviceId) -> Result<Weak<()>> {
        let mut connections = self.connections();
        if connections.cleaning.contains_key(&device) {
            return Err(withdrawn());
        }
        connections
            .sends
            .retain(|_, token| Arc::weak_count(token) != 0);
        Ok(Arc::downgrade(connections.sends.entry(device).or_default()))
    }

    // Never wait for the file lock under the publication mutex. The returned
    // pair drops the mutex first, then the file lock, on every attempt.
    fn guard(
        &self,
        path: &Path,
        before: Option<Record<'_>>,
        device: DeviceId,
        authority: Authority<'_>,
    ) -> Result<(MutexGuard<'_, Connections>, StoreLock)> {
        let lock = StoreLock::acquire(path)?;
        let connections = self.connections();
        let cleaning = connections.cleaning.contains_key(&device);
        let allowed = match authority {
            Authority::Main(paired) => !cleaning && connections.permits(paired),
            Authority::Worker(_) => !cleaning,
            Authority::Forget(owner) => cleaning && owner == device,
        };
        if !allowed {
            return Err(withdrawn());
        }
        match (Self::read_file(path), before) {
            (Read::Absent, None) => {}
            (Read::Entry(current), Some(Record::Active(expected)))
                if current.as_ref() == expected => {}
            (Read::Retired(current), Some(Record::Retired(expected)))
                if current.as_ref() == expected => {}
            (Read::Other, _) => return Err(CommandError::refused(NEWER_DRAFT)),
            _ => return Err(changed_draft()),
        }
        // A leave can end one opening without changing the pairing generation.
        // Check the worker after both waits and the exact comparison, on every attempt.
        if let Authority::Worker(permitted) = authority
            && !permitted()
        {
            return Err(withdrawn());
        }
        Ok((connections, lock))
    }

    fn publish(
        &self,
        before: Option<Record<'_>>,
        after: Record<'_>,
        authority: Authority<'_>,
    ) -> Result<()> {
        let (key, device) = after.identity()?;
        if before
            .map(Record::identity)
            .transpose()?
            .is_some_and(|old| old != (key, device))
        {
            return Err(changed_draft());
        }
        let path = self.path(key)?;
        let bytes = match after {
            Record::Active(file) => {
                if !file.consistent() {
                    return Err(CommandError::refused(NEWER_DRAFT));
                }
                if let Authority::Main(paired) = authority {
                    if !file.belongs_to(&paired.who()) {
                        return Err(CommandError::refused(NEWER_DRAFT));
                    }
                    drop(self.permission(paired)?);
                }
                serde_json::to_vec(file)
            }
            Record::Retired(proof) => serde_json::to_vec(proof),
        }
        .map_err(|error| unkept(std::io::Error::other(error)))?;
        if before.is_none() {
            std::fs::create_dir_all(path.parent().ok_or_else(changed_draft)?).map_err(unkept)?;
        }
        let staged = crate::drafts::stage(&path, &bytes).map_err(unkept)?;
        #[cfg(all(test, feature = "testing", target_os = "linux"))]
        if let Some(hold) = self.staged.get() {
            hold.arrive(true);
        }
        let mut refusal = None;
        let placed = crate::drafts::place_if(&staged, &path, || {
            let permission = self
                .guard(&path, before, device, authority)
                .map_err(|error| {
                    refusal = Some(error);
                    std::io::Error::from(std::io::ErrorKind::NotConnected)
                })?;
            #[cfg(all(test, feature = "testing", target_os = "linux"))]
            if let Some(hold) = self.permitted.get() {
                hold.arrive(true);
            }
            Ok(permission)
        });
        placed.map_err(|fault| refusal.unwrap_or_else(|| unkept(fault.error)))
    }

    pub(super) fn write_main(
        &self,
        paired: &Paired,
        before: Option<&DraftFile>,
        after: &DraftFile,
    ) -> Result<()> {
        self.write_slot(paired, before.map(Record::Active), after)
    }

    pub(super) fn write_slot(
        &self,
        paired: &Paired,
        before: Option<Record<'_>>,
        after: &DraftFile,
    ) -> Result<()> {
        self.publish(before, Record::Active(after), Authority::Main(paired))
    }

    pub(super) fn replace_exact(
        &self,
        before: &DraftFile,
        after: &DraftFile,
        permitted: impl Fn() -> bool,
    ) -> Result<()> {
        self.publish(
            Some(Record::Active(before)),
            Record::Active(after),
            Authority::Worker(&permitted),
        )
    }

    pub(super) fn retire_exact(
        &self,
        before: &DraftFile,
        permitted: impl Fn() -> bool,
    ) -> Result<()> {
        let proof = Retired::new(before)?;
        self.publish(
            Some(Record::Active(before)),
            Record::Retired(&proof),
            Authority::Worker(&permitted),
        )?;
        self.reviews
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key_of_file(before));
        Ok(())
    }

    fn unlink(&self, before: Record<'_>, authority: Authority<'_>) -> Result<()> {
        let (key, device) = before.identity()?;
        let path = self.path(key)?;
        let mut refusal = None;
        kr_flush::retry_while_held(|| {
            let _guard = self
                .guard(&path, Some(before), device, authority)
                .map_err(|error| {
                    refusal = Some(error);
                    std::io::Error::from(std::io::ErrorKind::NotConnected)
                })?;
            std::fs::remove_file(&path)
        })
        .map_err(|error| refusal.unwrap_or_else(|| unkept(error)))?;
        self.reviews
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
        kr_flush::flush_directory(
            path.parent().ok_or_else(changed_draft)?,
            kr_flush::NameKind::File,
        )
        .map_err(unkept)
    }

    #[cfg(feature = "testing")]
    pub(super) fn remove_exact(
        &self,
        before: &DraftFile,
        permitted: impl Fn() -> bool,
    ) -> Result<()> {
        self.unlink(Record::Active(before), Authority::Worker(&permitted))
    }

    /// Removes this phone's own copy of the draft the person pressed, and asks the host for
    /// nothing: the host keeps its draft. The record is compared whole under the store lock, so a
    /// draft that changed since the press stays. The press names the action of the marker it saw
    /// (`marker`, none when it saw none): a record that holds another marker than that stays. A
    /// marker without proof shows no action, because a bind or a text edit after the prompt removes
    /// the proof: the press names none, the compare passes, and the marker's action goes with the
    /// record. A record that retired after an applied prompt
    /// is proof of that prompt and holds no file, so it stays too. A press for a draft that is no
    /// longer kept leaves nothing to remove. An entry that cannot be read is not a draft that is no
    /// longer kept: it may be the one pressed, so unless a readable record of the pressed draft is
    /// found, the press fails and the file stays.
    ///
    /// # Errors
    ///
    /// Refuses a press that names another draft or another marker than the one kept now, and a
    /// pairing that `permitted` no longer allows. Fails when an entry of the folder cannot be read
    /// and no readable record of the pressed draft is found.
    pub fn remove_local(
        &self,
        who: &Who,
        session_id: SessionId,
        shown: &ShownDraft,
        marker: Option<ActionId>,
        permitted: impl Fn() -> bool,
    ) -> Result<()> {
        let listing = match std::fs::read_dir(self.root()?) {
            Ok(listing) => listing,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(unkept(error)),
        };
        let mut unread = None;
        for item in listing {
            let file = match item.and_then(|item| Self::try_read_file(&item.path())) {
                Ok(Read::Entry(file)) => file,
                Ok(_) => continue,
                Err(error) => {
                    tracing::warn!(%error,"could not read a paired draft to remove it");
                    unread.get_or_insert(error);
                    continue;
                }
            };
            if file.session_id != session_id || !file.belongs_to(who) {
                continue;
            }
            let mut projection = (*file).clone();
            projection.keep_latest();
            if !shown.matches(&projection) || file.submitted_action() != marker {
                return Err(changed_draft());
            }
            return self.unlink(Record::Active(&file), Authority::Worker(&permitted));
        }
        unread.map_or(Ok(()), |error| Err(unkept(error)))
    }

    pub(super) fn remove_main(&self, paired: &Paired, before: &DraftFile) -> Result<()> {
        if !before.belongs_to(&paired.who()) {
            return Err(changed_draft());
        }
        self.unlink(Record::Active(before), Authority::Main(paired))
    }

    pub(super) fn remove_foreign(&self, paired: &Paired, before: &DraftFile) -> Result<()> {
        if before.environment_id != paired.environment_id || before.device_id == paired.device_id {
            return Err(changed_draft());
        }
        self.unlink(Record::Active(before), Authority::Main(paired))
    }

    // Contact has ended. Revoke earlier captures before the choice gate opens.
    pub(crate) fn withdraw(&self, device: DeviceId) -> Withdrawal<'_> {
        #[cfg(all(test, feature = "testing", target_os = "linux"))]
        if let Some(hold) = self.withdrawing.get() {
            hold.arrive(false);
        }

        let mut connections = self.connections();
        connections.live.retain(|_, owner| owner.device != device);
        connections.sends.remove(&device);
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
            let entry = Drafts::read_file(&path);
            if let Some(record) = entry.record()
                && record
                    .identity()
                    .is_ok_and(|(_, device)| device == self.device)
                && let Err(error) = {
                    #[cfg(all(test, feature = "testing", target_os = "linux"))]
                    if let Some(hold) = self.drafts.removing.get() {
                        hold.arrive(true);
                    }
                    self.drafts.unlink(record, Authority::Forget(self.device))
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
