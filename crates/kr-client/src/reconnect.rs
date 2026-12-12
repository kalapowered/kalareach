//! Reconnecting, and what a reconnect is not allowed to carry across.
//!
//! Section 23: reconnect uses jittered exponential backoff from 250 ms to 30 seconds and resets
//! after a stable connection. It creates a new connection identity and input stream; old raw input
//! is never replayed. The client restores state through cursors and receipts.
//!
//! The backoff itself lives in `kr-transport`. What lives here is the loop that times the delay
//! between attempts and decides when a connection counted as stable. A client carries its cursors
//! across a disconnect ([`crate::session::Session::resume`]), so the next subscription starts where
//! this one stopped, and nothing else: every keystroke that had not been acknowledged is dropped.

use std::time::Duration;

use tokio::time::Instant;

use kr_transport::reconnect::Backoff;

/// The longest the first delay of a loop that spreads it can be.
const FIRST_WAIT_BOUND: Duration = Duration::from_secs(1);

/// Drives the delay between connection attempts.
///
/// It is a thin shell over the transport's backoff: the client's contribution is knowing when a
/// connection counted as stable, which is what resets the ladder. A connection's life is read from
/// the runtime's clock, which is the system's monotonic clock unless a case pauses it.
#[derive(Debug)]
pub struct ReconnectLoop {
    backoff: Backoff,
    connected_at: Option<Instant>,
}

impl Default for ReconnectLoop {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconnectLoop {
    /// Creates a loop at the shortest delay. Its first delay, at its start and after each reset, is
    /// exactly the shortest delay: the delays from the second on are jittered.
    #[must_use]
    pub fn new() -> Self {
        Self {
            backoff: Backoff::default(),
            connected_at: None,
        }
    }

    /// Creates a loop whose first delay is drawn from the shortest delay to one second, at its start
    /// and after each reset, so that devices that lost a host at the same moment do not all retry at
    /// one instant. That first delay can be longer than the second, whose ceiling, like every
    /// ceiling of the ladder, is unchanged, and so is [`ReconnectLoop::ceiling`].
    #[must_use]
    pub fn spreading_first_wait() -> Self {
        Self {
            backoff: Backoff::default().spreading_first_wait(FIRST_WAIT_BOUND),
            connected_at: None,
        }
    }

    /// Starts the ladder over, as a connection that lasted long enough does, for a loop that has
    /// no connection to count: the next delay is the first again, spread as the loop was made to
    /// spread it, and a connection that was recorded and not ended is forgotten.
    pub fn reset(&mut self) {
        self.backoff.reset();
        self.connected_at = None;
    }

    /// Records that a connection was established.
    pub fn connected(&mut self) {
        self.connected_at = Some(Instant::now());
    }

    /// Records that the connection ended, and returns how long to wait before the next attempt.
    ///
    /// A connection that lasted long enough to count as stable resets the ladder; one that died
    /// immediately does not, so a host that accepts and then drops is not retried every 250 ms.
    pub fn disconnected(&mut self) -> Duration {
        self.end_connection(Backoff::next_delay)
    }

    /// Returns the current ceiling, before jitter.
    #[must_use]
    pub fn ceiling(&self) -> Duration {
        self.backoff.ceiling()
    }

    /// Like [`ReconnectLoop::disconnected`], with the draw of the delay chosen by the case.
    #[cfg(test)]
    fn disconnected_with(&mut self, draw: impl FnOnce() -> Option<u64>) -> Duration {
        self.end_connection(|backoff| backoff.next_delay_with(draw))
    }

