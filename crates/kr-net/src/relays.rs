// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Our relays. A computer is on the first and moves to another only while the first is out of
//! reach, so that an app that knows no other name still finds it. Phones know them all, and try
//! all of them when they connect.

use crate::endpoint::test_value;
use iroh::endpoint::Connection;
use iroh::{Endpoint, RelayConfig, RelayMap, RelayUrl, TransportAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// Long enough for a slow link.
const ANSWER: Duration = Duration::from_secs(3);
/// How long nothing at all may arrive on a connection before its relay is looked at. Each side of a
/// connection sends something every five seconds.
const DEAF: Duration = Duration::from_secs(6);

/// Our relays, the one to use first at the front.
pub fn relays() -> Vec<RelayUrl> {
    let names = test_value("KR_TEST_RELAY").unwrap_or_else(|| kr_brand::RELAYS.join(","));
    names.split(',').map(|name| name.parse().expect("the relay's address is built in")).collect()
}

/// Relays as an endpoint is told about them. The ones that tests run can't say how this computer
/// looks from outside, and asking them all the same holds up every start by three seconds.
pub(crate) fn map(urls: &[RelayUrl]) -> RelayMap {
    urls.iter().cloned().map(config).collect()
}

fn config(url: RelayUrl) -> RelayConfig {
    let mut config = RelayConfig::from(url);
    if test_value("KR_TEST_RELAY").is_some() {
        config.quic = None;
    }
    config
}

/// Puts the endpoint on another relay.
pub async fn move_relay(endpoint: &Endpoint, from: &RelayUrl, to: &RelayUrl) {
    endpoint.insert_relay(to.clone(), Arc::new(config(to.clone()))).await;
    endpoint.remove_relay(from).await;
}

/// Returns when the relay that carries the connection is gone, with where to go: nothing arrives,
/// that relay doesn't answer, and another of ours does. A device on a bad network gets no answer
/// from either, and keeps its connection. Iroh takes up to 20 seconds to notice a relay that only
/// falls silent.
pub async fn lost_relay(endpoint: &Endpoint, connection: &Connection) -> (RelayUrl, RelayUrl) {
    let arrived = || connection.stats().udp_rx.datagrams;
    let (mut last, mut heard, mut wait) = (arrived(), Instant::now(), DEAF);
    loop {
        sleep(DEAF / 3).await;
        if arrived() != last {
            (last, heard, wait) = (arrived(), Instant::now(), DEAF);
        }
        if heard.elapsed() < wait {
            continue;
        }
        let carried_by =
            connection.paths().iter().find(|path| path.is_selected()).and_then(|path| {
                match path.remote_addr() {
                    TransportAddr::Relay(url) => Some(url.clone()),
                    _ => None,
                }
            });
        let Some(relay) = carried_by else { continue };
        if let Some(next) = instead_of(endpoint, &relay).await {
            // What arrived while the relays were asked settles it.
            if arrived() == last {
                return (relay, next);
            }
        }
        // Asked again later, and each time less often: the other side may just be asleep.
        wait = heard.elapsed() * 2;
    }
}

/// Where to go from a relay that is gone: another of ours that answers, while this one doesn't.
/// When neither does, it is this device's own network that is down, and there is nowhere to go.
pub async fn instead_of(endpoint: &Endpoint, relay: &RelayUrl) -> Option<RelayUrl> {
    let all = relays();
    let at = all.iter().position(|url| url == relay)?;
    let next = all.get((at + 1) % all.len()).filter(|next| *next != relay)?;
    let (here, there) = tokio::join!(answers(endpoint, relay), answers(endpoint, next));
    (!here && there).then(|| next.clone())
}

/// Whether a relay is there: it answers over the same kind of connection that it carries.
pub async fn answers(endpoint: &Endpoint, relay: &RelayUrl) -> bool {
    let mut url = (**relay).clone();
    url.set_path("/healthz");
    // Iroh goes to a relay directly, so this does too.
    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(endpoint.tls_config().clone())
        .no_proxy()
        .timeout(ANSWER);
    let Ok(http) = http.build() else { return false };
    http.get(url).send().await.is_ok_and(|reply| reply.status().is_success())
}
