//! The clock expiries are measured on.
//!
//! An expiry is a wall-clock instant, because it is a retention policy rather than an authority
//! deadline: "twenty-four hours" has to survive a restart and a suspend, which a process-anchored
//! reading does not. Authority deadlines are the transport's own continuous clock and are decided
//! before a request reaches this service; nothing here lengthens one.
//!
//! A life that must not be lengthened by the wall clock is kept on two clocks. A reading is a wall
//! time and the boot's own counter taken together, with the identity of the boot the counter was
//! read in ([`Reading`]); a row that is read in another boot has no boot time to compare and ends
//! by its wall time alone.

use kr_protocol::ids::BootEpoch;
use kr_protocol::scalars::TimestampMs;

/// The boot's own counter, with the identity of the boot it counts in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootReading {
    /// The boot the counter was read in.
    pub epoch: BootEpoch,
    /// Milliseconds on the counter that orders two readings of one boot.
    pub elapsed_ms: u64,
}

/// A wall time and a boot time made at one reading: the wall time first, then the boot's counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    /// The wall-clock instant, in milliseconds since the Unix epoch.
    pub wall: TimestampMs,
    /// The boot's counter, or `None` where this host cannot vouch for the boot it runs in.
    pub boot: Option<BootReading>,
}

/// The clock this service reads expiries from.
pub trait Clock: std::fmt::Debug + Send + Sync {
    /// Returns the current wall-clock instant, in milliseconds since the Unix epoch.
    fn now_ms(&self) -> TimestampMs;

    /// Returns the boot's counter and the boot it counts in, or `None` where the host cannot
    /// vouch for the boot: it has no identity for it, or its record of boots cannot tell it from
    /// another. A life made at such a reading carries no boot time, and every row is read as one
    /// of another boot.
    fn boot(&self) -> Option<BootReading>;

    /// Returns a wall time and a boot time made at one reading.
    fn reading(&self) -> Reading {
        let wall = self.now_ms();
        let boot = self.boot();
        Reading { wall, boot }
    }
}

/// The operating system's wall clock.
///
/// It carries no boot identity, so every life made on it ends by its wall time alone.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> TimestampMs {
        kr_ipc::now_ms()
    }

    fn boot(&self) -> Option<BootReading> {
        None
    }
}

/// A clock the caller sets.
///
/// An expiry sweep runs at an instant the caller chooses, so a host reconciling a long suspend, or
/// a test covering the twenty-four-hour and seven-day windows, drives this rather than waiting. It
/// reads one boot until a test says otherwise, and its boot counter moves with
/// [`ManualClock::advance`] and never with [`ManualClock::set`], as a wall step does not move the
/// counter of a real boot.
#[derive(Debug)]
pub struct ManualClock {
    now_ms: std::sync::atomic::AtomicU64,
    boot: std::sync::Mutex<Option<BootReading>>,
}

impl ManualClock {
    /// Creates a clock reading `now_ms`, in boot 1 at counter 0.
    #[must_use]
    pub fn new(now_ms: u64) -> Self {
        Self {
            now_ms: std::sync::atomic::AtomicU64::new(now_ms),
            boot: std::sync::Mutex::new(Some(BootReading {
                epoch: BootEpoch::new(1),
                elapsed_ms: 0,
            })),
        }
    }

    /// Sets the wall instant this clock reads. The boot counter does not move.
    pub fn set(&self, now_ms: u64) {
        self.now_ms
            .store(now_ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// Moves this clock forward: the wall instant and the boot counter, by the same amount.
    pub fn advance(&self, millis: u64) {
        self.now_ms
            .fetch_add(millis, std::sync::atomic::Ordering::SeqCst);
        if let Some(boot) = self.boot_cell().as_mut() {
            boot.elapsed_ms = boot.elapsed_ms.saturating_add(millis);
        }
    }

    /// Moves the boot counter and not the wall instant, as a wall step back does.
    pub fn advance_boot_only(&self, millis: u64) {
        if let Some(boot) = self.boot_cell().as_mut() {
            boot.elapsed_ms = boot.elapsed_ms.saturating_add(millis);
        }
    }

    /// Reads as boot `epoch` at counter `elapsed_ms`, as the first reading after a restart does.
    pub fn set_boot(&self, epoch: u64, elapsed_ms: u64) {
        *self.boot_cell() = Some(BootReading {
            epoch: BootEpoch::new(epoch),
            elapsed_ms,
        });
    }

    /// Reads as a host that cannot vouch for its boot.
    pub fn lose_boot(&self) {
        *self.boot_cell() = None;
    }

    fn boot_cell(&self) -> std::sync::MutexGuard<'_, Option<BootReading>> {
        self.boot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> TimestampMs {
        TimestampMs::new(self.now_ms.load(std::sync::atomic::Ordering::SeqCst))
    }

    fn boot(&self) -> Option<BootReading> {
        *self.boot_cell()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manual_clock_reads_what_it_was_set_to() {
        let clock = ManualClock::new(1000);
        assert_eq!(clock.now_ms(), TimestampMs::new(1000));
        clock.advance(500);
        assert_eq!(clock.now_ms(), TimestampMs::new(1500));
        clock.set(7);
        assert_eq!(clock.now_ms(), TimestampMs::new(7));
    }

    #[test]
    fn the_system_clock_moves_forward() {
        let clock = SystemClock;
        assert!(clock.now_ms().get() > 0);
    }

    #[test]
    fn a_wall_step_leaves_the_boot_counter_where_it_was() {
        let clock = ManualClock::new(10_000);
        clock.advance(500);
        clock.set(1_000);
        let reading = clock.reading();
        assert_eq!(reading.wall, TimestampMs::new(1_000));
        assert_eq!(
            reading.boot,
            Some(BootReading {
                epoch: BootEpoch::new(1),
                elapsed_ms: 500
            })
        );
    }

    #[test]
    fn a_manual_clock_can_read_another_boot_or_none() {
        let clock = ManualClock::new(10_000);
        clock.set_boot(2, 40);
        assert_eq!(clock.boot().map(|boot| boot.epoch), Some(BootEpoch::new(2)));
        clock.lose_boot();
        assert_eq!(clock.reading().boot, None);
        clock.advance(5);
        assert_eq!(clock.boot(), None);
    }

    #[test]
    fn the_system_clock_vouches_for_no_boot() {
        assert_eq!(SystemClock.boot(), None);
    }
}
