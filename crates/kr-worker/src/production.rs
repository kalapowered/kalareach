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
            boot_ms: self.clock.order_elapsed_ms(),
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
    ///
    /// A reading above the largest integer a column holds is stored as `-1`, which a reader takes
    /// for no evidence: the counter cannot get there in any boot, and a cell that reads as a later
    /// moment than the one taken would be worse than a cell that reads as none.
    pub(crate) fn columns(&self) -> (Vec<u8>, i64) {
        (
            self.boot_epoch.get().to_be_bytes().to_vec(),
            i64::try_from(self.boot_ms).unwrap_or(-1),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock whose two counters read different values, and which says which of them was read.
    #[derive(Debug)]
    struct Apart {
        order: u64,
        boot: u64,
        reads: std::sync::Mutex<Vec<&'static str>>,
    }

    impl Apart {
        fn new(order: u64, boot: u64) -> Arc<Self> {
            Arc::new(Self {
                order,
                boot,
                reads: std::sync::Mutex::default(),
            })
        }

        fn reads(&self) -> Vec<&'static str> {
            self.reads.lock().expect("the log is not poisoned").clone()
        }
    }

    impl SharedClock for Apart {
        fn boot_elapsed_ms(&self) -> u64 {
            self.reads
                .lock()
                .expect("the log is not poisoned")
                .push("boot");
            self.boot
        }

        fn order_elapsed_ms(&self) -> u64 {
            self.reads
                .lock()
                .expect("the log is not poisoned")
                .push("order");
            self.order
        }
    }

    #[test]
    fn a_stamp_holds_one_reading_of_the_order_counter_and_the_boot_it_was_made_for() {
        let clock = Apart::new(1_234, 99_999);
        let stamp = OrderClock::new(
            Arc::clone(&clock) as Arc<dyn SharedClock>,
            BootEpoch::new(7),
        )
        .stamp();
        assert_eq!(stamp.boot_ms, 1_234, "the reading is the order counter's");
        assert_eq!(
            stamp.boot_epoch,
            BootEpoch::new(7),
            "in the boot the clock was made for"
        );
        assert_eq!(clock.reads(), ["order"], "and nothing else was read");
    }

    #[test]
    fn a_stamp_is_stored_as_its_epoch_in_eight_big_endian_bytes_and_its_reading_as_an_integer() {
        let clock = Apart::new(5_000, 0);
        let stamp = OrderClock::new(
            clock as Arc<dyn SharedClock>,
            BootEpoch::new(0x0102_0304_0506_0708),
        )
        .stamp();
        assert_eq!(
            stamp.columns(),
            (vec![1, 2, 3, 4, 5, 6, 7, 8], 5_000),
            "the epoch's first byte is its most significant"
        );
    }

    #[test]
    fn a_reading_that_no_integer_column_holds_is_stored_as_no_evidence() {
        let largest = u64::try_from(i64::MAX).expect("the largest integer is not negative");
        for (reading, stored) in [
            (0, 0),
            (largest - 1, i64::MAX - 1),
            (largest, i64::MAX),
            (largest + 1, -1),
            (u64::MAX - 1, -1),
            (u64::MAX, -1),
        ] {
            let clock = Apart::new(reading, 0);
            let stamp = OrderClock::new(clock as Arc<dyn SharedClock>, BootEpoch::new(7)).stamp();
            assert_eq!(
                stamp.columns().1,
                stored,
                "a reading of {reading} is stored as {stored}: one above the signed range is \
                 stored where a reader refuses it, and never as a later reading than the one taken"
            );
        }
    }
}
