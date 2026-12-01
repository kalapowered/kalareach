//! The two checks of `kr doctor` that say what this host does with its machine's proxy setting:
//! `configuration-proxy`, which says what the host follows, what the machine says now and what the
//! next start does with it, and `configuration-route`, the signal the command line reads to tell a
//! closed route from an open one.

use kr_protocol::hostinfo::configuration::Loaded;
use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::hostinfo::{DoctorCheck, DoctorStatus};

use super::Started;
use crate::service::net::platform_proxy::{
    Closed, Followed, Notes, Reading, Reason, Source, follows, interpret, route_of,
};

/// The id of the check of the proxy setting the host follows.
pub const PROXY_CHECK_ID: &str = "configuration-proxy";

/// The id of the check that says whether the route to the services is closed.
pub const ROUTE_CHECK_ID: &str = "configuration-route";

/// What puts a setting that differs, or that can be followed now, in force.
const RESTART_REMEDY: &str =
    "Run `kr host stop`; the daemon uses the new setting from its next start.";

/// What to do about a setting that could not be read just now.
const READ_AGAIN_REMEDY: &str = "Run `kr doctor` again; if it fails again, name the proxy in \
     network.proxy_url or set network.platform_proxy to false.";

/// What to do about a setting the next start would refuse.
const CHANGE_REMEDY: &str = "Change the setting, or name the proxy in network.proxy_url or set \
     network.platform_proxy to false, before this host next starts.";

/// What the document is told to put right while it cannot be used.
const DOCUMENT_REMEDY: &str = "Put the configuration document right before this host next starts; the check of that \
     document says how.";

/// What a host that started over a document it could not use does once the document can be used.
const RESTART_OVER_DOCUMENT_REMEDY: &str = "Run `kr host stop`; the daemon reads the document \
     again from its next start, and the configuration-proxy check says what its proxy setting \
     does then.";

/// The clauses of a check, joined with a semicolon, and what they add to its status.
struct Said {
    detail: Option<Sentence>,
    warns: bool,
    remedy: Option<&'static str>,
}

impl Said {
    const fn new() -> Self {
        Self {
            detail: None,
            warns: false,
            remedy: None,
        }
    }

    /// Adds a clause, written by `write` onto a sentence that already holds the earlier ones.
    fn clause(&mut self, write: impl FnOnce(Sentence) -> Sentence) {
        self.detail = Some(match self.detail.take() {
            Some(earlier) => write(earlier.stated("; ")),
            None => write(Sentence::new()),
        });
    }

    /// Adds a clause that makes the check warn, with the remedy that goes with it.
    fn warning(&mut self, remedy: &'static str, write: impl FnOnce(Sentence) -> Sentence) {
        self.clause(write);
        self.warns = true;
        self.remedy = Some(remedy);
    }
}

/// What the machine's settings say beside the route: facts that change no status.
fn noted(said: &mut Said, notes: Notes, through: bool, source: Source) {
    if notes.bypass_list && through {
        said.clause(|detail| {
            detail
                .stated("the list of addresses that bypass the proxy in ")
                .stated(source.label())
                .stated(
                    " is not applied, so this host sends every request to a service through the \
                     proxy, an http one on this machine included",
                )
        });
    }
    if notes.discovery {
        said.clause(|detail| {
            detail
                .stated("automatic proxy discovery (WPAD) is on in ")
                .stated(source.label())
                .stated(
                    ", and this host does not run it, so a proxy that only discovery would name \
                     is not used",
                )
        });
    }
}

/// The clause that says a refused setting, read just now, would close the next start.
fn refused_now(said: &mut Said, closed: Closed) {
    said.warning(CHANGE_REMEDY, |detail| {
        closed.said_in(detail).stated(
            "; the next start closes every route to a service until the setting changes, \
                 and this host keeps the route above until then",
        )
    });
}

/// The clause that says the machine's setting could not be read just now.
fn unreadable_now(said: &mut Said, closed: Closed) {
    said.warning(READ_AGAIN_REMEDY, |detail| {
        detail
            .stated("this host could not read ")
            .stated(closed.from.label())
            .stated(" just now; it keeps the route above")
    });
}

