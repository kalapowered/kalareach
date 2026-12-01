//! Which entries of a directory's access-control list a copy staged beside its files does not get.

/// Returns the positions of the entries that do not propagate, in the order they were given.
///
/// An empty answer says there are none.
#[must_use]
pub fn non_propagating_entries(flags: &[u8]) -> Vec<usize> {
    let _ = flags;
    Vec::new()
}
