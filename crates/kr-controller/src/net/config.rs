//! What this host selected for its network, read from its configuration document.
//!
//! Section 17 is explicit that nothing is inherited: the relay map, the Pkarr publisher, the Pkarr
//! resolver and the DNS origin are four separate selections, and a service this configuration does
//! not name is a service this host does not use. There are no defaults here for the same reason
//! there are none in the transport: a KalaReach host that quietly fell back on somebody else's
//! relay would be routing a user's terminal through a service they never chose.
//!
//! Every selection is the `network` section of this host's configuration document
//! ([`NetworkSelection`]), which is validated with the rest of the document and reported by
//! `kr doctor` with its source. The daemon reads it once, when it starts, because that is when its
//! endpoint is built. No environment variable reaches any of it: section 26 keeps provider origins
//! and trust decisions out of reach of whatever a process happened to inherit. That includes the
//! HTTP proxy the endpoint reaches its relays and Pkarr servers through, which is this machine's own
//! choice and travels in no invitation.
//!
//! A daemon that selects nothing serves its local endpoint alone. That is a supported deployment,
//! not a degraded one: a host on the same machine as its clients needs no network at all.

use kr_protocol::hostinfo::configuration::{
    self, NETWORK_BIND_ADDRESS, NETWORK_PKARR_PUBLISHER_URL, NETWORK_PKARR_RESOLVER_URL,
    NETWORK_PLATFORM_PROXY, NETWORK_PROXY_URL, NETWORK_RELAY_TRUST_ANCHORS, NETWORK_RELAY_URLS,
    NetworkSelection,
};
use std::sync::Arc;

use kr_client::tunnel::ProxyTunnels;
use kr_transport::config::{EndpointConfig, ProxyUrl, Url};
use kr_transport::front::FrontOpener;
use kr_transport::preauth::PreAuthLimits;
use kr_transport::scheduler::SendLimits;

use super::proxy_login;
use crate::error::{ControllerError, Result};

/// Everything this daemon's endpoint is built from.
#[derive(Clone, Debug, Default)]
pub struct NetworkSettings {
    /// The selected network services.
    pub endpoint: EndpointConfig,
    /// What one connection may hand the endpoint at once.
    pub send_limits: SendLimits,
    /// What an unpaired connection may do.
    pub preauth_limits: PreAuthLimits,
    /// How long an action window lasts, when this host's windows are shorter than the five minutes
    /// the transport gives them (a longer time is taken as five minutes). A window is renewed at
    /// half its validity, so a suite that needs a connection to be renewed gives a short one. No
    /// document key reaches it.
    pub action_window_validity: Option<std::time::Duration>,
    /// The deadlines a data stream is held to, when a suite supplies its own: the header, the
    /// lookup that admits it, the wait for a frame, the stall inside one and the write of an answer.
    /// A host that is given none runs on timers. No document key reaches it.
    pub data_stream_deadlines: Option<std::sync::Arc<dyn kr_transport::deadlines::Deadlines>>,
}

