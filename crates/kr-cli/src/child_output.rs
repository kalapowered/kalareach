//! Reading what a child program prints, within limits.
//!
//! The output of a child is read on a thread of its own while the child runs, so that an answer of
//! any size cannot stall it. At most a fixed number of bytes is kept, and the rest is read and
//! thrown away, so that a child that prints more is not held up by a full pipe either. A pipe can
//! stay open after its child has ended or been ended, because a program the child started holds it:
//! such a reader is never waited for more than a short time, and never after the child was ended at
//! its limit.

use std::io::Read;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How long a reader is waited for after its child ended on its own. What the child printed is in
/// the pipe already, so the reader is done at once unless something else holds the pipe open.
pub const GRACE: Duration = Duration::from_secs(2);

/// What a reader thread has read so far, and the sign that it is done.
pub struct Collected {
    bytes: Arc<Mutex<Vec<u8>>>,
    done: Receiver<()>,
}

/// Starts reading `pipe` on a thread named `name`, keeping at most `limit` bytes.
///
/// The thread is detached and ends when the pipe ends: a read that returns no bytes or an error,
/// which comes once every holder of the pipe's write end has closed it. That is the child's end,
/// or, where the child started a program that keeps the pipe, that program's end; the thread then
/// reads on, keeps nothing past `limit` and holds no more memory than one chunk, and goes with the
/// process at the latest. No other mechanism ends it.
///
/// # Errors
///
/// Returns the failure of the system when the thread cannot be started.
pub fn collect(
    mut pipe: impl Read + Send + 'static,
    limit: usize,
    name: &str,
) -> std::io::Result<Collected> {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let (finished, done) = channel();
    let kept = Arc::clone(&bytes);
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let mut chunk = [0_u8; 4096];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        let mut held = kept.lock().unwrap_or_else(PoisonError::into_inner);
                        let room = limit.saturating_sub(held.len());
                        held.extend_from_slice(&chunk[..count.min(room)]);
                    }
                }
            }
            let _ = finished.send(());
        })?;
    Ok(Collected { bytes, done })
}

/// What a reader gave, and whether it is the whole answer.
pub struct Answer {
    /// What was read, at most the limit that was asked.
    pub bytes: Vec<u8>,
    /// Whether the pipe ended within the wait. Where it did not, a program that the child started
    /// may hold the pipe open, and `bytes` may be the front of the answer only: a caller that needs
    /// the whole answer takes this as a failure.
    pub complete: bool,
}

impl Collected {
    /// What was read: once the pipe has ended, or after `wait` where it has not. A reader that is
    /// still reading is left alone, and what it reads later is not looked at. Use
    /// [`Duration::ZERO`] after the child was ended at its limit.
    #[must_use]
    pub fn finish(self, wait: Duration) -> Answer {
        let complete = self.done.recv_timeout(wait).is_ok();
        let bytes = std::mem::take(&mut *self.bytes.lock().unwrap_or_else(PoisonError::into_inner));
        Answer { bytes, complete }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use super::collect;

    /// A pipe that gives its first bytes at once, and then stays open until the case lets go of
    /// the sender, or for thirty seconds at most.
    struct Held {
        first: Option<Vec<u8>>,
        hold: Receiver<()>,
    }

    impl Read for Held {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if let Some(first) = self.first.take() {
                buffer[..first.len()].copy_from_slice(&first);
                return Ok(first.len());
            }
            let _ = self.hold.recv_timeout(Duration::from_secs(30));
            Ok(0)
        }
    }

    #[test]
    fn a_pipe_that_stays_open_past_the_wait_is_not_a_whole_answer() {
        let (release, hold) = channel::<()>();
        let held = Held {
            first: Some(b"half an answer".to_vec()),
            hold,
        };
        let reader = collect(held, 1024, "case reader").expect("the reader starts");
        let answer = reader.finish(Duration::from_millis(100));
        assert!(!answer.complete, "the pipe did not end within the wait");
        assert_eq!(answer.bytes, b"half an answer".to_vec());
        drop(release);
    }

    #[test]
    fn a_pipe_that_ends_within_the_wait_is_a_whole_answer() {
        let (release, hold) = channel::<()>();
        let held = Held {
            first: Some(b"the answer".to_vec()),
            hold,
        };
        let reader = collect(held, 1024, "case reader").expect("the reader starts");
        // Letting go of the sender ends the pipe at once.
        drop(release);
        let answer = reader.finish(Duration::from_secs(5));
        assert!(answer.complete, "the pipe ended within the wait");
        assert_eq!(answer.bytes, b"the answer".to_vec());
    }
}
