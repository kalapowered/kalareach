//! What a worker keeps of the quiet items of its session, in memory alone.
//!
//! An item's row is in the ledger like any question's, and holds no address. The address is here:
//! in a map that no disk, log, backup or push ever sees, that `Debug` prints as a count, and that
//! a restart of the worker, an end of the item and privacy mode each empty. An item whose address
//! this map does not hold has lost the one thing it was for, so the ledger ends it at its next
//! sweep.
//!
//! Beside the addresses stands the ten-minute record of "one address once": the keyed digest of
//! each address that was raised lately, with the item it raised. The record outlives the item's
//! end, so a person who dismissed an address is not offered it again at once, and it holds no
//! address.

use std::collections::HashMap;
use std::fmt;

use kr_protocol::ids::QuestionId;

/// The name of the program that raises link items from a session.
pub const ITEM_PROGRAM: &str = "kr-open-link";

/// Returns where the program that raises link items stands in this installation: beside this
/// worker's own release's worker, as its path reads once every link in it is followed.
///
/// `None` where no such program stands. Windows has none, because only a Unix kernel names the
/// executable of a caller as a path.
#[cfg(unix)]
#[must_use]
pub fn item_program_beside_worker() -> Option<std::path::PathBuf> {
    let worker = kr_ipc::install::this_process()
        .ok()?
        .own(kr_ipc::install::Program::Worker);
    std::fs::canonicalize(worker.with_file_name(ITEM_PROGRAM)).ok()
}

/// The most items of one session that are open at once.
pub const MAX_OPEN_ITEMS: i64 = 3;

/// The most items of one session raised within one hour.
pub const MAX_ITEMS_PER_HOUR: i64 = 5;

/// How long one address is raised once, in milliseconds.
pub const ONE_ADDRESS_ONCE_MS: u64 = 10 * 60 * 1000;

/// The hour that [`MAX_ITEMS_PER_HOUR`] counts over, in milliseconds.
pub const ITEM_HOUR_MS: u64 = 60 * 60 * 1000;

/// One address raised lately: its keyed digest, the item it raised and when.
struct Raised {
    digest: Vec<u8>,
    question_id: QuestionId,
    at_boot_ms: u64,
}

/// The addresses of the open items, and the record of the addresses raised in the last ten
/// minutes.
#[derive(Default)]
pub struct ItemMemory {
    addresses: HashMap<QuestionId, String>,
    recent: Vec<Raised>,
}

impl fmt::Debug for ItemMemory {
    /// Prints how many addresses and records are held, and nothing that they say.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ItemMemory")
            .field("addresses", &self.addresses.len())
            .field("recent", &self.recent.len())
            .finish()
    }
}

impl ItemMemory {
    /// Holds the address of a new item.
    pub fn hold(&mut self, question_id: QuestionId, address: String) {
        self.addresses.insert(question_id, address);
    }

    /// Returns the address of an open item.
    #[must_use]
    pub fn address(&self, question_id: &QuestionId) -> Option<&str> {
        self.addresses.get(question_id).map(String::as_str)
    }

    /// Whether the address of this item is held.
    #[must_use]
    pub fn holds(&self, question_id: &QuestionId) -> bool {
        self.addresses.contains_key(question_id)
    }

    /// Lets go of one item's address, at any end of the item.
    pub fn forget(&mut self, question_id: &QuestionId) {
        self.addresses.remove(question_id);
    }

    /// Lets go of every address. The ten-minute record stays: it holds no address.
    pub fn purge(&mut self) {
        self.addresses.clear();
    }

    /// How many addresses are held.
    #[must_use]
    pub fn held(&self) -> usize {
        self.addresses.len()
    }

    /// Records that the address with this keyed digest was raised now, as this item.
    pub fn note(&mut self, digest: Vec<u8>, question_id: QuestionId, now_boot_ms: u64) {
        self.prune(now_boot_ms);
        self.recent.push(Raised {
            digest,
            question_id,
            at_boot_ms: now_boot_ms,
        });
    }

    /// Returns the item that the address with this keyed digest raised in the last ten minutes.
    #[must_use]
    pub fn raised_lately(&self, digest: &[u8], now_boot_ms: u64) -> Option<QuestionId> {
        self.recent
            .iter()
            .filter(|raised| now_boot_ms.saturating_sub(raised.at_boot_ms) < ONE_ADDRESS_ONCE_MS)
            .find(|raised| raised.digest == digest)
            .map(|raised| raised.question_id)
    }

    fn prune(&mut self, now_boot_ms: u64) {
        self.recent
            .retain(|raised| now_boot_ms.saturating_sub(raised.at_boot_ms) < ONE_ADDRESS_ONCE_MS);
    }
}