impl NetworkSettings {
    /// Builds the endpoint a configuration document's network section selects.
    ///
    /// Returns `None` when the section does not put this host on the network. Every other failure
    /// is a configuration error rather than a silent fallback: an owner who named a relay that
    /// cannot be used, or a certificate file that is not there, is told so when the daemon starts
    /// instead of finding out that the host is unreachable.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] naming the key whose value could not be used.
    pub fn from_selection(
        selection: &NetworkSelection,
        proxy: Option<ProxyUrl>,
    ) -> Result<Option<Self>> {
        if !selection.joins() {
            return Ok(None);
        }
        let mut settings = Self::default();
        if let Some(bind) = selection.bind_address() {
            settings.endpoint.bind_addr = Some(
                bind.parse()
                    .map_err(|error| invalid(NETWORK_BIND_ADDRESS.key, None, &error))?,
            );
        }
        for (index, relay) in selection.relay_urls().iter().enumerate() {
            settings.endpoint.relay_urls.push(
                relay
                    .parse()
                    .map_err(|error| invalid(NETWORK_RELAY_URLS.key, Some(index), &error))?,
            );
        }
        settings.endpoint.discovery.pkarr_publisher_url = url(
            selection.pkarr_publisher_url(),
            NETWORK_PKARR_PUBLISHER_URL.key,
        )?;
        settings.endpoint.discovery.pkarr_resolver_url = url(
            selection.pkarr_resolver_url(),
            NETWORK_PKARR_RESOLVER_URL.key,
        )?;
        settings.endpoint.discovery.dns_origin = selection.dns_origin().map(str::to_owned);
        settings.endpoint.relay_only = selection.relay_only();
        settings.endpoint.discovery.local_discovery = selection.local_discovery();
        settings.endpoint.discovery.mainline_dht = selection.mainline_dht();
        settings.endpoint.relay_ca_roots = read_trust_anchors(selection.relay_trust_anchors())?;
        // A proxy that holds a login is never given to the network library: the endpoint starts a
        // loopback front, and each tunnel the front opens is opened with the login by the one
        // writer, over the same trust this host checks the proxy with.
        if proxy.as_ref().is_some_and(|proxy| proxy.login().is_some()) {
            // The proxy is the one the document names, or the one this host follows from its
            // machine's settings: the error names the key that chose it.
            let chosen_by = if super::platform_proxy::follows(selection) {
                NETWORK_PLATFORM_PROXY.key
            } else {
                NETWORK_PROXY_URL.key
            };
            let tls = proxy_login::proxy_tls(&settings.endpoint.relay_ca_roots)
                .map_err(|error| invalid(chosen_by, None, &error))?;
            if let Some(proxy) = proxy.clone() {
                settings.endpoint.login_front =
                    Some(FrontOpener(Arc::new(ProxyTunnels::new(proxy, tls))));
            }
        }
        settings.endpoint.proxy_url = proxy;
        Ok(Some(settings))
    }
}

/// The proxy a configuration document's network section names, read once so that the endpoint and
/// every other client of this host are built from the one address.
///
/// # Errors
///
/// Returns [`ControllerError::InvalidArgument`] naming `network.proxy_url` when the address is not
/// one this host can use as a proxy. The address itself is not repeated.
pub(crate) fn proxy_of(selection: &NetworkSelection) -> Result<Option<ProxyUrl>> {
    selection
        .proxy_url()
        .map(|value| {
            value
                .parse::<ProxyUrl>()
                .map_err(|error| invalid(NETWORK_PROXY_URL.key, None, &error))
        })
        .transpose()
}

/// Reads the extra trust anchors a self-hosted relay's certificate is verified against.
///
/// Each path names one DER-encoded certificate. The public anchors stay in force alongside
/// whatever this adds, so pinning a private authority adds trust rather than replacing it, and a
/// deployment whose relay presents a publicly issued certificate names none of these. A file that
/// cannot be read, or that is empty, is a configuration error rather than an anchor quietly left
/// out: a relay the owner pinned and this host then failed to trust would look like a relay that
/// is down.
pub(crate) fn read_trust_anchors(paths: &[String]) -> Result<Vec<Vec<u8>>> {
    let mut anchors = Vec::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        let der = std::fs::read(path)
            .map_err(|error| invalid(NETWORK_RELAY_TRUST_ANCHORS.key, Some(index), &error))?;
        if der.is_empty() {
            return Err(invalid(
                NETWORK_RELAY_TRUST_ANCHORS.key,
                Some(index),
                &"the file is empty",
            ));
        }
        anchors.push(der);
    }
    Ok(anchors)
}

fn url(value: Option<&str>, key: &str) -> Result<Option<Url>> {
    value
        .map(|value| value.parse().map_err(|error| invalid(key, None, &error)))
        .transpose()
}

