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
/// With the default bounds the schedule is this, where a backoff that does not spread its first
/// delay draws the first one from a range of one value:
///
/// | Delay | Ceiling | Drawn from the minimum to |
/// | --- | --- | --- |
/// | 1 | 250 ms | 250 ms, so exactly 250 ms |
/// | 2 | 500 ms | 500 ms |
/// | 3 | 1 s | 1 s |
/// | 4 | 2 s | 2 s |
/// | 5 | 4 s | 4 s |
/// | 6 | 8 s | 8 s |
/// | 7 | 16 s | 16 s |
/// | 8 and later | 30 s | 30 s |
///
/// A backoff made without [`Backoff::spreading_first_wait`], as [`Backoff::default`] is, waits
/// exactly the minimum first. Its delays from the second on are spread, so a fleet of devices that
/// lost the same relay does not return in step after its first retry, which is the failure mode
/// backoff without jitter produces. A backoff made with it draws its first delay, at its start and
/// after each reset, from the minimum to a bound of the caller's choice, so that first retry is
/// spread as well. The first delay can then be longer than the second, whose ceiling is
/// unchanged.
///
/// A draw fails only when the cryptography library is unusable. The schedule does not rely on its
/// callers having stopped before that: a failed draw waits the longest delay of its step, the top
/// of its range, so a failure delays a retry and never hurries one. That is the ceiling, except at
/// a spread first delay, where it is the bound of that delay.
#[derive(Clone, Debug)]
pub struct Backoff {
    ceiling: Duration,
    minimum: Duration,
    maximum: Duration,
    /// The longest the first delay of a run can be: the minimum unless the first delay is spread.
    first_bound: Duration,
    /// Whether no delay has been returned since the start or the last reset.
    at_start: bool,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new(BACKOFF_MIN, BACKOFF_MAX)
    }
}

impl Backoff {
    /// Creates a backoff between two delays.
    ///
    /// The schedule is supported for bounds that meet these conditions:
    ///
    /// - the minimum is above zero and not above the maximum;
    /// - each bound is a whole number of milliseconds, and a `u64` holds that number;
    /// - no bound is above half of `Duration::MAX`, since the ceiling doubles.
    ///
    /// Other pairs are not supported, and the delays they give are not those of the schedule:
    ///
    /// - a minimum above the maximum gives the minimum, which is above the maximum;
    /// - a minimum of zero keeps every ceiling at zero, so every delay is 0 ms except a spread
    ///   first delay;
    /// - a fraction of a millisecond is cut, in the bound that [`Backoff::spreading_first_wait`]
    ///   takes as in the two bounds, so a delay can be shorter than the minimum, and can be 0 ms
    ///   when the minimum is below one millisecond;
    /// - a bound beyond the range of a `u64` count of milliseconds loses its stated value: a
    ///   minimum above it counts as zero, so a delay can be 0 ms, and a maximum above it is held at
    ///   that count;
    /// - [`Backoff::next_delay`] panics when it doubles a ceiling above half of `Duration::MAX`,
    ///   which a bound above that value leads to.
    #[must_use]
    pub fn new(minimum: Duration, maximum: Duration) -> Self {
        Self {
            ceiling: minimum,
            minimum,
            maximum,
            first_bound: minimum,
            at_start: true,
        }
    }