/// What the machine's setting now says against what the route in force was made from, when the
/// document's proxy inputs are the same as at the start (a change of the platform alone).
fn the_platform_now(said: &mut Said, in_force: &Followed, now: &Followed) {
    let differs = |said: &mut Said, source: Source| {
        said.warning(RESTART_REMEDY, |detail| {
            detail
                .stated("what is now set in ")
                .stated(source.label())
                .stated(
                    " differs from what was set when this host started; this host keeps the \
                     route above until it starts again",
                )
        });
    };
    match (in_force, now) {
        (Followed::Through(was, _, _), Followed::Through(is, _, source)) if was != is => {
            differs(said, *source);
        }
        (Followed::Through(_, _, source), Followed::Direct(..))
        | (Followed::Direct(_, source), Followed::Through(..)) => differs(said, *source),
        (Followed::Through(..) | Followed::Direct(..), Followed::Closed(closed)) => {
            if closed.reason == Reason::Unreadable {
                unreadable_now(said, *closed);
            } else {
                refused_now(said, *closed);
            }
        }
        (Followed::Closed(was), Followed::Closed(is)) if was.reason != is.reason => {
            if is.reason == Reason::Unreadable {
                unreadable_now(said, *is);
            } else {
                differs(said, is.from);
            }
        }
        (Followed::Closed(_), Followed::Through(_, _, source) | Followed::Direct(_, source)) => {
            said.warning(RESTART_REMEDY, |detail| {
                detail
                    .stated("what is now set in ")
                    .stated(source.label())
                    .stated(" can be followed; every route to a service opens at the next start")
            });
        }
        _ => {}
    }
}

/// What the next start does with the document as it now stands, when the owner has edited the
/// proxy inputs since this host started: the platform is not blamed for the edit.
fn the_edit(said: &mut Said, next: &Followed) {
    let follow = |detail: Sentence, source: Source| {
        detail
            .stated("the configuration document now makes this host follow ")
            .stated(source.label())
    };
    match next {
        Followed::NotFollowed => {}
        Followed::Through(_, _, source) => {
            said.clause(|detail| {
                follow(detail, *source).stated(
                    ", so the next start sends its requests to a service through the proxy set \
                     there",
                )
            });
            said.remedy = Some(RESTART_REMEDY);
        }
        Followed::Direct(_, source) => {
            said.clause(|detail| {
                follow(detail, *source).stated(
                    ", which sets no proxy for https now, so the next start reaches its services \
                     directly",
                )
            });
            said.remedy = Some(RESTART_REMEDY);
        }
        Followed::Closed(closed) if closed.reason == Reason::Unreadable => {
            said.warning(READ_AGAIN_REMEDY, |detail| {
                follow(detail, closed.from).stated(
                    ", and this host could not read it just now, so it cannot say what the next \
                     start does",
                )
            });
        }
        Followed::Closed(closed) => {
            said.warning(CHANGE_REMEDY, |detail| {
                closed
                    .said_in(follow(detail, closed.from).stated(", and "))
                    .stated(
                        ", so the next start closes every route to a service until the setting \
                         or the document changes",
                    )
            });
        }
    }
}

