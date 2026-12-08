//! What the worker saw of its session's own work, waiting to be written to the session's journal.
//!
//! The attention store reads an agent turn that ended and a command that failed from the journal's
//! host events, so each is written there before anything reads it. Two places see them: the broker,
//! which reads an agent's server say that a turn ended, and the session, which is told by the shell
//! that a command finished. Each queues under a lock of its own (the broker's state, the session),
//! so the queue's lock is the last a caller takes and takes no other while it is held: it is a
//! leaf, and neither place waits for the other.
//!
//! A notice is queued with the stamp that was read where it was decided, and keeps that stamp for as
//! long as it waits: the journal writes the stamp the decision had, never one read when the write
//! happens. A notice that was decided where no order clock had been set holds none.
//!
//! A notice leaves the queue only once the journal has taken it, so one the journal refuses waits
//! for the journal's recovery, and a closing session writes what is queued before it commits its
//! closure. A session with no journal has nowhere to write them and keeps none.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use kr_protocol::attention::SessionEventNotice;

use crate::production::OrderStamp;

/// A notice and where in the order of the boot it was decided, when an order clock was set.
pub type Queued = (SessionEventNotice, Option<OrderStamp>);

/// The notices of one session that its journal has yet to take, oldest first.
#[derive(Debug, Default)]
pub struct SessionNotices {
    queue: Mutex<VecDeque<Queued>>,
    queued: tokio::sync::Notify,
}

/// How many notices the queue holds before it sheds the notices that may be shed. A journal that
/// takes nothing, such as one whose store is full, leaves the queue growing; the rows that start a
/// wait or start a turn are the ones given up, and the rows that end one, and the row that says the
/// person attended a wait, are not.
pub const CAPACITY: usize = 256;

impl SessionNotices {
    /// Queues one notice with its stamp and wakes the task that writes them.
    pub fn push(&self, notice: SessionEventNotice, stamp: Option<OrderStamp>) {
        self.lock().push_back((notice, stamp));
        self.queued.notify_one();
    }

    /// Queues one notice that may be given up, as [`Self::push`] does, unless the queue already
    /// holds [`CAPACITY`] notices, in which case the notice is dropped.
    pub fn push_sheddable(&self, notice: SessionEventNotice, stamp: Option<OrderStamp>) {
        {
            let mut queue = self.lock();
            if queue.len() >= CAPACITY {
                return;
            }
            queue.push_back((notice, stamp));
        }
        self.queued.notify_one();
    }

    /// Returns the oldest notice the journal has not taken, with its stamp, leaving it queued.
    #[must_use]
    pub fn front(&self) -> Option<Queued> {
        self.lock().front().cloned()
    }

    /// Drops the oldest notice and its stamp, which the journal has taken.
    pub fn taken(&self) {
        self.lock().pop_front();
    }

    /// Drops every notice, for a session that has no journal to take them.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Whether no notice waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Waits until a notice may have been queued.
    pub async fn queued(&self) {
        self.queued.notified().await;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<Queued>> {
        // Every change is one push or pop, so a panic elsewhere leaves nothing half done.
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::scalars::U64;

    use super::*;

    fn notice() -> SessionEventNotice {
        SessionEventNotice::CommandCompleted {
            exit_status: U64::new(1),
        }
    }

    /// The queue sheds the notices that may be shed once it holds its capacity, and takes the
    /// notices that may not be shed whatever it holds.
    #[test]
    fn a_full_queue_sheds_the_notices_that_may_be_shed_and_keeps_the_others() {
        let queue = SessionNotices::default();
        for _ in 0..CAPACITY + 10 {
            queue.push_sheddable(notice(), None);
        }
        let held = |queue: &SessionNotices| {
            let mut held = 0;
            for _ in 0..CAPACITY + 20 {
                if queue.front().is_none() {
                    break;
                }
                queue.taken();
                held += 1;
            }
            held
        };
        let first = held(&queue);
        assert_eq!(first, CAPACITY, "the queue holds no more than its capacity");
        for _ in 0..CAPACITY {
            queue.push_sheddable(notice(), None);
        }
        queue.push(notice(), None);
        assert_eq!(
            held(&queue),
            CAPACITY + 1,
            "a notice that may not be shed is queued whatever the queue holds"
        );
    }
}
