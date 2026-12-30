// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the requests of the OpenCode screen say on their way to its server: which conversation is
//! in front of the person. A conversation is readied before the first thing that the person says in
//! it.

use super::api::OURS;
use super::prepare::Prepare;
use crate::stand_in::{Head, Proxy, Target};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

const AUTHORIZATION: &str = "authorization";
/// Once its event stream is back, the screen reads every conversation that it has open, not just
/// the one in front.
const READING_BACK: Duration = Duration::from_secs(3);

/// The two ways in which a password goes in a request: as it is, and as `opencode:password` in
/// base64.
fn keys(password: &str) -> [String; 2] {
    let basic = data_encoding::BASE64_NOPAD.encode(format!("opencode:{password}").as_bytes());
    [password.to_owned(), basic]
}

/// A server of ours. The screen and the main process have a password of their own, `ours`, in
/// whose place it gets its own: each server has another.
pub fn target(address: SocketAddr, ours: &str, theirs: &str) -> Target {
    let change = keys(ours).into_iter().zip(keys(theirs)).collect();
    Target { address, change, show: [AUTHORIZATION, OURS].map(str::to_owned).into() }
}

pub struct Requests {
    pub proxy: Proxy,
    /// The `Authorization` header that goes with our password.
    authorization: String,
    pub prepare: Arc<Prepare>,
    /// The conversation on the screen.
    pub screen: Arc<watch::Sender<Option<String>>>,
    /// Set once the screen has asked for anything.
    pub seen: Arc<AtomicBool>,
    /// When the screen last opened its event stream, and whether that was the first time.
    events: Option<(Instant, bool)>,
}

impl Requests {
    pub fn new(
        proxy: Proxy,
        password: &str,
        prepare: Arc<Prepare>,
        screen: Arc<watch::Sender<Option<String>>>,
        seen: Arc<AtomicBool>,
    ) -> Requests {
        let basic = data_encoding::BASE64.encode(format!("opencode:{password}").as_bytes());
        let authorization = format!("Basic {basic}");
        Requests { proxy, authorization, prepare, screen, seen, events: None }
    }

    pub async fn run(mut self, mut heads: mpsc::UnboundedReceiver<Head>) {
        while let Some(head) = heads.recv().await {
            let Some(session) = self.readies(&head) else {
                self.proxy.answer(head.number, true);
                continue;
            };
            let (proxy, prepare) = (self.proxy.clone(), self.prepare.clone());
            tokio::spawn(async move {
                prepare.session(&session).await;
                proxy.answer(head.number, true);
            });
        }
    }

    /// Learns from a request which conversation is in front of the person. Gives the one that is
    /// about to work because of it, whether the screen or the main process asks for that.
    ///
    /// One without our password says nothing. It goes on, and the server turns it away: anybody on
    /// this computer can find the port.
    fn readies(&mut self, head: &Head) -> Option<String> {
        let header = |name| head.headers.iter().find(|(one, _)| one == name);
        if header(AUTHORIZATION).is_none_or(|(_, value)| *value != self.authorization) {
            return None;
        }
        let path = head.path.split('?').next().unwrap_or_default();
        // What the main process asks about says nothing about the screen.
        if header(OURS).is_none() {
            self.seen.store(true, Ordering::Relaxed);
            self.on_screen(&head.method, path);
        }
        let starts = head.method == "POST" && starts_work(path);
        session(path).filter(|_| starts).map(str::to_owned)
    }

    /// What a request of the screen says about the conversation in front of the person.
    fn on_screen(&mut self, method: &str, path: &str) {
        if method == "GET" && path == "/api/event" {
            self.events = Some((Instant::now(), self.events.is_none()));
        }
        let Some(session) = session(path) else { return };
        let posted = method == "POST";
        if posted && starts_work(path) {
            // Said even when it was the last one: the phone may show another since.
            self.screen.send_replace(Some(session.to_owned()));
        } else if posted || (path.ends_with("/terminal") && !self.reading_back()) {
            self.screen.send_if_modified(|now| {
                let new = now.as_deref() != Some(session);
                if new {
                    *now = Some(session.to_owned());
                }
                new
            });
        }
    }

    fn reading_back(&self) -> bool {
        self.events.is_some_and(|(at, first)| !first && at.elapsed() < READING_BACK)
    }
}

/// The conversation that a path is about.
fn session(path: &str) -> Option<&str> {
    let rest = path
        .strip_prefix("/api/session/")
        .or_else(|| path.strip_prefix("/api/experimental/session/"))?;
    let session = rest.split('/').next()?;
    let plain = session.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    (plain && session.starts_with("ses_")).then_some(session)
}

/// Whether the model is going to read the conversation because of this request.
fn starts_work(path: &str) -> bool {
    ["/prompt", "/command", "/shell", "/compact", "/synthetic", "/skill"]
        .iter()
        .any(|end| path.ends_with(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_gets_its_own_password_in_the_place_of_ours() {
        let target = target(([127, 0, 0, 1], 1).into(), "front-password", "other-password");
        let head = |password: &str| {
            let basic = data_encoding::BASE64.encode(format!("opencode:{password}").as_bytes());
            let bare = basic.trim_end_matches('=');
            format!("GET /pty?auth_token={bare} HTTP/1.1\r\nAuthorization: Basic {basic}\r\n\r\n")
        };
        let changed = target.change.iter();
        let changed =
            changed.fold(head("front-password"), |head, (from, to)| head.replace(from, to));
        assert_eq!(changed, head("other-password"));
    }

    #[test]
    fn knows_the_conversation_that_a_request_is_about() {
        assert_eq!(session("/api/session/ses_1a/prompt"), Some("ses_1a"));
        assert_eq!(session("/api/experimental/session/ses_1a/terminal"), Some("ses_1a"));
        assert_eq!(session("/api/session/ses_1a"), Some("ses_1a"));
        assert_eq!(session("/api/session"), None);
        assert_eq!(session("/api/session/active"), None);
        assert!(starts_work("/api/session/ses_1a/prompt"));
        assert!(!starts_work("/api/session/ses_1a/model"));
    }
}
