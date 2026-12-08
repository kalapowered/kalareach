//! The program a session's `BROWSER` names: it hands one web address to the owner's phone.
//!
//! A program of a session that wants a browser, and has no screen to open one on, runs this with
//! the address as its last argument. The address goes to the session's worker as one `item.create`
//! request, which keeps it in memory for the owner's phone to read. The program then ends as a
//! browser that could not be opened does, whether the worker took the address or not, so the
//! program that asked keeps its own route and prints the address itself.
//!
//! Nothing here opens a browser, prints an address or writes one anywhere, and a refusal is silent:
//! the program that asked is told by the status alone. The worker checks that the caller is this
//! program, but any program of the session can run it with any address the host accepts, so what
//! stops a stranger's address is the words the phone shows with it and not this program.

use std::ffi::OsString;
use std::future::Future;
use std::time::Duration;

use kr_protocol::method::Method;
use kr_protocol::question::{ItemCreateParams, ItemCreateResult, ItemInput, check_link_address};
use kr_protocol::scalars::Nullable;

use crate::bind;
use crate::error::Result;

/// The longest the whole call may take, from the first look for the session to the worker's
/// answer. A program that waits on its browser must not wait on a host that has stopped answering.
pub const DEADLINE: Duration = Duration::from_secs(5);

/// Returns the address the program was asked to open: its last argument, when the host would take
/// it.
///
/// An argument that is not text, and an address the host refuses, give `None` without a call.
#[must_use]
pub fn address_asked(arguments: impl IntoIterator<Item = OsString>) -> Option<String> {
    let text = arguments.into_iter().last()?.into_string().ok()?;
    check_link_address(&text).ok()?;
    Some(text)
}

/// Runs `call` for at most `deadline`, and says whether it finished well inside it.
pub async fn bounded(deadline: Duration, call: impl Future<Output = Result<()>>) -> bool {
    matches!(tokio::time::timeout(deadline, call).await, Ok(Ok(())))
}

/// Offers `address` to the owner's phone through the session this process runs in, within
/// [`DEADLINE`], and says whether the worker took it.
pub async fn offer(address: String) -> bool {
    bounded(DEADLINE, async move {
        let build_id = crate::build_id();
        let bound = bind::discover(&build_id).await?;
        let mut client = bind::open_for_a_call(&bound, build_id).await?;
        let params = ItemCreateParams {
            session_id: bound.session_id(),
            request_id: kr_ipc::new_uuid().to_string(),
            agent_name: Nullable::null(),
            item: ItemInput::Link { address },
        };
        let _: ItemCreateResult =
            bind::mutate(&mut client, Method::ItemCreate, bound.target(), &params).await?;
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(arguments: &[&str]) -> Option<String> {
        address_asked(arguments.iter().map(OsString::from))
    }

    #[test]
    fn the_last_argument_is_the_address_when_the_host_would_take_it() {
        assert_eq!(
            asked(&["https://example.test/sign-in?code=1"]).as_deref(),
            Some("https://example.test/sign-in?code=1")
        );
        assert_eq!(
            asked(&["--new-tab", "https://example.test/x"]).as_deref(),
            Some("https://example.test/x"),
            "a flag before the address is not the address"
        );
        assert_eq!(asked(&[]), None);
    }

    #[test]
    fn an_address_the_host_would_refuse_makes_no_call() {
        let over_long = format!("https://example.test/{}", "a".repeat(2_048));
        for refused in [
            "http://example.test/",
            "file:///etc/hosts",
            "mailto:someone@example.test",
            "https://user:secret@example.test/",
            "https://example.test/a b",
            "https://example.test/\u{202e}txt.exe",
            "https://example.test/\u{e9}",
            "https://example.test/\u{1b}[2J",
            "https://",
            "",
            over_long.as_str(),
        ] {
            assert_eq!(asked(&[refused]), None, "{refused:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_argument_that_is_not_text_is_not_an_address() {
        use std::os::unix::ffi::OsStringExt as _;
        let bytes = b"https://example.test/\xff".to_vec();
        assert_eq!(address_asked([OsString::from_vec(bytes)]), None);
    }

    /// A call that never finishes is given up on at its deadline, and the case gives up on the
    /// call itself, so a program that lost its deadline fails here and does not hang.
    #[tokio::test]
    async fn a_call_that_never_answers_is_given_up_on_at_its_deadline() {
        let guard = Duration::from_secs(10);
        let finished = tokio::time::timeout(
            guard,
            bounded(
                Duration::from_millis(50),
                std::future::pending::<Result<()>>(),
            ),
        )
        .await
        .expect("the deadline ended the call before the case's own bound");
        assert!(!finished);
    }

    #[tokio::test]
    async fn a_call_that_finishes_inside_its_deadline_is_taken() {
        assert!(bounded(Duration::from_secs(10), async { Ok(()) }).await);
    }

    #[test]
    fn the_whole_call_is_given_five_seconds() {
        assert_eq!(DEADLINE, Duration::from_secs(5));
    }
}
