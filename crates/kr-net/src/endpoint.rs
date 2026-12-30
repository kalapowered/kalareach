// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The one way to make an endpoint. Our relays and nothing else that is public: no address lookup,
//! no published addresses, no other DNS servers. Direct paths and hole punching stay on.

use crate::dns::{Retired, SystemResolver};
use crate::relays::{map, relays};
use iroh::dns::DnsResolver;
use iroh::endpoint::{
    BindError, Builder, Connection, ConnectionError, QuicTransportConfig, VarInt, presets,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayProtocolVersion, SecretKey};
use std::time::Duration;

/// How often a quiet connection sends a packet that the other side has to answer.
pub const KEEP_ALIVE: Duration = Duration::from_secs(5);
/// A direct path on which nothing arrives for this long is given up, and the data goes by the
/// relay. A path can be found good and then carry nothing, as when a VPN comes up. iroh tries each
/// path after [`KEEP_ALIVE`] of quiet, so this has to be longer. A slow link gets longer by itself.
const PATH_SILENT: Duration = Duration::from_secs(7);
/// What one stream takes before the reader has read it. iroh's own 1.25 MB would hold terminal
/// output and files to about 5 MB/s across an ocean.
const STREAM_WINDOW: u32 = 4 * 1024 * 1024;
/// What one connection takes, all streams together.
const WINDOW: u32 = 16 * 1024 * 1024;
/// What a machine takes from a connection before it knows whose it is: enough to pair. It is
/// granted in the handshake and can't be taken back, so it starts small.
const UNKNOWN: u32 = 64 * 1024;
/// The streams that a paired phone may have open at once.
const STREAMS: u32 = 100;

/// Accepts connections for the protocols in `accept`. Phones pass none.
pub async fn endpoint(key: SecretKey, accept: &[&[u8]]) -> Result<Endpoint, BindError> {
    builder(key, accept).bind().await
}

/// An endpoint of a phone, which makes a newer one when the network changes, and what keeps it from
/// the relays from then on.
pub async fn replaceable(key: SecretKey) -> Result<(Endpoint, Retired), BindError> {
    let retired = Retired::default();
    let resolver = DnsResolver::custom(SystemResolver(retired.clone()));
    Ok((builder(key, &[]).dns_resolver(resolver).bind().await?, retired))
}

/// The same as [`endpoint`] without direct paths: it has no sockets of its own, so everything goes
/// through the relay and nothing is ever sent to the local network.
pub async fn relayed_endpoint(key: SecretKey, accept: &[&[u8]]) -> Result<Endpoint, BindError> {
    builder(key, accept).clear_ip_transports().bind().await
}

pub(crate) fn builder(key: SecretKey, accept: &[&[u8]]) -> Builder {
    let transport = QuicTransportConfig::builder()
        .keep_alive_interval(KEEP_ALIVE)
        .default_path_max_idle_timeout(PATH_SILENT)
        .stream_receive_window(VarInt::from_u32(STREAM_WINDOW))
        // Every stream goes both ways.
        .max_concurrent_uni_streams(VarInt::from_u32(0));
    // A machine is on one relay at a time, the first to begin with: see `move_relay`.
    let mut relays = relays();
    // A phone only dials its own machines. A machine is dialled by anybody: see `widen`.
    let transport = if accept.is_empty() {
        transport.receive_window(VarInt::from_u32(WINDOW))
    } else {
        relays.truncate(1);
        transport
            .receive_window(VarInt::from_u32(UNKNOWN))
            .max_concurrent_bidi_streams(VarInt::from_u32(1))
    };
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .alpns(accept.iter().map(|alpn| alpn.to_vec()).collect())
        .relay_mode(RelayMode::Custom(map(&relays)))
        // The older handshake can be replayed by a hostile relay to push a device off another one.
        .min_relay_protocol_version(RelayProtocolVersion::V3)
        .dns_resolver(DnsResolver::custom(SystemResolver::default()))
        .transport_config(transport.build())
}

/// Gives a connection of a paired phone its full room.
pub fn widen(connection: &Connection) {
    connection.set_receive_window(VarInt::from_u32(WINDOW));
    connection.set_max_concurrent_bi_streams(VarInt::from_u32(STREAMS));
}

/// Where our server's API is.
pub fn api() -> String {
    test_value("KR_TEST_API").unwrap_or_else(|| kr_brand::API.to_owned())
}

/// How to reach a machine: its key and our relays, of which it is on one. iroh finds a direct path
/// from there.
pub fn address(machine: EndpointId) -> EndpointAddr {
    relays().into_iter().fold(EndpointAddr::new(machine), EndpointAddr::with_relay_url)
}

/// The code from `kr_wire::closed` with which the other side closed the connection, if it did.
pub fn closed_with(reason: &ConnectionError) -> Option<u32> {
    match reason {
        ConnectionError::ApplicationClosed(closed) => {
            u32::try_from(closed.error_code.into_inner()).ok()
        }
        _ => None,
    }
}

/// Only a debug build, which is what tests run, can be pointed at another relay or server.
pub(crate) fn test_value(name: &str) -> Option<String> {
    #[cfg(feature = "testing")]
    if let Some(value) = crate::testing::value(name) {
        return Some(value);
    }
    if cfg!(debug_assertions) { std::env::var(name).ok().filter(|v| !v.is_empty()) } else { None }
}
