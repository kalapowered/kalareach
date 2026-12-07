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

impl Collected {
    /// What was read: once the pipe has ended, or after `wait` where it has not. A reader that is
    /// still reading is left alone, and what it reads later is not looked at. Use
    /// [`Duration::ZERO`] after the child was ended at its limit.
    #[must_use]
    pub fn finish(self, wait: Duration) -> Vec<u8> {
        let _ = self.done.recv_timeout(wait);
        std::mem::take(&mut *self.bytes.lock().unwrap_or_else(PoisonError::into_inner))
    }
}