/// What this host does with the proxy setting of its machine: the route in force, then what the
/// machine says now (`now`, a fresh reading) and what the next start does with the document as it
/// now stands.
#[must_use]
pub fn proxy_check(started: &Started, loaded: &Loaded, now: &Reading) -> DoctorCheck {
    let mut said = Said::new();
    let before = &started.declared.network;
    match &started.followed {
        Followed::Through(_, notes, source) => {
            said.clause(|detail| {
                detail
                    .stated("this host reaches its services through the proxy set in ")
                    .stated(source.label())
                    .stated(
                        ", because network.platform_proxy is true and network.proxy_url names \
                         none",
                    )
            });
            noted(&mut said, *notes, true, *source);
        }
        Followed::Direct(notes, source) => {
            said.clause(|detail| {
                detail
                    .stated("network.platform_proxy is true, and ")
                    .stated(source.label())
                    .stated(
                        " set no proxy for https when this host started, so this host reaches \
                         its services directly",
                    )
            });
            noted(&mut said, *notes, false, *source);
        }
        Followed::Closed(closed) => {
            said.warning(closed.remedy(), |detail| {
                closed
                    .said_in(
                        detail.stated(
                            "this host's route to its services was closed when it started: ",
                        ),
                    )
                    .stated(
                        "; it sends no request to a service until it starts again with a \
                         setting it can use",
                    )
            });
        }
        Followed::NotFollowed => {
            if before.platform_proxy() && before.proxy_url().is_some() {
                said.clause(|detail| {
                    detail.stated(
                        "network.proxy_url names the proxy, so network.platform_proxy has no \
                         effect",
                    )
                });
            }
        }
    }
    if let Some(document) = loaded.document.as_ref() {
        let after = &document.network;
        let same_inputs = started.unusable.is_none()
            && after.platform_proxy() == before.platform_proxy()
            && after.proxy_url() == before.proxy_url();
        if !same_inputs {
            the_edit(&mut said, &route_of(after, now));
        } else if follows(after) {
            the_platform_now(&mut said, &started.followed, &route_of(after, now));
        } else if !after.platform_proxy() && after.proxy_url().is_none() {
            // A key that is off reads nothing for the route; a proxy the machine names is a fact
            // the owner may want, and it never changes the status.
            if let Reading::Read(raw) = now
                && let Followed::Through(_, _, source) = interpret(raw)
            {
                said.clause(|detail| {
                    detail
                        .stated("a proxy is set in ")
                        .stated(source.label())
                        .stated(
                            ", and this host does not use it, because network.platform_proxy \
                             is not true",
                        )
                });
            }
        }
    }
    let detail = said.detail.unwrap_or_else(|| {
        Sentence::new().stated("this host follows no proxy setting of this machine")
    });
    DoctorCheck::new(
        PROXY_CHECK_ID,
        "This host follows the proxy setting its configuration selects",
        if said.warns {
            DoctorStatus::Warning
        } else {
            DoctorStatus::Ok
        },
        detail,
        said.remedy,
    )
}