/// The error a selection that cannot be used is reported with.
///
/// It names the key and, for a list, which entry. The value itself is the owner's own and may be
/// an address with a credential in it, so the reason is the parser's or the operating system's
/// sentence about it rather than a copy of it.
fn invalid(key: &str, index: Option<usize>, reason: &dyn std::fmt::Display) -> ControllerError {
    let what = match index {
        Some(index) => format!("{key} entry {}", index + 1),
        None => key.to_owned(),
    };
    ControllerError::InvalidArgument(format!(
        "{what} in this host's configuration document ({}) is not usable: {reason}",
        configuration::FILE_NAME
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::scalars::Nullable;

    /// The settings a document's network section builds, with the proxy it names read as the
    /// start reads it.
    fn settings_of(selection: &NetworkSelection) -> Result<Option<NetworkSettings>> {
        NetworkSettings::from_selection(selection, proxy_of(selection)?)
    }

    fn joined(selection: NetworkSelection) -> NetworkSelection {
        NetworkSelection {
            enabled: Nullable::some(true),
            ..selection
        }
    }

    #[test]
    fn a_missing_trust_anchor_is_a_configuration_error_rather_than_no_anchor() {
        let error = settings_of(&joined(NetworkSelection {
            relay_trust_anchors: Nullable::some(vec!["/nonexistent/relay-ca.der".to_owned()]),
            ..NetworkSelection::default()
        }))
        .expect_err("a refusal");
        assert!(
            error
                .to_string()
                .contains("network.relay_trust_anchors entry 1"),
            "{error}"
        );
    }

    #[test]
    fn a_section_that_does_not_join_selects_nothing_whatever_else_it_names() {
        let selection = NetworkSelection {
            relay_urls: Nullable::some(vec!["https://relay.example.com".to_owned()]),
            relay_trust_anchors: Nullable::some(vec!["/nonexistent/relay-ca.der".to_owned()]),
            ..NetworkSelection::default()
        };
        assert!(settings_of(&selection).expect("nothing is read").is_none());
    }

    /// KR-REQ-26.14: a document that validates never stops the daemon over an address's syntax.
    ///
    /// Every address the configuration schema accepts is one the endpoint's own parser accepts,
    /// and one an invitation can carry once that parser has written it. The addresses the schema
    /// refuses are here too, so a rule loosened on one side and not the other fails this.
    #[test]
    fn every_address_the_document_accepts_is_one_the_endpoint_accepts() {
        use kr_protocol::hostinfo::configuration::ConfigurationDocument;

        // 252 bytes as written in the document, and 253 once the parser adds the path's `/`.
        let longest = format!(
            "https://{}.example",
            [
                "a".repeat(60),
                "a".repeat(60),
                "a".repeat(60),
                "a".repeat(53)
            ]
            .join(".")
        );
        assert_eq!(longest.len(), 252);
        let corpus = [
            "https://relay.example.com",
            "https://relay.example.com/",
            "https://relay.example.com:8443/relay/v1",
            "http://127.0.0.1:8080/pkarr",
            "http://[::1]:8080",
            "https://[2001:db8::1]",
            "https://a1.be",
            "https://relay.example.com/a-b_c.d~e",
            longest.as_str(),
            "https://resolver.example:99999",
            "https://resolver.example:0443",
            "http://127.1",
            "http://[0:0:0:0:0:0:0:1]",
            "https://xn--zz.example",
            "https://resolver.example/a/../b",
            "https://resolver.example/%70",
            "https://Relay.example.com",
        ];
        let mut accepted = 0;
        for address in corpus {
            let mut document = ConfigurationDocument::empty();
            document.network = joined(NetworkSelection {
                relay_urls: Nullable::some(vec![address.to_owned()]),
                pkarr_publisher_url: Nullable::some(address.to_owned()),
                pkarr_resolver_url: Nullable::some(address.to_owned()),
                ..NetworkSelection::default()
            });
            if configuration::validate(&document).is_err() {
                continue;
            }
            accepted += 1;
            let settings = settings_of(&document.network)
                .unwrap_or_else(|error| {
                    panic!("{address} validated and the endpoint refused it: {error}")
                })
                .expect("this host joins");
            settings
                .endpoint
                .to_network_config()
                .unwrap_or_else(|error| panic!("{address} does not fit an invitation: {error}"));
        }
        assert_eq!(
            accepted, 9,
            "the first nine addresses are the ones the schema accepts"
        );
    }

    /// Every key of the section that selects something, with each value the endpoint is built
    /// with. The trust anchors are left out: they are files, which the next test reads.
    fn everything() -> NetworkSelection {
        joined(NetworkSelection {
            bind_address: Nullable::some("127.0.0.1:0".to_owned()),
            relay_urls: Nullable::some(vec!["https://relay.example.com".to_owned()]),
            pkarr_publisher_url: Nullable::some("https://discovery.example.com/pkarr".to_owned()),
            pkarr_resolver_url: Nullable::some("https://discovery.example.com/pkarr".to_owned()),
            dns_origin: Nullable::some("discovery.example.com".to_owned()),
            relay_only: Nullable::some(true),
            local_discovery: Nullable::some(true),
            mainline_dht: Nullable::some(true),
            proxy_url: Nullable::some("http://proxy.example.com:3128".to_owned()),
            ..NetworkSelection::default()
        })
    }

    /// KR-REQ-10.02: every selection reaches the endpoint it builds, the proxy included.
    #[test]
    fn every_selection_reaches_the_endpoint_it_builds() {
        let settings = settings_of(&everything())
            .expect("a usable selection")
            .expect("this host joins");
        let endpoint = &settings.endpoint;
        assert_eq!(
            endpoint.bind_addr,
            Some("127.0.0.1:0".parse().expect("an address"))
        );
        assert_eq!(endpoint.relay_urls.len(), 1);
        assert!(endpoint.discovery.pkarr_publisher_url.is_some());
        assert!(endpoint.discovery.pkarr_resolver_url.is_some());
        assert_eq!(
            endpoint.discovery.dns_origin.as_deref(),
            Some("discovery.example.com")
        );
        assert!(endpoint.relay_only);
        assert!(endpoint.discovery.local_discovery);
        assert!(endpoint.discovery.mainline_dht);
        assert!(endpoint.relay_ca_roots.is_empty());
        assert_eq!(
            endpoint
                .proxy_url
                .as_ref()
                .map(|proxy| proxy.as_url().as_str()),
            Some("http://proxy.example.com:3128/")
        );
    }

    /// KR-REQ-10.02: a document that names no proxy builds exactly the endpoint the same document
    /// built before the proxy was a selection. The proxy changes its own field and nothing else,
    /// and without it the endpoint has none.
    #[test]
    fn a_document_without_a_proxy_builds_the_endpoint_it_built_before() {
        let with = settings_of(&everything())
            .expect("a usable selection")
            .expect("this host joins")
            .endpoint;
        let without = settings_of(&NetworkSelection {
            proxy_url: Nullable::null(),
            ..everything()
        })
        .expect("a usable selection")
        .expect("this host joins")
        .endpoint;
        assert_eq!(without.proxy_url, None);
        assert_eq!(
            without,
            EndpointConfig {
                proxy_url: None,
                ..with
            }
        );
    }

    /// KR-REQ-10.02: a proxy that names a user or a password, a path or another scheme is refused
    /// when the daemon starts, with the key named and the value not repeated. A credential is
    /// refused with the words that say to store the login apart.
    #[test]
    fn a_proxy_with_a_credential_a_path_or_another_scheme_is_refused_by_its_key() {
        let secret = "hunter2";
        for (value, credential) in [
            (format!("http://user:{secret}@proxy.example.com:3128"), true),
            (format!("http://{secret}@proxy.example.com:3128"), true),
            (format!("http://:@{secret}.example.com:3128"), true),
            (
                format!("http://user:{secret}@proxy.example.com:99999"),
                true,
            ),
            (format!("http:///@{secret}.example.com:3128"), true),
            (format!("http://proxy.example.com:3128/{secret}"), false),
            (format!("socks5://{secret}.example.com:1080"), false),
            (format!("{secret}.example.com:3128"), false),
        ] {
            let error = settings_of(&joined(NetworkSelection {
                proxy_url: Nullable::some(value.clone()),
                ..NetworkSelection::default()
            }))
            .expect_err("a proxy the endpoint cannot use");
            let said = error.to_string();
            assert!(said.contains("network.proxy_url"), "{value}: {said}");
            assert!(!said.contains(secret), "{value}: {said}");
            assert_eq!(
                said.ends_with(
                    "a proxy is named by its address alone, with no user name or password"
                ),
                credential,
                "{value}: {said}"
            );
        }
    }

    /// KR-REQ-10.02: a trust anchor the proxy's TLS cannot be built from ends the start naming the
    /// proxy the route goes through: `network.platform_proxy` when the host follows its machine's
    /// proxy, `network.proxy_url` when the document names one.
    #[test]
    fn a_proxy_that_holds_a_login_is_named_by_the_key_that_chose_it() {
        let folder = tempfile::tempdir().expect("a folder");
        let anchor = folder.path().join("anchor.der");
        std::fs::write(&anchor, b"not a certificate").expect("an anchor file");
        let login = kr_transport::proxy::ProxyCredential::parse_line(
            &kr_crypto::secret::SecretVec::new(b"user:password".to_vec()),
        )
        .expect("a login");
        let proxy = || {
            "http://proxy.example.com:3128"
                .parse::<ProxyUrl>()
                .expect("a proxy")
                .with_login(login.clone())
        };
        for (selection, key) in [
            (
                NetworkSelection {
                    platform_proxy: Nullable::some(true),
                    ..NetworkSelection::default()
                },
                "network.platform_proxy",
            ),
            (
                NetworkSelection {
                    proxy_url: Nullable::some("http://proxy.example.com:3128".to_owned()),
                    platform_proxy: Nullable::some(true),
                    ..NetworkSelection::default()
                },
                "network.proxy_url",
            ),
        ] {
            let selection = joined(NetworkSelection {
                relay_trust_anchors: Nullable::some(vec![anchor.display().to_string()]),
                ..selection
            });
            let error = NetworkSettings::from_selection(&selection, Some(proxy()))
                .expect_err("an anchor that cannot be used");
            assert!(error.to_string().contains(key), "{key}: {error}");
        }
    }

    /// KR-REQ-26.14: a document that validates never stops the daemon over its proxy's syntax.
    ///
    /// Every proxy the configuration schema accepts is one the endpoint accepts. The ones the
    /// schema refuses are here too, so a rule loosened on one side and not the other fails this.
    #[test]
    fn every_proxy_the_document_accepts_is_one_the_endpoint_accepts() {
        use kr_protocol::hostinfo::configuration::ConfigurationDocument;

        let corpus = [
            "http://proxy.example.com:3128",
            "https://proxy.example.com",
            "http://127.0.0.1:8080",
            "http://[::1]:3128",
            "https://[2001:db8::1]:8443",
            "http://proxy.example.com:3128/",
            "http://proxy.example.com:80",
            "http://proxy.example.com:03128",
            "http://proxy.example.com:99999",
            "http://Proxy.example.com:3128",
            "http://127.1:3128",
            "http://[0:0:0:0:0:0:0:1]:3128",
            "https://xn--zz.example",
            "http://user@proxy.example.com:3128",
            "http://@proxy.example.com:3128",
            "http://:@proxy.example.com:3128",
            "http:///@proxy.example.com:3128",
            "http:///:@proxy.example.com:3128",
            "socks5://proxy.example.com:1080",
        ];
        let mut accepted = 0;
        for address in corpus {
            let mut document = ConfigurationDocument::empty();
            document.network = joined(NetworkSelection {
                proxy_url: Nullable::some(address.to_owned()),
                ..NetworkSelection::default()
            });
            if configuration::validate(&document).is_err() {
                continue;
            }
            accepted += 1;
            let settings = settings_of(&document.network)
                .unwrap_or_else(|error| {
                    panic!("{address} validated and the endpoint refused it: {error}")
                })
                .expect("this host joins");
            assert!(settings.endpoint.proxy_url.is_some(), "{address}");
        }
        assert_eq!(
            accepted, 5,
            "the first five addresses are the ones the schema accepts"
        );
    }
}
