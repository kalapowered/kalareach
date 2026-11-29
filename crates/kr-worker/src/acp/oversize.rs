//! What a line over the frame bound is, read from its first bytes.
//!
//! Both agents write a request with its keys in the order `jsonrpc`, `id`, `method`, `params` and a
//! notification as `jsonrpc`, `method`, `params`, so the start of a line says what it is without
//! parsing it. Two forms are read. An approval request is a request the agent waits on, so it is
//! answered. A `session/update` is a notification that the worker can lose without harm. Every
//! other form is a line the worker cannot read, and the agent is ended.

/// The bytes before the id of an approval request.
const APPROVAL_HEAD: &[u8] = br#"{"jsonrpc":"2.0","id":"#;

/// The bytes after the id of an approval request.
const APPROVAL_TAIL: &[u8] = br#","method":"session/request_permission","#;

/// The whole start of a `session/update` notification.
const UPDATE_START: &[u8] = br#"{"jsonrpc":"2.0","method":"session/update","#;

/// The most digits an id may have.
const MAX_ID_DIGITS: usize = 15;

/// What an oversized line is.
#[derive(Debug, PartialEq, Eq)]
pub enum Oversize {
    /// An approval request the agent waits on, under this id.
    Approval(u64),
    /// A `session/update`: skipped, and the agent goes on.
    Update,
    /// Any other line, or an approval whose id fails a check: the agent is ended.
    Unreadable,
}

/// Reads the kept prefix of an oversized line. `largest_seen` is the largest request id the agent
/// has sent on this connection, or none when it has sent none.
///
/// An approval's id selects a resource only when it is at most 15 digits, has no leading zero
/// unless it is `0`, and is above every id the agent sent before. That also means it is neither
/// pending nor answered, so the worker keeps one number and no set of ids.
#[must_use]
pub fn read_oversized_prefix(prefix: &[u8], largest_seen: Option<u64>) -> Oversize {
    if prefix.starts_with(UPDATE_START) {
        return Oversize::Update;
    }
    let Some(rest) = prefix.strip_prefix(APPROVAL_HEAD) else {
        return Oversize::Unreadable;
    };
    let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
    if digits == 0 || !rest[digits..].starts_with(APPROVAL_TAIL) {
        return Oversize::Unreadable;
    }
    let text = &rest[..digits];
    if digits > MAX_ID_DIGITS || (digits > 1 && text[0] == b'0') {
        return Oversize::Unreadable;
    }
    let Some(id) = std::str::from_utf8(text)
        .ok()
        .and_then(|text| text.parse::<u64>().ok())
    else {
        return Oversize::Unreadable;
    };
    if largest_seen.is_some_and(|largest| id <= largest) {
        return Oversize::Unreadable;
    }
    Oversize::Approval(id)
}
