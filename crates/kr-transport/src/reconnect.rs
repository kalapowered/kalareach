//! Reconnect backoff, and what a reconnect is allowed to carry across.
//!
//! Section 23: reconnect uses jittered exponential backoff from 250 ms to 30 seconds and resets
//! after a stable connection. It creates a new connection identity and input stream; old raw input
//! is never replayed. The client restores state through cursors and receipts.
//!
//! The backoff is here. The "never replayed" half needs no type of its own: a connection identity
//! comes from the host in `hello` and an input sequence belongs to one connection, so the
//! backoff only times the delay between attempts and carries no input. Section 9 says unsent or
//! ambiguously delivered keystrokes are discarded, never replayed.

use std::time::Duration;

use kr_protocol::limits::{INACTIVITY_THRESHOLD, RECONNECT_BACKOFF_MAX, RECONNECT_BACKOFF_MIN};

/// The shortest reconnect delay.
pub const BACKOFF_MIN: Duration = Duration::from_millis(RECONNECT_BACKOFF_MIN.get());

/// The longest reconnect delay.
pub const BACKOFF_MAX: Duration = Duration::from_millis(RECONNECT_BACKOFF_MAX.get());

/// How long a connection must last to count as stable.
///
/// The specification says the backoff resets "after a stable connection" without fixing a number.
/// The inactivity threshold is the one interval the protocol already treats as "long enough to
/// draw a conclusion about this connection", so it is reused rather than invented.
pub const STABLE_CONNECTION: Duration = Duration::from_millis(INACTIVITY_THRESHOLD.get());

/// Jittered exponential backoff between connection attempts.
///
/// The ceiling starts at the minimum and doubles with each delay up to the maximum. Each delay is
/// drawn from the minimum to the current ceiling, both included, so no delay is shorter than the
/// minimum. The draw is a 64-bit value reduced by remainder, so every delay in the range is equally
/// likely up to a bias of the range over 2^64.
///
/// The range of the first delay holds one value, so the first delay is exactly the minimum. The
/// delays from the second on are spread, so a fleet of devices that lost the same relay does not
/// return in step after its first retry, which is the failure mode backoff without jitter
/// produces.
///
/// A draw fails only when the cryptography library is unusable. The schedule does not rely on its
/// callers having stopped before that: a failed draw waits the longest delay of its step, the
/// ceiling, so a failure delays a retry and never hurries one.
#[derive(Clone, Debug)]
pub struct Backoff {
    ceiling: Duration,
    minimum: Duration,
    maximum: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new(BACKOFF_MIN, BACKOFF_MAX)
    }
}

impl Backoff {
    /// Creates a backoff between two delays.
    #[must_use]
    pub fn new(minimum: Duration, maximum: Duration) -> Self {
        Self {
            ceiling: minimum,
            minimum,
            maximum,
        }
    }

    /// Returns the next delay and raises the ceiling.
    pub fn next_delay(&mut self) -> Duration {
        self.delay_with(|| crate::random::fresh_u64().ok())
    }

    /// Returns the next delay with the draw chosen by the caller, and raises the ceiling. `None`
    /// is a draw that failed.
    ///
    /// This is how a case of this crate or of a crate that waits on this schedule picks the draw a
    /// delay is made from, so that it can check a delay exactly. It is compiled only with the
    /// `testing` feature, which no shipped build enables.
    #[cfg(feature = "testing")]
    pub fn next_delay_with(&mut self, draw: impl FnOnce() -> Option<u64>) -> Duration {
        self.delay_with(draw)
    }

    fn delay_with(&mut self, draw: impl FnOnce() -> Option<u64>) -> Duration {
        let ceiling = self.ceiling;
        self.ceiling = (self.ceiling * 2).min(self.maximum);
        let millis = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
        let floor = u64::try_from(self.minimum.as_millis()).unwrap_or(0);
        let span = millis.saturating_sub(floor).saturating_add(1);
        // Held at the minimum so a failing endpoint is never retried immediately. The draw comes
        // from the same generator as everything else in this crate rather than from a second
        // random source. The range holds `span` values, so its largest offset is `span - 1`, which
        // is what a failed draw takes: the delay is then the ceiling and never beyond it.
        let offset = draw().map_or(span - 1, |value| value % span);
        Duration::from_millis(floor.saturating_add(offset))
    }

    /// Returns the current ceiling, before any jitter.
    #[must_use]
    pub const fn ceiling(&self) -> Duration {
        self.ceiling
    }

    /// Resets the ceiling to the minimum.
    pub fn reset(&mut self) {
        self.ceiling = self.minimum;
    }