    /// Ends the connection: takes the time it was established, so that it counts once, tells the
    /// backoff how long it lasted, and returns the next delay as `next_delay` picks it. The shipped
    /// method and the one that a case gives a draw both end a connection here.
    fn end_connection(&mut self, next_delay: impl FnOnce(&mut Backoff) -> Duration) -> Duration {
        if let Some(connected_at) = self.connected_at.take() {
            self.backoff.observe_connection(connected_at.elapsed());
        }
        next_delay(&mut self.backoff)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_transport::reconnect::{BACKOFF_MAX, BACKOFF_MIN, STABLE_CONNECTION};

    #[test]
    fn the_delay_grows_until_a_connection_lasts() {
        let mut loop_ = ReconnectLoop::new();
        assert_eq!(loop_.ceiling(), BACKOFF_MIN);
        for _ in 0..12 {
            let delay = loop_.disconnected();
            assert!(delay >= BACKOFF_MIN && delay <= BACKOFF_MAX);
        }
        assert_eq!(loop_.ceiling(), BACKOFF_MAX);
    }

    fn millis(delay: Duration) -> u64 {
        u64::try_from(delay.as_millis()).expect("a delay in milliseconds")
    }

    /// A loop that is not asked to spread waits exactly the shortest delay first, whatever the draw.
    #[test]
    fn a_reconnect_loop_made_plainly_waits_exactly_the_minimum_first() {
        for draw in [Some(0), Some(750), Some(u64::MAX), None] {
            assert_eq!(
                millis(ReconnectLoop::new().disconnected_with(|| draw)),
                250,
                "{draw:?}"
            );
            assert_eq!(
                millis(ReconnectLoop::default().disconnected_with(|| draw)),
                250,
                "{draw:?}"
            );
        }
    }

    /// The device's loop draws its first delay from 250 ms to 1 s, 751 values, so two devices that
    /// lost a host at the same moment, with the draws at the two ends of the range, come back at two
    /// moments, 750 ms apart.
    #[test]
    fn the_reconnect_loop_spreads_its_first_wait() {
        let mut early = ReconnectLoop::spreading_first_wait();
        let mut late = ReconnectLoop::spreading_first_wait();
        let first = millis(early.disconnected_with(|| Some(0)));
        let second = millis(late.disconnected_with(|| Some(750)));
        assert_eq!((first, second), (250, 1_000));
        assert_eq!(
            millis(ReconnectLoop::spreading_first_wait().disconnected_with(|| Some(u64::MAX))),
            250 + u64::MAX % 751
        );
        assert_eq!(
            millis(ReconnectLoop::spreading_first_wait().disconnected_with(|| None)),
            1_000
        );
    }

    /// The spread leaves the ceilings where they were: what `ceiling()` says, and what the delays
    /// from the second on are drawn up to.
    #[test]
    fn the_spread_leaves_the_ceilings_as_they_were() {
        let mut plain = ReconnectLoop::new();
        let mut spread = ReconnectLoop::spreading_first_wait();
        assert_eq!(spread.ceiling(), plain.ceiling());
        for _ in 0..9 {
            plain.disconnected_with(|| None);
            spread.disconnected_with(|| None);
            assert_eq!(spread.ceiling(), plain.ceiling());
        }
        assert_eq!(spread.ceiling(), BACKOFF_MAX);
    }

    /// A reset starts the ladder over without a link: the next delay is the first again, spread as
    /// the loop was made to spread it, or exactly the shortest for a loop made plainly.
    #[test]
    fn a_reset_starts_the_ladder_over_and_keeps_its_spread() {
        let mut spread = ReconnectLoop::spreading_first_wait();
        let mut plain = ReconnectLoop::new();
        for _ in 0..3 {
            spread.disconnected_with(|| Some(0));
            plain.disconnected_with(|| Some(0));
        }
        assert_eq!(spread.ceiling(), BACKOFF_MIN * 8);
        spread.reset();
        plain.reset();
        assert_eq!(spread.ceiling(), BACKOFF_MIN);
        assert_eq!(plain.ceiling(), BACKOFF_MIN);
        assert_eq!(
            millis(spread.disconnected_with(|| Some(u64::MAX))),
            250 + u64::MAX % 751
        );
        assert_eq!(millis(spread.disconnected_with(|| None)), 500);
        assert_eq!(millis(plain.disconnected_with(|| Some(u64::MAX))), 250);
    }

    /// A reset forgets a link that was recorded and not ended, so that its life is not counted at
    /// the next end: the fourth delay after the reset is the fourth, up to 2 s.
    #[tokio::test(start_paused = true)]
    async fn a_reset_forgets_a_link_that_has_not_ended() {
        let mut loop_ = ReconnectLoop::spreading_first_wait();
        loop_.connected();
        loop_.reset();
        for expected in [1_000, 500, 1_000] {
            assert_eq!(millis(loop_.disconnected_with(|| None)), expected);
        }
        tokio::time::advance(STABLE_CONNECTION).await;
        assert_eq!(millis(loop_.disconnected_with(|| None)), 2_000);
    }

    /// A link that lasted long enough starts the ladder over, the spread with it, and a link that
    /// ended soon does not. The link's life is read from the runtime's clock, which a case moves.
    #[tokio::test(start_paused = true)]
    async fn the_reconnect_loop_spreads_again_after_a_stable_link() {
        let mut loop_ = ReconnectLoop::spreading_first_wait();
        for _ in 0..3 {
            loop_.disconnected_with(|| Some(0));
        }

        loop_.connected();
        tokio::time::advance(STABLE_CONNECTION - Duration::from_secs(1)).await;
        // After a link that ended soon the next delay is the fourth: up to 2 s.
        assert_eq!(millis(loop_.disconnected_with(|| None)), 2_000);

        loop_.connected();
        tokio::time::advance(STABLE_CONNECTION).await;
        assert_eq!(
            millis(loop_.disconnected_with(|| Some(u64::MAX))),
            250 + u64::MAX % 751
        );
        assert_eq!(millis(loop_.disconnected_with(|| None)), 500);
    }
}