/// Whether the route to this host's services is closed, which is the signal the command line
/// reads: a setting the host could not follow or read, or a document it could not use, when it
/// started.
#[must_use]
pub fn route_check(started: &Started, loaded: &Loaded) -> DoctorCheck {
    let title = "This host's route to the services its configuration selects";
    if started.unusable.is_some() {
        return DoctorCheck::new(
            ROUTE_CHECK_ID,
            title,
            DoctorStatus::Warning,
            Sentence::new().stated(
                "this host started over a configuration document it could not use, so its route \
                 to its services is closed until it starts again over one it can use",
            ),
            Some(if loaded.fails_closed() {
                DOCUMENT_REMEDY
            } else {
                RESTART_OVER_DOCUMENT_REMEDY
            }),
        );
    }
    match &started.route_closed {
        Some(closed) => DoctorCheck::new(
            ROUTE_CHECK_ID,
            title,
            DoctorStatus::Warning,
            closed
                .said_in(Sentence::new().stated(
                    "this host's route to its services is closed, and was closed when it \
                     started: ",
                ))
                .stated(
                    "; it sends no request to a service until it starts again with a setting it \
                     can use",
                ),
            Some(closed.remedy()),
        ),
        None => DoctorCheck::new(
            ROUTE_CHECK_ID,
            title,
            DoctorStatus::Ok,
            Sentence::new().stated("this host's route to its services is not closed"),
            None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::hostinfo::configuration::{self, ConfigurationDocument};
    use kr_protocol::scalars::Nullable;

    use super::*;
    use crate::service::net::platform_proxy::{MacOsSettings, Raw};

    fn document(key: bool, proxy: Option<&str>) -> ConfigurationDocument {
        let mut document = ConfigurationDocument::empty();
        document.revision = 1;
        document.network.platform_proxy = Nullable::some(key);
        if let Some(proxy) = proxy {
            document.network.proxy_url = Nullable::some(proxy.to_owned());
        }
        document
    }

    fn read(document: &ConfigurationDocument) -> Loaded {
        configuration::load(Some(configuration::contents(document).as_bytes()))
    }

    fn mac(settings: MacOsSettings) -> Reading {
        Reading::Read(Raw::MacOs(settings))
    }

    fn through(host: &str) -> Reading {
        mac(MacOsSettings {
            https_enable: Some(1),
            https_host: Some(host.to_owned()),
            https_port: Some(3128),
            ..MacOsSettings::default()
        })
    }

    fn direct() -> Reading {
        mac(MacOsSettings::default())
    }

    fn pac() -> Reading {
        mac(MacOsSettings {
            pac_enable: Some(1),
            ..MacOsSettings::default()
        })
    }

    fn socks() -> Reading {
        mac(MacOsSettings {
            socks_enable: Some(1),
            ..MacOsSettings::default()
        })
    }

    fn unreadable() -> Reading {
        Reading::Read(Raw::Unreadable(Source::MacOs))
    }

    /// The check of a host that started over `then`, following the platform, when the machine now
    /// says `now` and the document is unchanged.
    fn the_platform_changes(then: &Reading, now: &Reading) -> DoctorCheck {
        let document = document(true, None);
        let started = Started::of(&read(&document), then);
        proxy_check(&started, &read(&document), now)
    }

    /// KR-REQ-10.02: a change of the machine's setting alone is told against the route in force,
    /// for every pair of the route in force and what the machine now says; the route in force is
    /// never changed by the doctor, and an owner's edit is not blamed on the machine.
    #[test]
    fn a_change_of_the_platform_alone_is_told_against_the_route_in_force() {
        let differs = "differs from what was set when this host started";
        let closes = "the next start closes every route to a service until the setting changes";
        let unread = "this host could not read this Mac's network settings just now";
        let opens = "can be followed; every route to a service opens at the next start";
        let rows: [(&str, Reading, Reading, DoctorStatus, Option<&str>); 14] = [
            (
                "through, same",
                through("a"),
                through("a"),
                DoctorStatus::Ok,
                None,
            ),
            (
                "through, another",
                through("a"),
                through("b"),
                DoctorStatus::Warning,
                Some(differs),
            ),
            (
                "through to direct",
                through("a"),
                direct(),
                DoctorStatus::Warning,
                Some(differs),
            ),
            (
                "through to a script",
                through("a"),
                pac(),
                DoctorStatus::Warning,
                Some(closes),
            ),
            (
                "through, unreadable",
                through("a"),
                unreadable(),
                DoctorStatus::Warning,
                Some(unread),
            ),
            ("direct, same", direct(), direct(), DoctorStatus::Ok, None),
            (
                "direct to through",
                direct(),
                through("a"),
                DoctorStatus::Warning,
                Some(differs),
            ),
            (
                "direct to a script",
                direct(),
                pac(),
                DoctorStatus::Warning,
                Some(closes),
            ),
            (
                "direct, unreadable",
                direct(),
                unreadable(),
                DoctorStatus::Warning,
                Some(unread),
            ),
            ("closed, same", pac(), pac(), DoctorStatus::Warning, None),
            (
                "closed, another refusal",
                pac(),
                socks(),
                DoctorStatus::Warning,
                Some(differs),
            ),
            (
                "closed to direct",
                pac(),
                direct(),
                DoctorStatus::Warning,
                Some(opens),
            ),
            (
                "closed to through",
                pac(),
                through("a"),
                DoctorStatus::Warning,
                Some(opens),
            ),
            (
                "closed, unreadable",
                pac(),
                unreadable(),
                DoctorStatus::Warning,
                Some(unread),
            ),
        ];
        for (name, then, now, status, clause) in rows {
            let check = the_platform_changes(&then, &now);
            assert_eq!(check.status, status, "{name}: {check:?}");
            match clause {
                Some(clause) => assert!(check.detail().contains(clause), "{name}: {check:?}"),
                None => {
                    for clause in [differs, closes, unread, opens] {
                        assert!(!check.detail().contains(clause), "{name}: {check:?}");
                    }
                }
            }
            let in_force_closed = matches!(then, Reading::Read(Raw::MacOs(ref settings)) if settings.pac_enable == Some(1));
            assert_eq!(
                check.detail().contains("was closed when it started"),
                in_force_closed,
                "{name}: the route in force comes first and is not changed: {check:?}"
            );
        }
    }

    /// KR-REQ-10.02: an owner's edit of the proxy inputs is told as what the next start does with
    /// the document and a fresh reading, and the clauses that blame the machine are not used.
    #[test]
    fn an_edit_of_the_proxy_inputs_is_told_as_what_the_next_start_does() {
        let started = Started::of(&read(&document(true, None)), &through("a"));
        for (name, now, edited, status, clause) in [
            (
                "followed, through",
                through("b"),
                document(true, Some("http://127.0.0.1:1")),
                DoctorStatus::Ok,
                None,
            ),
            (
                "key off",
                through("b"),
                document(false, None),
                DoctorStatus::Ok,
                None,
            ),
        ] {
            let check = proxy_check(&started, &read(&edited), &now);
            assert_eq!(check.status, status, "{name}: {check:?}");
            assert!(
                clause.is_none_or(|clause: &str| check.detail().contains(clause)),
                "{name}"
            );
            assert!(!check.detail().contains("differs"), "{name}: {check:?}");
        }
        // The key is off at the start and the owner turns it on: each reading says its own start.
        let off = Started::of(&read(&document(false, None)), &Reading::NotRead);
        let on = document(true, None);
        for (name, now, status, clause) in [
            (
                "through",
                through("a"),
                DoctorStatus::Ok,
                "so the next start sends its requests to a service through the proxy set there",
            ),
            (
                "direct",
                direct(),
                DoctorStatus::Ok,
                "so the next start reaches its services directly",
            ),
            (
                "a script",
                pac(),
                DoctorStatus::Warning,
                "so the next start closes every route to a service until the setting or the document changes",
            ),
            (
                "unreadable",
                unreadable(),
                DoctorStatus::Warning,
                "so it cannot say what the next start does",
            ),
        ] {
            let check = proxy_check(&off, &read(&on), &now);
            assert_eq!(check.status, status, "{name}: {check:?}");
            assert!(
                check
                    .detail()
                    .contains("the configuration document now makes this host follow"),
                "{name}: {check:?}"
            );
            assert!(check.detail().contains(clause), "{name}: {check:?}");
            assert!(!check.detail().contains("differs"), "{name}: {check:?}");
            // The remedy of a setting that cannot be read ends with the way out that a policy
            // leaves: the switch that turns the platform's proxy reading off.
            if name == "unreadable" {
                assert!(
                    check.remedy().is_some_and(
                        |remedy| remedy.contains("or set network.platform_proxy to false")
                    ),
                    "{name}: {check:?}"
                );
            }
        }
        // A host that started over a document it could not use, and finds one it can use now,
        // is told what its next start does with the proxy setting, which a script closes.
        let broken = Started::of(
            &configuration::load(Some(b"{ not a document")),
            &Reading::NotRead,
        );
        assert!(broken.unusable.is_some());
        let check = proxy_check(&broken, &read(&on), &pac());
        assert_eq!(check.status, DoctorStatus::Warning, "{check:?}");
        assert!(
            check
                .detail()
                .contains("so the next start closes every route"),
            "{check:?}"
        );
    }

    /// KR-REQ-10.02: a key that is off follows nothing and says only what the machine names; a
    /// document proxy comes first.
    #[test]
    fn a_key_that_is_off_follows_nothing_and_a_document_proxy_comes_first() {
        let off = document(false, None);
        let started = Started::of(&read(&off), &Reading::NotRead);
        let check = proxy_check(&started, &read(&off), &through("a"));
        assert_eq!(check.status, DoctorStatus::Ok, "{check:?}");
        assert!(
            check
                .detail()
                .contains("this host does not use it, because network.platform_proxy is not true"),
            "{check:?}"
        );
        let check = proxy_check(&started, &read(&off), &unreadable());
        assert_eq!(check.status, DoctorStatus::Ok, "{check:?}");
        assert!(
            !check.detail().contains("could not read"),
            "a failing read says nothing: {check:?}"
        );

        let named = document(true, Some("http://127.0.0.1:3128"));
        let started = Started::of(&read(&named), &Reading::NotRead);
        let check = proxy_check(&started, &read(&named), &pac());
        assert_eq!(check.status, DoctorStatus::Ok, "{check:?}");
        assert!(
            check.detail().contains("network.proxy_url names the proxy"),
            "{check:?}"
        );
    }

    /// KR-REQ-10.02: the route check is a warning for a refused setting and for a document the host
    /// could not use, and says what puts each right.
    #[test]
    fn the_route_check_warns_for_each_way_a_route_is_closed() {
        let following = document(true, None);
        let open = route_check(
            &Started::of(&read(&following), &direct()),
            &read(&following),
        );
        assert_eq!(open.status, DoctorStatus::Ok, "{open:?}");
        assert_eq!(
            open.detail(),
            "this host's route to its services is not closed"
        );

        let refused = route_check(&Started::of(&read(&following), &pac()), &read(&following));
        assert_eq!(refused.status, DoctorStatus::Warning, "{refused:?}");
        assert!(refused.detail().contains("closed, and was closed when it started: a proxy auto-configuration script is set in this Mac's network settings"), "{refused:?}");
        assert!(
            refused
                .remedy()
                .is_some_and(|remedy| remedy.contains("network.proxy_url")),
            "{refused:?}"
        );

        let broken = Started::of(
            &configuration::load(Some(b"{ not a document")),
            &Reading::NotRead,
        );
        let still = route_check(&broken, &configuration::load(Some(b"{ not a document")));
        assert_eq!(still.status, DoctorStatus::Warning, "{still:?}");
        assert!(
            still
                .remedy()
                .is_some_and(|remedy| remedy.starts_with("Put the configuration document right")),
            "{still:?}"
        );
        let right = route_check(&broken, &read(&following));
        assert_eq!(right.status, DoctorStatus::Warning, "{right:?}");
        assert!(
            right
                .remedy()
                .is_some_and(|remedy| remedy.starts_with("Run `kr host stop`")),
            "{right:?}"
        );
    }

    /// KR-REQ-10.02: the network check does not promise that every route opens where the document
    /// now follows a setting the platform may refuse; it says that a route is closed; and it says
    /// that the routes open once an edit stops following the platform.
    #[test]
    fn the_network_check_does_not_promise_what_the_proxy_setting_may_close() {
        use crate::config::{Running, network_check};

        let running = Running::default();
        let broken = Started::of(
            &configuration::load(Some(b"{ not a document")),
            &Reading::NotRead,
        );
        let check = network_check(&broken, &read(&document(true, None)), running);
        assert!(
            check.detail().contains(
                "depends on the proxy setting it follows, which the configuration-proxy check says"
            ),
            "{check:?}"
        );
        assert!(
            !check
                .detail()
                .contains("and every route a proxy governs open at the next start"),
            "{check:?}"
        );
        let check = network_check(&broken, &read(&document(false, None)), running);
        assert!(
            check
                .detail()
                .contains("what it selects and every route a proxy governs open at the next start"),
            "{check:?}"
        );

        let closed = Started::of(&read(&document(true, None)), &pac());
        let check = network_check(&closed, &read(&document(true, None)), running);
        assert!(
            check.detail().contains(
                "this host's route to its services is closed (see the check of the proxy)"
            ),
            "{check:?}"
        );
        assert!(
            !check.detail().contains("now lets every route"),
            "{check:?}"
        );
        let check = network_check(&closed, &read(&document(false, None)), running);
        assert!(
            check
                .detail()
                .contains("now lets every route a proxy governs open at the next start"),
            "{check:?}"
        );
    }
}