    /// Resets the ceiling when a connection lasted long enough to count as stable.
    ///
    /// A connection that dies immediately does not reset the backoff, which is what stops a host
    /// that accepts and then drops from being retried every 250 ms forever.
    pub fn observe_connection(&mut self, lifetime: Duration) {
        if lifetime >= STABLE_CONNECTION {
            self.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KR-REQ-23.22: reconnect backoff runs from 250 ms up to 30 seconds.
    #[test]
    fn the_backoff_starts_at_the_minimum_and_doubles_to_the_maximum() {
        assert_eq!(BACKOFF_MIN, Duration::from_millis(250));
        assert_eq!(BACKOFF_MAX, Duration::from_secs(30));
        let mut backoff = Backoff::default();
        assert_eq!(backoff.ceiling(), BACKOFF_MIN);
        let mut seen = Vec::new();
        for _ in 0..12 {
            seen.push(backoff.next_delay());
        }
        assert_eq!(backoff.ceiling(), BACKOFF_MAX);
        assert!(seen.iter().all(|delay| *delay <= BACKOFF_MAX));
        assert!(seen.iter().all(|delay| *delay >= BACKOFF_MIN));

        // Each attempt draws below the ceiling it started with, and the ceiling doubles from
        // 250 ms until it is held at 30 seconds.
        let mut backoff = Backoff::default();
        let mut ceilings = Vec::new();
        for _ in 0..9 {
            let ceiling = backoff.ceiling();
            let delay = backoff.next_delay();
            assert!(
                delay >= BACKOFF_MIN && delay <= ceiling,
                "{delay:?} under {ceiling:?}"
            );
            ceilings.push(backoff.ceiling().as_millis());
        }
        assert_eq!(
            ceilings,
            [
                500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000
            ]
        );
    }

    /// KR-REQ-23.22: the backoff is jittered.
    #[test]
    fn the_delays_are_jittered_rather_than_a_fixed_ladder() {
        // Two independent ladders drawn from the same ceilings differ, which a fixed schedule
        // could not do. Drawn from a wide ceiling so the comparison is not a coin flip.
        let draw = || {
            let mut backoff = Backoff::default();
            (0..8).map(|_| backoff.next_delay()).collect::<Vec<_>>()
        };
        let mut differed = false;
        for _ in 0..8 {
            if draw() != draw() {
                differed = true;
                break;
            }
        }
        assert!(differed, "the delays carry jitter");
    }

    fn millis(delay: Duration) -> u64 {
        u64::try_from(delay.as_millis()).expect("a delay in milliseconds")
    }

    /// KR-REQ-23.22: a draw that fails never makes a retry come sooner. The delay is the longest of
    /// its step, the ceiling, on every step of the ladder.
    #[test]
    fn a_failed_draw_waits_the_ceiling_of_its_step() {
        let mut backoff = Backoff::default();
        let waited: Vec<u64> = (0..9)
            .map(|_| millis(backoff.next_delay_with(|| None)))
            .collect();
        assert_eq!(
            waited,
            [250, 500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000]
        );
    }

    /// KR-REQ-23.22: a failed draw is held to the maximum of the backoff, whatever bounds it has and
    /// whether or not the doubling lands on the maximum.
    #[test]
    fn a_failed_draw_never_exceeds_the_maximum() {
        for (minimum, maximum, expected) in [
            (
                250,
                30_000,
                vec![250, 500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000],
            ),
            (
                100,
                5_000,
                vec![100, 200, 400, 800, 1_600, 3_200, 5_000, 5_000],
            ),
            (
                1_000,
                60_000,
                vec![1_000, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000],
            ),
            (60_000, 60_000, vec![60_000, 60_000, 60_000]),
        ] {
            let mut backoff = Backoff::new(
                Duration::from_millis(minimum),
                Duration::from_millis(maximum),
            );
            let waited: Vec<u64> = (0..expected.len())
                .map(|_| millis(backoff.next_delay_with(|| None)))
                .collect();
            assert_eq!(waited, expected, "between {minimum} ms and {maximum} ms");
            assert!(waited.iter().all(|wait| *wait <= maximum));
        }
    }

    /// KR-REQ-23.22: a failed draw raises the ceiling as a good draw does, so a device that cannot
    /// draw still follows the ladder.
    #[test]
    fn a_failed_draw_raises_the_ceiling_like_any_other_wait() {
        let mut failed = Backoff::default();
        let mut drawn = Backoff::default();
        for _ in 0..9 {
            failed.next_delay_with(|| None);
            drawn.next_delay_with(|| Some(0));
            assert_eq!(failed.ceiling(), drawn.ceiling());
        }
        assert_eq!(failed.ceiling(), BACKOFF_MAX);
    }

    /// KR-REQ-23.22: a draw that succeeds is taken as it was: the minimum plus the draw, wrapped
    /// into the range of the step.
    #[test]
    fn a_good_draw_is_unchanged() {
        let mut backoff = Backoff::default();
        backoff.next_delay_with(|| Some(0));
        backoff.next_delay_with(|| Some(0));
        // The third wait draws from 250 ms to 1 s, 751 values.
        for (draw, expected) in [
            (0, 250),
            (1, 251),
            (750, 1_000),
            (751, 250),
            (u64::MAX, 250 + u64::MAX % 751),
        ] {
            let mut step = backoff.clone();
            assert_eq!(millis(step.next_delay_with(|| Some(draw))), expected);
        }
        assert_eq!(250 + u64::MAX % 751, 499);
        // The first wait has one value: a draw cannot move it.
        let mut first = Backoff::default();
        assert_eq!(millis(first.next_delay_with(|| Some(u64::MAX))), 250);
    }

    /// KR-REQ-23.22: the backoff resets after a stable connection only.
    #[test]
    fn a_stable_connection_resets_the_backoff_and_a_brief_one_does_not() {
        let mut backoff = Backoff::default();
        for _ in 0..6 {
            backoff.next_delay();
        }
        let raised = backoff.ceiling();
        assert!(raised > BACKOFF_MIN);

        backoff.observe_connection(Duration::from_secs(1));
        assert_eq!(
            backoff.ceiling(),
            raised,
            "a brief connection resets nothing"
        );

        backoff.observe_connection(STABLE_CONNECTION);
        assert_eq!(backoff.ceiling(), BACKOFF_MIN);
    }
}
