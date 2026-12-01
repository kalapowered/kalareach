//! Where in the order of a boot the worker decided a record.
//!
//! A record that a person may later be told about carries a reading of the host's order counter,
//! taken by the worker before it makes the record. The reading is the only thing it holds: no lock,
//! no file, no wall clock. [`OrderClock::stamp`] takes it and is the one place an [`OrderStamp`] is
//! made, so a stamp always is a reading of that counter and of the boot the clock was built for.

use std::sync::Arc;

use kr_ipc::clock::SharedClock;
use kr_protocol::ids::BootEpoch;

/// The host's order counter, as one worker reads it, and the boot it counts in.
#[derive(Clone, Debug)]
pub struct OrderClock {
    clock: Arc<dyn SharedClock>,
    boot_epoch: BootEpoch,
}

impl OrderClock {
    /// Creates the clock for the boot `boot_epoch` names, reading `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn SharedClock>, boot_epoch: BootEpoch) -> Self {
        Self { clock, boot_epoch }
    }

    /// Reads the order counter, and nothing else, and says in which boot it was read.
    #[must_use]
    pub fn stamp(&self) -> OrderStamp {
        OrderStamp {
            boot_epoch: self.boot_epoch,
            boot_ms: self.clock.boot_elapsed_ms(),
        }
    }
}

/// One reading of the order counter and the boot it was read in.
///
/// The fields are private and [`OrderClock::stamp`] is the only function that fills them, so a
/// value of this type is a reading that was taken, and never a number a caller chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrderStamp {
    boot_epoch: BootEpoch,
    boot_ms: u64,
}

impl OrderStamp {
    /// The two cells a record stores the stamp in: the boot's identity as eight bytes, big-endian,
    /// and the reading in milliseconds.
    pub(crate) fn columns(&self) -> (Vec<u8>, i64) {
        (
            self.boot_epoch.get().to_le_bytes().to_vec(),
            i64::try_from(self.boot_ms).unwrap_or(i64::MAX),
        )
    }
}
