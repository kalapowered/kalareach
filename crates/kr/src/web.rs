// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One way to talk to our server over HTTPS. It trusts what the system trusts and goes through the
//! proxy that the person has set, so it works where their browser works.

use std::time::Duration;

/// A request that gets no bytes for this long is over: the network went away or the laptop slept.
const SILENCE: Duration = Duration::from_secs(30);

pub fn client() -> anyhow::Result<reqwest::Client> {
    // Ring is in the program already, for iroh. Rustls would rather have aws-lc-rs, which is a second
    // crypto library of megabytes. Somebody else may have installed it first, which is as good.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    Ok(reqwest::Client::builder()
        .user_agent(format!("kr/{}", crate::update::VERSION))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(SILENCE)
        .build()?)
}
