// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The one way to make an endpoint. Our relay and nothing else that is public: no address lookup,
//! no published addresses, no other DNS servers. Direct paths and hole punching stay on.

use crate::dns::SystemResolver;
use iroh::dns::DnsResolver;
use iroh::endpoint::{
    BindError, Connection, ConnectionError, QuicTransportConfig, VarInt, presets,
};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayConfig, RelayMap, RelayMode, RelayProtocolVersion,
    RelayUrl, SecretKey,
};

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
    let transport = QuicTransportConfig::builder()
        .stream_receive_window(VarInt::from_u32(STREAM_WINDOW))
        // Every stream goes both ways.
        .max_concurrent_uni_streams(VarInt::from_u32(0));
    // A phone only dials its own machines. A machine is dialled by anybody: see `widen`.
    let transport = if accept.is_empty() {
        transport.receive_window(VarInt::from_u32(WINDOW))
    } else {
        transport
            .receive_window(VarInt::from_u32(UNKNOWN))
            .max_concurrent_bidi_streams(VarInt::from_u32(1))
    };
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .alpns(accept.iter().map(|alpn| alpn.to_vec()).collect())
        .relay_mode(RelayMode::Custom(relays()))
        // The older handshake can be replayed by a hostile relay to push a device off another one.
        .min_relay_protocol_version(RelayProtocolVersion::V3)
        .dns_resolver(DnsResolver::custom(SystemResolver))
        .transport_config(transport.build())
        .bind()
        .await
}

/// Gives a connection of a paired phone its full room.
pub fn widen(connection: &Connection) {
    connection.set_receive_window(VarInt::from_u32(WINDOW));
    connection.set_max_concurrent_bi_streams(VarInt::from_u32(STREAMS));
}

/// Our relay, as an endpoint is told about it. The one that tests run can't say how this computer
/// looks from outside, and asking it all the same holds up every start by three seconds.
fn relays() -> RelayMap {
    let mut config = RelayConfig::from(relay());
    if test_value("KR_TEST_RELAY").is_some() {
        config.quic = None;
    }
    config.into()
}

/// Our relay.
pub fn relay() -> RelayUrl {
    test_value("KR_TEST_RELAY")
        .unwrap_or_else(|| kr_brand::RELAY.to_owned())
        .parse()
        .expect("the relay's address is built in")
}

/// Where our server's API is.
pub fn api() -> String {
    test_value("KR_TEST_API").unwrap_or_else(|| kr_brand::API.to_owned())
}

/// How to reach a machine: its key and our relay. iroh finds a direct path from there.
pub fn address(machine: EndpointId) -> EndpointAddr {
    EndpointAddr::new(machine).with_relay_url(relay())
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