    /// Makes the first delay of each run, at the start and after each reset, range from the minimum
    /// up to `bound`, which is held between the minimum and the maximum of this backoff. The
    /// ceilings, and so [`Backoff::ceiling`], do not change.
    #[must_use]
    pub fn spreading_first_wait(mut self, bound: Duration) -> Self {
        self.first_bound = bound.min(self.maximum).max(self.minimum);
        self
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

    /// The next delay, from the draw given, and the next ceiling.
    ///
    /// The arithmetic is in whole milliseconds. It holds for the bounds that every shipped caller
    /// passes: a minimum above zero and not above the maximum, both a whole number of milliseconds
    /// that a `u64` holds, and a ceiling whose double a `Duration` holds. They are 250 ms and 30 s
    /// (the default: the device's reconnect loops and the controller's loops), 1 s and 60 s (the
    /// organisation lease), 60 s and 300 s (the organisation refresh), 100 ms and 5 s (the
    /// request retry), and 60 s and one hour (backup production). Other pairs are not supported:
    /// a minimum above the maximum gives the minimum, above the maximum; a minimum of zero keeps
    /// every ceiling at zero; a range that spans every `u64` millisecond loses its last
    /// millisecond to saturation; fractions of a millisecond are cut; a duration beyond the range
    /// of a `u64` count of milliseconds loses its stated bound (a minimum above that count is
    /// taken as zero, and a maximum above it is held at it); and doubling a ceiling above half of
    /// `Duration::MAX` panics.
    ///
    /// Three kinds of pair can give a wait of 0 ms, against the comment at the draw that a failing
    /// endpoint is never retried immediately: a minimum of zero, a minimum below one millisecond
    /// (cut to zero), and a minimum beyond the range of a `u64` count of milliseconds (taken as
    /// zero). These faults are older than the failed draw and the spread, and no shipped caller
    /// reaches them.
    fn delay_with(&mut self, draw: impl FnOnce() -> Option<u64>) -> Duration {
        let ceiling = self.ceiling;
        let upper = if self.at_start {
            ceiling.max(self.first_bound)
        } else {
            ceiling
        };
        self.at_start = false;
        self.ceiling = (self.ceiling * 2).min(self.maximum);
        let millis = u64::try_from(upper.as_millis()).unwrap_or(u64::MAX);
        let floor = u64::try_from(self.minimum.as_millis()).unwrap_or(0);
        let span = millis.saturating_sub(floor).saturating_add(1);
        // Held at the minimum so a failing endpoint is never retried immediately. The draw comes
        // from the same generator as everything else in this crate rather than from a second
        // random source. The range holds `span` values, so its largest offset is `span - 1`, which
        // is what a failed draw takes: the delay is then the top of its range and never beyond it.
        let offset = draw().map_or(span - 1, |value| value % span);
        Duration::from_millis(floor.saturating_add(offset))
    }

    /// Returns the current ceiling, before any jitter. The first delay of a run that spreads its
    /// first delay can go above it, up to the bound it was given.
    #[must_use]
    pub const fn ceiling(&self) -> Duration {
        self.ceiling
    }

    /// Resets the ceiling to the minimum.
    pub fn reset(&mut self) {
        self.ceiling = self.minimum;
        self.at_start = true;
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

    const FIRST_BOUND: Duration = Duration::from_secs(1);

    fn spreading() -> Backoff {
        Backoff::default().spreading_first_wait(FIRST_BOUND)
    }

    /// KR-REQ-23.22: a backoff that is not asked to spread its first delay waits exactly the minimum
    /// first, whatever the draw, and again after a reset. This holds for every caller that does not
    /// ask.
    #[test]
    fn a_default_backoff_still_waits_exactly_the_minimum_first() {
        for draw in [Some(0), Some(1), Some(750), Some(u64::MAX), None] {
            let mut backoff = Backoff::default();
            assert_eq!(millis(backoff.next_delay_with(|| draw)), 250, "{draw:?}");
            backoff.next_delay_with(|| draw);
            backoff.observe_connection(STABLE_CONNECTION);
            assert_eq!(millis(backoff.next_delay_with(|| draw)), 250, "{draw:?}");
        }
    }

    /// KR-REQ-23.22: a backoff that spreads its first delay draws it from the minimum to its bound,
    /// 751 values from 250 ms to 1 s, and takes the draw as the other delays do.
    #[test]
    fn a_backoff_with_a_spread_first_wait_draws_it_between_the_minimum_and_its_bound() {
        for (draw, expected) in [
            (0, 250),
            (1, 251),
            (750, 1_000),
            (751, 250),
            (u64::MAX, 250 + u64::MAX % 751),
        ] {
            assert_eq!(
                millis(spreading().next_delay_with(|| Some(draw))),
                expected,
                "draw {draw}"
            );
        }
        assert_eq!(250 + u64::MAX % 751, 499);
    }

    /// KR-REQ-23.22: a failed draw at a spread first delay waits the bound, the longest delay of
    /// that step, and the delay after it is the ceiling of its own step: the first delay can be
    /// longer than the second.
    #[test]
    fn a_failed_draw_at_a_spread_first_wait_waits_its_bound() {
        let mut backoff = spreading();
        assert_eq!(millis(backoff.next_delay_with(|| None)), 1_000);
        assert_eq!(millis(backoff.next_delay_with(|| None)), 500);
        assert_eq!(millis(backoff.next_delay_with(|| None)), 1_000);
    }

    /// KR-REQ-23.22: the spread comes back after a stable connection resets the ladder, which is
    /// when a fleet's first retries gather, and it does not come back after a brief one.
    #[test]
    fn the_spread_applies_again_after_a_stable_connection_resets_the_ladder() {
        let mut backoff = spreading();
        backoff.next_delay_with(|| Some(0));
        backoff.next_delay_with(|| Some(0));
        backoff.next_delay_with(|| Some(0));

        backoff.observe_connection(Duration::from_secs(1));
        // After a brief connection the next delay is the fourth: up to the ceiling of 2 s.
        assert_eq!(millis(backoff.clone().next_delay_with(|| None)), 2_000);

        backoff.observe_connection(STABLE_CONNECTION);
        assert_eq!(
            millis(backoff.clone().next_delay_with(|| Some(u64::MAX))),
            499
        );
        assert_eq!(millis(backoff.next_delay_with(|| None)), 1_000);
    }

    /// KR-REQ-23.22: the spread leaves the ceilings alone, so `ceiling()` is what it was for every
    /// user of it, and the delays from the second on are drawn as they were.
    #[test]
    fn the_spread_does_not_change_the_ceilings() {
        let mut plain = Backoff::default();
        let mut spread = spreading();
        assert_eq!(spread.ceiling(), plain.ceiling());
        let mut ceilings = Vec::new();
        for _ in 0..9 {
            plain.next_delay_with(|| Some(u64::MAX));
            spread.next_delay_with(|| Some(u64::MAX));
            assert_eq!(spread.ceiling(), plain.ceiling());
            ceilings.push(millis(spread.ceiling()));
            assert_eq!(
                millis(plain.clone().next_delay_with(|| Some(u64::MAX))),
                millis(spread.clone().next_delay_with(|| Some(u64::MAX)))
            );
        }
        assert_eq!(
            ceilings,
            [
                500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000
            ]
        );
    }

    /// KR-REQ-23.22: the bound of a spread first delay is held between the minimum and the maximum
    /// of the backoff, and a backoff whose bounds are equal waits that long every time.
    #[test]
    fn the_bound_of_a_spread_first_wait_is_held_between_the_minimum_and_the_maximum() {
        let below = Backoff::default().spreading_first_wait(Duration::from_millis(100));
        assert_eq!(millis(below.clone().next_delay_with(|| None)), 250);
        assert_eq!(
            millis(below.clone().next_delay_with(|| Some(u64::MAX))),
            250
        );
        let above = Backoff::default().spreading_first_wait(Duration::from_secs(60));
        assert_eq!(millis(above.clone().next_delay_with(|| None)), 30_000);

        let mut fixed = Backoff::new(Duration::from_millis(250), Duration::from_millis(250))
            .spreading_first_wait(FIRST_BOUND);
        for _ in 0..3 {
            assert_eq!(millis(fixed.next_delay_with(|| Some(u64::MAX))), 250);
            assert_eq!(millis(fixed.next_delay_with(|| None)), 250);
        }
    }

    /// KR-REQ-23.22: the first delay is the first of a run, not a delay at the minimum: a backoff
    /// whose ceiling stays at a minimum of nothing spreads its first delay only.
    #[test]
    fn a_backoff_with_no_minimum_spreads_only_its_first_wait() {
        let mut backoff =
            Backoff::new(Duration::ZERO, BACKOFF_MAX).spreading_first_wait(FIRST_BOUND);
        assert_eq!(millis(backoff.next_delay_with(|| Some(1_000))), 1_000);
        assert_eq!(millis(backoff.next_delay_with(|| Some(u64::MAX))), 0);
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
