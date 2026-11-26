//! Signals to processes and process groups.
//!
//! Nothing is sent from here yet. The door's first part, the caller's own group, session and
//! parent, is reached through the `testing` feature only.

/// The caller's own numbers, for the cases that read them.
#[cfg(feature = "testing")]
pub mod testing {
    pub use crate::own_numbers::{Own, Parent};
}
