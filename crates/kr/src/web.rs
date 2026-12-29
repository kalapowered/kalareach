// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One way to talk to our server over HTTPS, through the proxy that the person has set. It trusts
//! what the system trusts, so a company's own certificate works, and the public ones built in, so
//! a system without a certificate store can still update.

use std::time::Duration;

/// A request that gets no bytes for this long is over: the network went away or the laptop slept.
const SILENCE: Duration = Duration::from_secs(30);

/// For a server of ours on this machine: plain HTTP, so no certificates, and no proxy of the
/// person's in between.
pub fn local() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls(rustls::RootCertStore::empty())?)
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .build()?)
}

fn tls(roots: rustls::RootCertStore) -> anyhow::Result<rustls::ClientConfig> {
    // Ring is in the program already, for iroh. Rustls would rather have aws-lc-rs, which is a
    // second crypto library of megabytes.
    #[allow(deprecated)]
    let ring = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    Ok(rustls::ClientConfig::builder_with_provider(ring)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

pub fn client() -> anyhow::Result<reqwest::Client> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // One that can't be read is left out. The others still work.
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls(roots)?)
        .user_agent(format!("kr/{}", crate::update::VERSION))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(SILENCE)
        .build()?)
}
