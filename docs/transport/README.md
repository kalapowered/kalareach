# Transport reference

How a KalaReach client reaches a host, what the connection guarantees, and which resources a remote
request depends on. The code is `crates/kr-transport` and `crates/kr-client`; the wire types it
carries are in `crates/kr-protocol`.

A connection is built in layers, and each layer refuses what the one below it did not establish:

```text
endpoint        one explicit selection of network services, nothing inherited
  connection    ALPN `kalareach`; iroh authenticates both transport keys
    handshake   hello, then the kr-connect/1 proof of both authorisation keys
      control   requests, responses, receipts, events, connection events
        data    terminal output, terminal input, semantic updates, attachment chunks
```

## Pinned versions

These are the exact versions this build links:

| Crate | Version |
| --- | --- |
| `iroh` | 1.4.1 |
| `iroh-base` | 1.4.1 |
| `iroh-dns` | 1.4.1 |
| `iroh-relay` | 1.4.1 |
| `iroh-mdns-address-lookup` | 0.5.0 |
| `iroh-mainline-address-lookup` | 0.5.0 |
| `boot-time` | 0.1.3 |

The relay and discovery services do not move with the client. The relay and discovery hosts run
forks of `iroh-relay` 1.2.0 and `iroh-dns-server` 1.2.0 on Hetzner, and a client that links iroh
1.4.1 meets them as one that links 1.2.0 does: the relay protocol and the Pkarr record format are
the same source in the two releases. Through builds of the deployed relay and discovery revisions, a
1.4.1 client and a 1.2.0 client exchange data, closes and resets in both directions, each gets the
same address discovery, and each finds the other's record by Pkarr and by DNS. A client that links a
later iroh release ships only after the same exchange passes against builds of the deployed
revisions. Client, relay and discovery compatibility is explicit in the signed release matrix:
deploy a backward-compatible network tier before a client that needs its new behaviour, and retain
the compatible tier for the documented installed-client window.

A host reads that matrix from the managed service (`GET /api/release-matrix`) when its daemon
starts, every six hours after that, and when `kr doctor` finds the copy it holds older than fifteen
minutes. It reads it only when `relay.origin` is the managed service, and it trusts it only when the
signature verifies under the key the build pins. The key the service publishes beside the matrix
proves nothing. The tier that serves a build is the first one, in the signed order, whose client
range holds the build's package version, and the compatible tier is first.

A build that no tier serves is refused two requests, with `UNSUPPORTED_CAPABILITY` and the paths
that still work (a direct connection, a relay of your own, a discovery server of your own): a
request for a new lease, and a pairing admission. Nothing else changes. A lease the host holds is
refilled as before, so a route that works is never cut by a new revision; a revocation always
reaches the service; a session, a worker, a grant, a direct or self-hosted route and an update are
not touched. A matrix that does not verify, one that is older than the copy held, and a service that
does not answer never refuse anything: the host keeps the copy it has, or, with none, asks nothing of
the matrix.

## Endpoint configuration

An endpoint is built from `presets::Minimal`, which sets the cryptographic provider and nothing
else. Every service is then added by name. `presets::N0`, `RelayMode::Default` and
`RelayMode::Staging` are never used, so no public default can arrive by inheritance.

`EndpointConfig` names each selection separately, and a field left unset means the service is not
used:

| Field | What it selects |
| --- | --- |
| `relay_urls` | The relay map. Empty disables relaying unless `relays_added_on_dial` is on; it does not fall back to a public map. |
| `relays_added_on_dial` | The relay map starts empty and relaying stays on, so a host's relays can be added when the device first dials that host. Only the device's own endpoint sets it; an invitation or a host bundle never does. |
| `discovery.pkarr_publisher_url` | Where this endpoint publishes its signed record. |
| `discovery.pkarr_resolver_url` | Where this endpoint resolves other endpoints over HTTPS. |
| `discovery.dns_origin` | The DNS origin this endpoint resolves from. |
| `discovery.local_discovery` | Local network discovery. Disabled unless selected. |
| `discovery.mainline_dht` | The public Mainline DHT. Disabled unless selected. |
| `discovery.publisher` | The republish rules below. |
| `direct_addresses` | Address hints for the peer this configuration describes. |
| `relay_only` | Removes the IP transports, so every packet goes through the selected relay. |
| `relay_ca_roots` | Extra trust anchors for a relay whose certificate comes from a private authority. |
| `bind_addr` | The local socket. |
| `proxy_url` | The HTTP proxy the endpoint reaches its relays and Pkarr servers through: the relay connection, the relay latency probe and captive-portal check, and the Pkarr publisher and resolver. A `ProxyUrl` is an `http` or `https` origin and never names a credential. |

### The device's one endpoint

An endpoint reaches exactly the services its configuration names. The device's one endpoint is built with none and takes them one host at a time: a host's relays and address lookups are added when the device first dials that host, and a lookup is asked only about the identity of the host that owns it. The device contacts a relay only on account of a host that it has dialled: one that the host's configuration names, which enters the relay map, or one that the host's own record names, where the device opens a client for that host.

`DeviceEndpoint` (`dialler.rs`) binds that endpoint with `relays_added_on_dial` on, an empty relay map and one address lookup, a dispatcher that holds nothing until a host is introduced. `introduce` registers a host's Pkarr resolver and DNS origin under the host's endpoint identity and, for a paired host, puts the host's relays into the map. An invited host's relays stay out of the map until the pairing completes, and a dial reaches the relay its address names without them. `forget` takes a host's lookups out, and each relay that no other host names. The dispatcher answers for an identity that a host owns and for no other, publishes nothing and sends no relay token. No rule of this endpoint refuses, closes or restarts the connection of one host on account of a request for another. The build takes the transport library from the organisation's fork, at a revision that holds three changes of its relay transport: a datagram for a relay whose queue is full is dropped and not waited for, the wait for a relay server to finish closing an idle connection has a bound, and the channel slots of dropped relay transmits are released. The released library (iroh 1.4.1) holds none of them. Its one relay actor serves every relay of an endpoint and reads a datagram to send only while no send of its own is pending, so one relay that is slow or stops reading can hold the relay traffic of the whole endpoint. The wait can be longer than the library's own time-outs (a send time-out of 15 seconds on the relay client, and a flush every 3 seconds of the datagrams that a client holds while it dials again) and longer than a connection's 30-second idle time-out, so the hold can delay a host's traffic on another relay and can also close that host's connection. With the fork's changes the stall case in `crates/kr-transport/tests/device_endpoint_stall.rs` keeps the answers of a healthy host under 2 seconds while the hosts of a stopped relay carry a stress load. It does not show a slow uplink, ordinary use or a path with a real round trip, and, since a full queue now drops datagrams, a relay that stops more than once while its hosts carry a heavy load can cost those hosts some connections.

A relay in the device's relay map can receive the net report's probes: an HTTPS request, which carries no endpoint identity; a QUIC address probe, which goes to at most five of the relays in the map; and, in a full report, the captive-portal check, a plain HTTP GET with no endpoint identity to one relay. A report runs when the map changes and about every 20 to 26 seconds. Among other causes, more than 300 seconds since the last full report makes a report a full one, which plans an HTTPS probe for every relay in the map; the library checks that when a report starts. The relay that the report prefers as home relay also keeps the device's endpoint identity registered while the endpoint is open. A relay client that is not the home relay ends, while it is connected, when the device has written no datagram to it for 60 seconds: that is its idle-close threshold, not a lifetime that a registration is promised, and the close itself waits without a bound in the released library and for at most 3 seconds in the fork's. While a client dials again, each 3-second flush of undeliverable datagrams restarts that timer and one dial can wait 10 seconds, so a client whose dials take 3 seconds or more never ends on idleness: it dials again, without a limit on the tries. A change of the relay map does not stop it, since removing a relay only starts a net report, so a forgotten host's relay can get dial attempts until the endpoint closes; the flush gives no bound on the whole recovery.

Publication rules, which are the defaults of `PublisherPolicy`:

* a changed home relay is published immediately, because the publisher watches the endpoint's
  address;
* an unchanged record is republished every five minutes;
* records carry a 30-second time to live;
* relay addresses only. Signed Pkarr records are public, so direct addresses travel through the
  protected pairing exchange and authenticated peer updates instead. `PublishedAddresses::RelayAndDirect`
  is for a deployment whose addresses are already public.

`direct_addresses` and `relay_urls` describe where the *peer* is, not where this endpoint is
reachable, because that is what a pairing invitation carries. `EndpointConfig::peer_addr` turns them
into the address that is dialled; nothing in the configuration advertises them as this endpoint's
own. Cached hints are not permanent routes either: after a failure or a network change, resolve the
pinned endpoint identity again rather than reusing an address that worked before.

The host fills an invitation's `direct_addresses` from the addresses its endpoint reports for itself
(`Endpoint::addr`), never from the sockets it bound. A socket bound to the unspecified address
answers on the machine's own addresses, so a host with no `bind_addr` hints its interface addresses
on the bound port; a host bound to one address hints that address; an address a relay observed or a
gateway mapped is added once the endpoint learns it. `0.0.0.0` and `[::]` never appear, because
they name no machine a peer could reach. The endpoint finds its interface addresses when it binds,
before the host can issue anything, so an invitation carries whatever the endpoint reports then.
When it reports none, the list is empty: for example on a relay-only host, which has no IP
transport, or on a host that listens on one address family while every usable address it has is of
the other. A device then reaches the host only through the selected relay and discovery, and only
when they are configured and reachable.

The publication filter applies to the publisher, not to the endpoint. An endpoint-wide filter would
also strip the direct addresses that local network discovery exists to advertise, so the public
record stays relay-only while a selected mDNS service publishes what a local network needs.

### Proxies, blocked upgrades and intercepted TLS

`proxy_url` is the way the endpoint reaches its relays and its Pkarr servers. With it set, the
relay client opens a `CONNECT` tunnel to each relay through the proxy, iroh's net report sends its
relay latency probe and captive-portal check through it, and the Pkarr publisher and resolver send
their requests through it. None of these goes around the proxy: when it cannot be reached, neither
can the relays or the Pkarr servers. The rest of the endpoint's traffic does not use it. Direct
paths and iroh's QUIC address discovery are UDP, the DNS lookup asks the system's name servers, and
the port mapper talks to the local gateway, each as it would without a proxy. A network that
requires a proxy usually blocks the first two, which leaves the relay's HTTPS path; a relay-only
endpoint has that path alone.

The DNS lookup is this crate's resolver, which `bind` gives iroh in place of its own. It asks the
system's name servers first, and when they fail or there are none it falls back to the same public
resolvers iroh falls back to (Cloudflare, Google and Quad9), over plain DNS, which asks again over
TCP when an answer is truncated or does not come, and over DNS over TLS. iroh's own fallback also
asks over DNS over HTTPS, and that client follows `HTTPS_PROXY` and `ALL_PROXY` whether or not a
proxy is selected; this one has no HTTP client, so no proxy variable moves a lookup. On Windows the
system's configuration includes the hosts file, which the resolver finds under `SystemRoot`. DNS
over TLS verifies against the relay's anchors: the public ones, and any `relay_ca_roots` add.

The proxy is each machine's own choice. A pairing invitation and a host bundle carry the relays and
discovery services a device dials with, never the proxy the inviting machine goes through. The host
takes the address from the document's `proxy_url` or, when the document names none and
`network.platform_proxy` is true, from this machine's own proxy settings, and the endpoint treats
the two alike. A setting the host cannot follow closes its route: the host starts no endpoint and
no service, and nothing goes around the proxy. Nothing reads it from the
environment: `bind` never calls iroh's `proxy_from_env`, and the Pkarr publisher
and resolver are this crate's own, built on iroh's public `AddressLookup` trait, because iroh's own
take the endpoint's proxy when one is selected but, given none, follow `HTTP_PROXY`,
`HTTPS_PROXY` and `ALL_PROXY`. They publish and read the same signed records, verified by iroh's
record code, and a record longer than a signed record can be is refused before it is read whole.
With no proxy selected, iroh builds the clients for its relay latency probe and captive-portal
check with no proxy, so those two requests go directly, whatever the environment names.

`ProxyUrl` refuses an address that names a user or a password, even an empty one, rather than using
the proxy with the credential dropped. A login the proxy asks for is stored apart from the address,
in the secret store, with `kr host network --proxy-login --proxy-credential-file <file>`, and the
daemon uses it from its next start.

While a login is held, iroh does not receive it. This build runs a forwarder on the loopback
address that admits only a `CONNECT` carrying the forwarder's own secret to a relay in the endpoint's
map, and opens each tunnel through the one function that writes the login. The login goes to the
proxy and to nothing else, only as a Basic `Proxy-Authorization` header. A proxy that signs in by
another method is not supported: run a local proxy that signs in for this host and name it in
`network.proxy_url`. While this host holds a login for its proxy, the captive-portal check is not
sent, and an `http` relay gets no latency probe; where no QUIC address probe answers (always so for a
host that reaches the network only through relays), this host does not choose that relay as its home
relay and does not connect to it. Use an `https` relay.

This build installs no log subscriber, so it writes no iroh log. iroh's relay client logs the
request it sends to the forwarder, which holds the forwarder's secret and never the login, at debug
level, from the module `iroh_relay::client::tls`. The login is held in the secret store and written
by two functions only, one in `kr-transport` and one in `kr-client`. A build that installs a subscriber or
a `log` logger must hold `iroh_relay::client::tls` at info or above and
`iroh::address_lookup::pkarr` at error.

A network that blocks WebSocket upgrades lets the relay's HTTPS through and answers the relay
connection's upgrade with something other than `101 Switching Protocols`, such as `403`. The relay
itself never answered, so `endpoint::connect` reports that as `TransportError::Connect`, never as
`RelayRefused`, with a message that names the relay and the status:

```
the network refused the WebSocket upgrade to the relay https://relay.example.com/ with HTTP status 403
```

It is decided as a relay's refusal is, below: it explains an attempt only through a relay on the
connection's route, an endpoint with no IP transport stops at once when no relay on its route can
be used, and one that can take a direct path lets its attempt run. A refused upgrade counts only
while the relay status still shows it, because the network can let the next attempt through.

A network that inspects TLS presents a certificate of its own for the relay. The endpoint refuses it
(`invalid peer certificate: UnknownIssuer`) unless the network's authority is among
`relay_ca_roots`, which an owner adds explicitly through `network.relay_trust_anchors` in the host
configuration document; the public anchors stay in force beside it.

### Self-hosting

A self-hosted deployment replaces each service independently. The four fields above are the whole
contract: point `relay_urls` at your relays, `pkarr_publisher_url` and `pkarr_resolver_url` at your
`iroh-dns-server`'s `/pkarr` path, and `dns_origin` at the domain you delegated to it. If those
services present certificates from a private authority, add that authority's DER certificates to
`relay_ca_roots`; the public trust anchors stay in force alongside it.

A host does not have to be given those fields by hand. A service publishes, at
`/.well-known/kalareach-service.json` on its own origin, with no credential and for `GET` and `HEAD`
only, the part of a host's configuration document that it can speak for, and `kr host network
--join --service <origin>` reads it and writes it through the document's own writer. The reply is
`{ "description": { ... }, "signature": "..." }`. The description holds `schema_version` (1) and,
under the document's own names, `network` (`relay_urls`, `pkarr_publisher_url`,
`pkarr_resolver_url` and `dns_origin`) and the sections `authority`, `mailbox` and `relay`, each
with an `origin`. Every member but `schema_version` is optional and each service is its own entry,
so an operator who runs no mailbox leaves `mailbox` out and a host then places nothing, and an
operator who runs the relay and discovery on other hosts than the rest names each of them.
A reply is at most 16 KiB. A member the host does not know is ignored and counted, and one within
two edits of a name it reads is refused as a misspelling. A host reads plain `http` addresses only
from a service on its own machine. The description is the Worker's own: `docs/deployment.md` of the
web repository says how it builds the relay map from its registry, and a file on any HTTPS server
that holds the same JSON is a service for this purpose.

The description decides where a host sends its traffic, and the choice stays in the document until
the person joins again, so a forged one would outlast the connection it was forged on. The managed
service signs it. The signature is Ed25519 over canonical KR-CBOR-1 bytes built from the origin the
description is served at and the description field by field, with a service it does not name signed
as null and a relay map it does not name as an empty list, and the one key of the map that is signed
is the context `kalareach-service-description-v1`. A host puts into those bytes the origin it asked,
so a description signed for one service is refused when it is read from another, even when one key
signed both; a service you run signs the origin its operator set as `PUBLIC_SITE_ORIGIN`, which is
the one its hosts name with `--service`. The key is the one that signs the release matrix and that every
build pins; the matrix is signed under the context `kr-release-matrix/1`, so a signature made for
one is never valid for the other, though one key makes both. Rotating the key changes both, and a
build refuses the managed service's description when it is unsigned or signed by another key. A
service you run signs with a key of its own, and a person joins it with `--key <its public key>`,
which the host verifies the description under, or with `--unsigned`, which takes the description on
the connection alone, so it is as trustworthy as that connection and the service. The key a service
publishes beside its matrix proves nothing and is never read. A replayed description that was once
genuine names servers that once were, and the next `--replace` corrects it.

A host presents its account token to the managed service only, so a self-hosted deployment's lease
service is not used by it: an operator leaves `relay` out of the description, and the host then asks
for no lease. A host reserves a pairing code at the managed rendezvous unless `kr pair invite
--origin <service>` names the operator's.

The same selection travels in a pairing invitation and a host bundle as
`kr_protocol::pairing::NetworkConfig`, so a device pairs with and dials the same configuration.
`EndpointConfig::from_network_config` validates every field before it becomes part of an endpoint.
Local discovery and the Mainline DHT are deliberately absent from that object: they are each
device's own choice, not something one device selects on another's behalf.

## When a relay turns an endpoint away

`endpoint::connect` dials a peer, and `NetworkTransport::connect` uses it. A connection that no
path could open fails as `TransportError::Connect`, except in one case: a relay on the connection's
route had turned this endpoint away. Then it fails as `TransportError::RelayRefused`, which names
the relay, the kind of refusal, what the relay said and what may still work. A managed relay turns an
endpoint away when its relay allowance is spent, and section 17 requires that to be reported as
what it is rather than as a host that did not answer.

A KalaReach relay starts the reason it gives for a refusal with a kind token, then a colon and one
space, then words for a person:

```
reason = token ": " text
token  = "allowance_spent" / "stopping"
```

| Token | What the relay means | Code |
| --- | --- | --- |
| `allowance_spent` | The allowance this endpoint's traffic is paid from is spent or in its bounded grace, so the relay opens no new session for it | `QUOTA_EXCEEDED` |
| `stopping` | The relay is stopping and admits nothing new; another relay, or this one once it is back, can | `SERVICE_CAPACITY` |
| anything else | A reason with no token this build knows: an older relay, another operator's relay, or a kind added later | `RESOURCE_UNAVAILABLE`, as for any other connection that failed |

The token is the contract and the words are not. A reason that does not start with a known token
and its separator is kept whole and shown as it is, with no kind of its own.

A refusal counts only when the relay that gave it is on the route: a relay the dialled address
names, or one the endpoint already holds for the peer, both of which iroh tries. iroh keeps a
relay's reason only for the endpoint's own home relay, and only until it dials that relay again,
so the status is followed for the whole attempt and read again whenever a decision rests on it.

A refusal counts only while the status shows it, which is the rule a refused upgrade follows too.
The status reports the latest state and can pass over the states between two readings: a relay
seen refusing and then seen being dialled again may have admitted the endpoint in between, so what
it said before is not reported as the reason. A refusal ends when iroh dials the relay again, when
the relay admits the endpoint, when the latest attempt to reach it failed for another cause, and
when it is no longer a home relay. A refusal by a home relay that is not on the route says nothing
about the connection. A route relay that is not the endpoint's home relay leaves no reason to read,
and a failure through it is reported as `TransportError::Connect`.

A refusal is reported only for an attempt that was made and did not connect: one that timed out
before any connection was established, or one that an endpoint with no IP transport ends early,
below. A request that could not be made at all, a peer that answered and refused, and an endpoint
that was closing are each their own reason and are reported as `TransportError::Connect`, whatever
a relay said at the time. The timeout alone does not prove the refusal caused it: a peer that began
the handshake and then fell silent times out the same way. What a timeout's failure reports is that
the status showed a relay on the route turning this endpoint away when the attempt ran out.

An endpoint with no IP transport, one built with `relay_only`, has nothing but relays to try, so
once the status shows every relay on its route refusing it the attempt ends at once rather than at
its 30-second deadline. An endpoint that can take a direct path lets the attempt run, because an
address hint or local discovery can still open one; if none does, it fails as the refusal when the
status still shows it. iroh dials a refusing relay again after a backoff that grows to seconds, and
an attempt that ends during one of those dials fails as a timeout. Connections already established
on a direct path are not affected by a relay's refusal at all.

What may still work is named by kind, because which of them a person can use depends on
configuration the failure does not carry:

| Alternative | Offered when |
| --- | --- |
| The peer's current direct addresses, from pairing or an authenticated update | the endpoint has a direct transport |
| Local network discovery the person selects | the endpoint has a direct transport |
| Another configured relay | always |
| A restored relay allowance | the relay said `allowance_spent` |

## The connection handshake

The first bidirectional stream carries four frames, in this order:

1. `ClientOffer`: offered protocol versions, build identity, device identity and key revision,
   capabilities, the client's receive limits, a fresh 256-bit client nonce and the extensions it
   offers.
2. `HelloReply`: either `Selected(HostSelection)` carrying a fresh host nonce and the client's nonce
   echoed, the connection identity, the selected version, the selected capabilities, the negotiated
   limits, the extensions in force, the host's endpoint, device identity and key revision, and its
   boot and clock epochs; or `Refused(ProtocolError)`. The
   host selects the highest version present in both lists, and supporting one minor says nothing
   about the minors below it ([Version negotiation](../protocol/README.md#version-negotiation)). An
   offer that shares no version with the host's list, a major mismatch being the usual case, is
   refused here with `UNSUPPORTED_SCHEMA`, before any session data.
3. `ConnectProof`: the client's signature over
   `CBOR(["kr-connect/1", offer, selection, client_endpoint_id, host_endpoint_id])`.
4. `ConnectReply`: either `Accepted` with the host's proof over the same transcript and this
   connection's first action window, or `Refused`.

A `Refused` reply, and an error answer on the unpaired pairing surface, reach the caller as
`TransportError::Refused` with the peer's own protocol error, while `TransportError::Handshake` is
this side's own conclusion, such as a reply that never came, a stream that ended or an answer to
another request, and says nothing about what the peer decided. A selection that a client refuses
because it does not answer the offer (a version, capability or limit outside the offer, or a nonce
it does not echo) or because it names an endpoint other than the one that answered reaches the
caller as `TransportError::Selection`, on the paired path and the unpaired one alike. An extension
the offer did not carry and limits below the floor stay `TransportError::Handshake`. A proof that
fails to bind or verify on the client's side reaches the caller as `TransportError::Crypto`.

The host verifies the client's proof before sending its own, so a peer that cannot prove its
authorisation key never obtains the host's signature over a transcript it chose.

What authenticates what: iroh authenticates the two *transport* keys, so the connection exists only
between two endpoint identities. These proofs authenticate the two *authorisation* keys, which are
different keys for a different purpose. A holder of one transport key cannot substitute the
authorised application identity.

The paired record is selected by the endpoint identity iroh authenticated, never by the device
identity the peer claims. Before a client signs its proof it has already applied the checks that need
no record: a selection that does not answer its offer, one that names another endpoint, an extension
it did not offer and limits below the floor. Verification of the transcript then rejects, in order: a selected version the client did not
offer, a capability the client did not offer, a negotiated limit above what the client offered to
receive, a selection that does not echo the client's nonce, a mismatched device identity, a stale
key revision, a mismatched endpoint identity, a live endpoint that is not the paired one, and
finally either signature. The host's nonce is drawn per connection and consumed once, so a replayed
transcript names a challenge that is no longer outstanding.

The paired record is read again after the proof arrives, not only before the wait. A device revoked,
or a key rotated, while the handshake was waiting is refused rather than admitted under the record
that was current when the wait began. The offer itself is read under a 16 KiB bound rather than the
control stream's, because it arrives before anything about the peer has been established.

Negotiated limits are the smaller of the two declarations, and the transcript covers them, so a
downgrade after `hello` breaks both signatures. From the moment the connection is authorised those
limits are what the control stream enforces, in both directions.

A paired endpoint's connection that sends a request where its `ConnectProof` belongs, as a device
does that asks on a fresh unpaired connection after the host paired it, is refused in a frame it
reads: the host answers the request under its own identifier with `PERMISSION_DENIED` ("this
endpoint is paired: connect as its paired device before you ask"), abandons the challenge and ends
the stream, and admits nothing. A first frame that is neither a proof nor a request is refused as a
bad proof, with the code its decoding gives. An endpoint with no paired record never meets this
refusal: it reaches the pairing surface below.

### Unpaired connections

An endpoint with no paired record is not refused. It exchanges only the first two frames above, the
offer and the host's selection, with no proofs. The client checks the selection as a paired client
does, against its offer and against the endpoint iroh authenticated. What only an invitation or a
bundle can confirm, that this is the endpoint it names and the host's device identity, it leaves to
its caller. It then reaches the bounded pre-authorisation pairing surface: `pair.redeem`,
`pair.finish` and candidate-authenticated `pair.status`, and nothing else. The surface is narrow on
purpose:

* frames are bounded at 8 KiB rather than the control stream's 1 MiB;
* a connection may make at most 16 requests, at most 4 in any 10-second window;
* the candidate is identified by its authenticated endpoint identity, so `pair.status` answers about
  the attempt that endpoint is party to and a caller cannot name another;
* no mutation is served as early data.

What the transport hands the ceremony is `kr-pairing`'s own `LivePeer`: the endpoint identity iroh
authenticated, and whether this step arrived as early data. Those are the two facts a pairing state
machine cannot see for itself, and they are what it checks the authenticated bundle and the 0-RTT
rule against. Everything else (the budgets, the phase rules, the PAKE, the transcripts and the owner
confirmation) belongs to `kr-pairing`.

Three host-wide bounds sit above the per-connection ones, because a per-connection budget resets
when a peer reconnects and a host-wide one does not: at most 64 connections may be mid-handshake or
unpaired at once, unauthorised connections are admitted at most 32 in a burst and one every 250 ms
after that, and an unauthorised connection has 60 seconds to finish its handshake. A connection
admitted unpaired has a further 60 seconds for its pairing exchange, and holds its admission slot
throughout, so it can occupy one for up to two minutes. The deadlines cover the unauthorised phase
only; an authorised session lasts as long as its peer keeps it, and gives its slot back when it is
authorised. Every request is
charged against the connection's budget, refused or not, and a connection that spends the whole
budget is answered once and then ended.

Pairing's own budgets, phase rules and proofs belong to the pairing crate, which implements the
surface's trait.

### 0-RTT

Version 1 accepts no application mutation in QUIC 0-RTT, not just no pairing mutation. Three rules
enforce it, and the order is not arbitrary, because the first one is what makes the others truthful.
The first rule is also the one place the build does not reach the guarantee absolutely, and the
residual case is named rather than glossed.

* **The host asks whether a stream carried early data.** QUIC marks a stream as early data only when
  it is accepted while the handshake is still running, so the listener accepts the first
  bidirectional stream from the 0-RTT connection and only then waits for the handshake to complete.
  Nothing is *read* before that wait, so no frame is ever acted on before the peer's endpoint
  identity is authenticated. The answer is not certain, though: if the connection's driver finishes
  the handshake before the listener's task accepts the buffered stream, early data arrives marked as
  ordinary. Closing that window needs an upstream change: iroh 1.4.1 fixes the server's TLS
  early-data size at its maximum and exposes no way to refuse it. That fixed value stays as it is
  and this build does not fork iroh to change it. The residual case is covered by the layer above:
  the only surface reachable in early data is pairing, and pairing consumes an invitation once, so a
  replayed early-data frame redeems nothing a second time. What remains is narrow and stated
  plainly: in that delayed-classification case a first, non-replayed `pair.redeem` or `pair.finish`
  can be served as though it had arrived after the handshake. Section 23 and KR-ACC-026 are
  otherwise enforced absolutely, and this is the one exception the build carries.
* **An authorised connection never carries early data.** A handshake stream that arrived as early
  data is refused with `PERMISSION_DENIED` before the proof exchange, and so is a data stream. This
  costs nothing: a KalaReach endpoint keeps no TLS session tickets, so this product's own client
  cannot offer 0-RTT to anyone.
* **The pairing surface refuses its own mutations in early data.** `pair.status` is a read and is
  served; `pair.redeem` and `pair.finish` are writes and are refused. Pairing is the one surface
  section 23 lets a 0-RTT connection reach at all, and within it everything that changes state is
  closed, for every frame the first rule classified correctly.

Authorisation could not complete in 0-RTT in any case: the proof covers the host's fresh challenge,
which the client learns only after the handshake.

## Streams

Five kinds, each with its own stream, its own frame bound and its own place in the scheduler:

| Kind | Frame bound | Class | Priority |
| --- | --- | --- | --- |
| `control` | 1 MiB | interactive | 20 |
| `terminal_input` | 64 KiB | interactive | 20 |
| `terminal_output` | 1 MiB | live | 0 |
| `semantic_updates` | 1 MiB | live | 0 |
| `attachment_chunks` | 1 MiB + 4 KiB | bulk | -20 |

Every bound covers the complete frame, its four-byte length prefix included. A frame is that prefix
followed by one KR-CBOR-1 object, and the declared length is checked against the stream kind's bound
before any buffer is allocated. The attachment bound cannot be selected on a control stream, because
the bound is a property of the kind rather than of a frame.

Each stream after the control stream begins with a bounded 1 KiB header naming its kind, the
connection it belongs to, the event stream it corresponds to where one applies, and its authorised
resource. The header is validated against the established control connection: a header naming
another connection is refused, and so is one whose resource does not fit its kind: a terminal stream
without a session and attachment, a semantic stream without a session, an attachment stream without
a transfer.

The connection's own QUIC send window is 8 MiB, which is section 9's bounded send queue per peer
enforced by the transport rather than only by the application's accounting. Inside that window the
application keeps two ceilings of its own:

* **The whole connection.** Every data-stream write is charged against a per-connection budget of
  8 MiB, lowered to whatever the peer declared it would queue. No combination of terminal, semantic
  and attachment streams can hand the connection more than that at once.
* **Bulk within it.** At most 4 attachment streams may be open, and they may hand the connection at
  most 7 MiB at once, so a transfer can never occupy the last mebibyte of that budget.

Control frames are outside this accounting entirely: a connection writes them through one control
writer that holds its lock across the write, so at most one is outstanding at a time, and a control
write is never refused by the budget. The mebibyte the bulk ceiling leaves is what it is for. What
it is not is a reservation: other data streams may use it, so "control has room" means the budget
will not refuse a control write, not that the connection is holding space for one.

A charge covers the complete frame, its length prefix and its stream header included, and it is held
for as long as the write is in progress, which is what bounds a connection whose writes are all
blocked. A message's encoded payload is shrunk to its exact length before it is charged, so the
charge covers what the blocked write actually holds rather than whatever capacity the encoder grew
to. A write the budget refuses is refused whole: nothing is charged, nothing is sent, and the caller
retries. A message is encoded under the smaller of its stream kind's frame bound and the largest
frame its class could ever be admitted with, so a frame this connection could never queue is refused
as too large before it costs a write.

What is not charged is the encoder's own working memory. An oversized message no longer costs the
buffer its encoding would fill: the canonical encoder counts the encoding's length through a
counting writer and refuses the message before writing a byte of it. What a refusal still costs is
the validated value tree and the encoder's conversion of it, which are the same allocations writing
the bytes would have made. A message inside the bound is written into a buffer of exactly its own
length, which is what the charge then covers. The rest of that working memory is allocated and
released inside one synchronous encode with nothing awaited in it, so it cannot accumulate across
blocked writes.

An empty frame is refused before the write, because a zero length is what the peer's decoder reads
as a malformed frame. A caller's mistake stays a local error rather than becoming stream damage.

Control and input are written at a higher stream priority, so the connection sends them first
whenever it has capacity. That priority is conditional, and so is the protection it gives: it
reserves no capacity inside QUIC. Bytes the connection has accepted but not yet had acknowledged
still occupy the window, and the transport has no way to observe when they drain. A sustained
transfer can therefore fill the window, and a control write then waits for the peer to acknowledge
rather than for a scheduler decision. Section 23's guarantee against flow-control exhaustion holds
at the application's admission layer, not inside the window; closing the gap needs per-stream send
accounting the transport crate does not expose.

The negotiated limits are in force as well as the stream kind's ceilings. A peer that declared it
could receive less than the kind allows is held to what it declared, in both directions: an arriving
frame whose declared length exceeds either bound is refused before its payload is allocated, and an
outgoing one is refused before anything is written.

There is a floor under that negotiation, and `hello` is where it is applied. Both sides check the
negotiated result and refuse the connection with `INVALID_ARGUMENT` naming the field, rather than
establishing one that silently cannot carry something the protocol defines:

| Negotiated field | Floor | Why that number |
| --- | --- | --- |
| `max_control_frame_len` | 16 KiB | The largest frame this layer defines on a control stream: the `hello` read bound, and after it the keepalives, action-window renewals and refusals the connection sends on its own account |
| `max_input_frame_len` | 1 KiB | One actor envelope with room left for the keystrokes it carries |
| `max_attachment_frame_len` | 1 MiB + 4 KiB | The complete chunk allowance sections 14 and 23 define |
| `max_outstanding_mutations` | 1 | Below it no mutation could ever be in flight |
| `max_send_queue_bytes` | 2 MiB + 4 KiB | One complete attachment frame beside the control reserve |

Section 9 calls these configurable resource limits, and they are: a peer that wants smaller frames
than the protocol defaults gets them, and is held to what it declared. Each floor is a conservative
minimum for what the connection itself must carry, not a mathematically minimal bound. A declaration above a floor is always accepted and then
clamped to this build's own codec maxima, which is how a later version raises a bound without
breaking this one. Below the send-queue floor a connection could still carry smaller frames; what it
could never carry is the full chunk size a transfer needs, which is why the floor is there.

A host's or client's own send budget is checked when it starts: it needs at least one bulk stream, a
send queue of at least the `max_send_queue_bytes` floor, and a bulk share that holds one complete
attachment frame and leaves the control reserve intact, so a budget that could never carry a
transfer is refused at registration rather than at the first attachment. The floors on the three
frame lengths and on outstanding mutations apply to the negotiated result only.

### Taking streams from a device

A registered host takes the streams a device opens without code of its own. Once a connection is
authorised, the listener starts one task that takes each new stream from the connection and gives it
to a task of its own, which reads the stream's header. A device that sends half a header therefore
holds one place until the header deadline passes, and the stream behind it is taken meanwhile. A
connection has four places for streams that are waiting for their headers
(`streams::MAX_PENDING_HEADERS`). The task waits for a free place before it takes another stream, and
the stream waits in QUIC until it does.

A stream passes these steps in order, and one that fails any of them is reset with nothing counted
against the connection: no bulk slot, no registry entry.

1. The stream did not carry QUIC early data. A data stream exists only on an authorised connection,
   and authorisation cannot complete in 0-RTT.
2. The whole header arrives within the header deadline.
3. The header names this connection, and its resource fits its kind.
4. The kind is one the host accepts. `ListenerConfig::accepted_kinds` lists them and is empty by
   default. A host that names none takes none, and a device cannot open a data stream on its
   connections at all (see "Stream limits").
5. A bulk stream finds a free slot among the connection's bulk streams.

A stream that passes goes to the host through `AuthorisedSession::data_streams` (`DataStreams`), a
queue of four (`listener::DATA_STREAM_QUEUE_DEPTH`). A full queue and a receiver that was dropped
each reset the stream, and dropping `DataStreams` resets every stream still queued and ends the
accept task's work for the host: the headers it was reading are dropped and their streams reset,
and a stream that arrives afterwards is reset as it is accepted. The queue is one structure under
one lock, so a stream is either queued before the receiver goes, and is reset with the rest, or is
refused after and reset by the task that tried to queue it; none is left in a queue nobody reads.
`DataStreams::recv` resets and skips a stream that was revoked while it waited, because its
connection lost its control stream. That is the only check it makes: a connection that has closed
but whose cleanup has not yet run has revoked nothing, and a stream it returns can be revoked
afterwards, so a host asks `is_revoked()` again where it relies on a stream. A host that never
calls `recv` leaves its device at the control stream (see "Stream limits"), and the first call
raises the limit, so a host calls it only after its own check of the device: the listener cannot
know when that is, and a read task that starts with `serve` gives the device the credit for nine
streams while the check runs. A host that reads once and stops holds at most four streams in the
queue for a device that opens them, each with a registry entry and its flow-control credit, until
the connection ends, and resets the rest. An attachment stream also holds one of the connection's
bulk slots, which the queue's places share with every other attachment stream and do not add to.
A stream of any other kind holds no bulk slot, so a host that accepts one can hold more streams
than the queue's four: as many as the stream limit allows beside the control stream, 9 with the
defaults, of which at most four are attachment streams. What a header names beyond this, the
environment, the transfer and the right to use it, is the host's to decide when it receives the
stream. A lookup it makes for that runs under the admission deadline, which the session carries as
`AuthorisedSession::deadlines`.

`StreamRegistry::accept_pending` and `PendingStream::open` are the two steps the listener's task is
made of, for a caller that takes streams itself: each stream is opened on a task of its own, so that
one with half a header does not hold the next.

A stream the host hands on is scheduled as its kind is: an attachment stream's frames and answers go
out at the bulk priority, behind control and receipts, on the host's side as on the device's.

`DataStream::split` gives the half that reads and the half that writes to different tasks, so one
can wait for the next frame while the other writes the answer to the last. The halves share the
stream's revocation handle, and the stream stays registered and keeps its bulk slot until both are
dropped. `write_message_while` writes a frame on either as `FrameWriter::write_message_while` does:
the write is held to the caller's check at every attempt to hand bytes to the stream, to the queue
budget, to the write deadline and to revocation. The stream's revoked state is asked at each
attempt, in the same poll: before the caller's check, and again inside the attempt once the check
holds what it holds. No attempt starts after the stream is seen revoked, even when the stream is
writable at that moment. An attempt that is already handing bytes over when another thread revokes
the stream is not stopped, and no later one is made. `write_message` and `write_payload` do not ask
at each attempt: they race the revocation, and a write that wins the race can still go after it. A
revocation, a deadline or a refused reservation ends the write with an error, never with
`Ok(false)`, which means only that the caller's own check refused. A host sends every answer on a
data stream through `write_message_while`, so that a revocation stops it.
A refusal leaves the stream reset and revokes it, so the half that reads stops too. A read or a
write that is dropped before it ends, because a caller raced it in a `select!`, leaves part of a
frame consumed or sent and revokes the stream for the same reason: end a stream by revoking its
handle, not by cancelling a read.
A host that takes a data stream builds a `ReceivedFrame` for each frame it reads with
`ReceivedFrame::read`, using the connection's clock, so that a frame from either stream goes through
the same door.

### Deadlines on a data stream

Each wait on a device has an end:

| Deadline | What it bounds | Default |
| --- | --- | --- |
| `header` | Reading a stream's header | 5 s |
| `admission` | The host's lookup that admits a stream, once it has the header | 10 s |
| `idle` | The wait for the next frame to begin | 60 s |
| `stall` | Each piece of a frame, once it has begun | 30 s |
| `write` | The write of one frame to a device that has to read it, as a whole | 30 s |

`ListenerConfig::deadlines` supplies them. A deadline is a future that resolves when it has passed,
and `deadlines::Deadlines` is where those futures come from. `TimerDeadlines` makes them from timers.
`ManualDeadlines`, compiled only with the `testing` feature, makes futures that resolve when a test
fires their kind, so a case about a deadline waits on what the host is doing and never on a clock.

The stall deadline is a bound on progress. The codec reads a frame as the connection delivers it
and starts a fresh stall deadline for each piece, so a frame of any size is never cut for taking
long on a slow link, and a device that stops sending part way through one is. The idle deadline
covers only the wait before the first byte of a frame.

The write deadline is the exception: it starts with the write and is not restarted by progress, so
it suits an answer of a few hundred bytes, and a frame of a megabyte takes the whole of it.

A deadline that passes ends the operation with `TransportError::Deadline` and revokes the stream,
and an idle or stall deadline also stops its receiving side. Revocation resets each half when it is
dropped, so the host ends a stream it cut by dropping it, and the device sees a reset, never a clean
end. A registry made
without deadlines, which is how a client opens its streams, waits for its peer as long as the peer
takes. That includes the open itself: `StreamRegistry::open` waits for the host's stream credit
while it holds the bulk slot, then writes the header, and neither step has a deadline, so a client
puts its own bounds on them: one around the open and the header write, and one around a frame's
write and the wait for the host's answer to it. `StreamRegistry::revoked()` resolves once the
control stream has ended, or at once when it already has: the moment every stream of the connection
is revoked. A client that holds no stream yet waits on it to learn that the connection is gone; it
registers for the wake before it reads the state, so a revocation between the two is not missed.

### Stream limits

A connection lets its peer open no unidirectional stream, since the product uses none. The library's
default is a hundred streams of each kind, and up to 64 connections that are not yet authorised
could otherwise hold them, so bidirectional streams are limited in two steps.

A listening endpoint starts every connection with room for one bidirectional stream: the one the
handshake runs on, which is the control stream once the connection is authorised. A peer that opens
a second one waits for credit the host does not give. The limit is raised the first time the host
calls `DataStreams::recv`, and not when the listener authorises the connection, and only for a host
that takes data streams
(`ListenerConfig::accepted_kinds` names a kind). The raise uses the library's
`Connection::set_max_concurrent_bi_streams`, to the control stream, the bulk streams the host
allows, the places for streams that are waiting for their headers and one more: 10 with the default
of four bulk streams. The library grants the difference at once, and a stream the peer was waiting
to open is opened when the credit arrives. A host that raises `SendLimits::max_bulk_streams` raises
the bound with it. Until the first `recv` the accept task waits in the connection's accept for a
stream the device has no credit to open, so it queues nothing and holds nothing. When that first
read comes, relative to the host's own check of the device, is the host's to arrange, and a host
that wants the check first calls `recv` only after it. When the host drops its receiver the limit
goes back to one: the credit the library has already allocated to the device stays with it, and any
of it not yet sent is still sent, and the streams that end after that give it no more. A host that
names no kind, or never reads, never raises the limit, so its devices can open no stream but the
control stream.

An endpoint that only dials (`bind_dialer`) starts at none, because a host opens no stream to a
client. `StreamRegistry::accept_pending` on a client's connection therefore waits until the
connection ends and then returns an error. A caller that accepts connections itself, with `bind_listener` and
`handshake::accept`, has one stream per connection until it raises the limit with the same
library call.

A connection takes no QUIC datagram from either side (`datagram_receive_buffer_size(None)`): the
product reads none, the library would keep the unread ones of every connection up to a stream's
receive window, and an endpoint that takes none does not tell its peer that it does, so a datagram
a peer sends anyway ends the connection.

What an authorised connection holds in memory is at most, with the defaults and counting wire
bytes (a decoded frame can take more):

- as many streams' receive windows as the raised limit, 10, each up to the library's per-stream
  receive window of 1.25 MB: 12.5 MB;
- one decoded frame of 1 MiB + 4 KiB for each stream whose frame is being read: the control stream
  and the streams a host holds, which are at most the stream limit beside it, 9 with the defaults
  (at most four of them attachment streams);
- the control queue, up to `listener::CONTROL_QUEUE_DEPTH` (64) decoded control frames of up to
  1 MiB + 4 KiB each, about 64 MiB when a host falls behind;
- the send queue of up to 8 MiB (`MAX_SEND_QUEUE_BYTES`);
- four header reads of at most 1 KiB each, and the connection's tasks: the accept task, the
  control reader, the keepalive and the connection's own.

No limit here spans the connections of one device: the transport does not bound how many a device
holds, and a host that does must do so. A connection that is not authorised holds the receive
window of one stream and the handshake's own buffers. The connection-wide receive window is not
limited. If one is ever set, it has to stay above the stream bound, or a stalled data stream could
take the credit the control stream needs.

### Revocation

Closing or failing the control stream revokes every data stream it authorised and stops remote lease
renewal. Revocation reaches an operation that is already waiting: a read or write on a revoked
stream returns at once rather than waiting for a peer that will never send, and the stream is reset
rather than finished, so the peer sees that it was taken away instead of a clean end it might read
as completion. A stream that was handed over and is held in a task of its own is revoked in the same
way: its owner sees the revocation on a read or write that starts after it, and the stream is
reset when the owner drops it. A read that is already waiting when the stream is revoked can still
return a frame that finished arriving at that moment, and a plain `write_message` or
`write_payload` that is ready can still write, so a host that relies on a stream's authority asks
`is_revoked()` itself after each read returns and again where it acts, and sends its answers
through `write_message_while`. The connection's action windows are retired at the same moment, so none of them can
first-admit a request through a connection that no longer exists.

The loss is acted on where it is declared. When the control stream's reader ends or a write to the
control stream fails, the streams are revoked on the task that saw it, so a host that learns of the
loss from a failed write finds its streams already revoked when the write returns. The host's
`control_stream_lost` hook does not run there: it runs once from the connection's cleanup, after the
host's handler has been dropped, so a host that registers the connection while it serves is never
asked to withdraw it before it has.

The cleanup runs on every way a connection can end, including a failed keepalive write, a panic in
the host's handler and a cancelled task, because it is a guard the connection owns rather than a
step at the end of a function. It fences window issuance first, then stops the keepalive, closes the
connection, revokes the streams and retires the windows, so a renewal that was in flight retires
itself rather than outliving the connection. Nothing kills a healthy worker to force any of this
through.

## Keepalive and reconnect

* Keepalive: 10 seconds while active, at the QUIC layer and as a `ControlEvent::Keepalive` on the
  control stream. A session host also sends it on a connection a process bridge made, which carries
  the same frames over a local socket.
* Inactivity: 30 seconds without traffic declares the transport unavailable. A mobile suspension
  that trips it is a normal disconnect.
* Datagrams: every KalaReach peer connection sends one UDP datagram per send and never a segmented
  batch (UDP segmentation offload is off). Some kernels refuse a segmented send on some devices
  and routes, for example Linux before 6.11 on a device without transmit checksum offload, Linux
  on an IPsec policy route, and some older Windows versions, which report segmentation support and
  then refuse a segmented send. A connection that was open when that first happened would go on
  sending batches, and whenever it had more than one datagram to send at a time its stream data
  could then stall for tens of seconds or for good, while single datagrams could still keep it
  inside the inactivity threshold. Offload stays on in one other place: the address-discovery
  probes that iroh itself makes to up to five relays on an endpoint with an IP transport. They use
  a configuration iroh builds from the QUIC library's defaults, which this crate cannot
  configure. They carry little traffic, and a stall in one would hurt address discovery and the
  choice of home relay, not a peer connection's streams. Against iroh's default the setting has
  two costs. On Linux, Android and Windows a bulk transfer makes up to ten times as many send
  calls, since iroh would send up to ten datagrams in one. On a relayed path each datagram
  travels as its own relay frame, so iroh's 256-item queue of sends to a relay holds 256
  datagrams, where batches would let it hold up to 2,560. On macOS and iOS iroh sends one
  datagram per send in any case, so the setting costs nothing there.
* Reconnect: jittered exponential backoff from 250 ms to 30 seconds. With the default bounds,
  each wait after the first of a run is drawn between 250 ms and a ceiling that doubles up to 30
  seconds. The first wait of a device's own reconnect loop is drawn between 250 ms and one second,
  so a fleet of devices that lost the same relay does not return in step, not even at its first
  retry. The first wait of every other user of the schedule is exactly its own minimum (250 ms
  with the default bounds, 100 ms for the request retry, 1 s for the organisation lease, 60 s for
  the organisation refresh and for backup production), so a fleet of those users does not return
  in step after its first retry. A draw that fails waits the longest wait of its step: at a
  spread first wait the bound of that wait (one second), at every other wait the ceiling. The
  ladder resets after a connection that lasted at least the inactivity threshold, and the first
  wait is spread again then; a connection that died immediately does not reset it.

A reconnect creates a new connection identity and a new input stream. Raw input is never replayed:
an input sequence belongs to one connection, acknowledgement positions are retained only for that
connection, and the reconnect loop times the delay between attempts and carries no input. What the
old stream left unacknowledged is dropped, not resent.

The client restores state through cursors and receipts. `Restoration` enforces the order, and
refuses a step taken out of it: subscribe from the cursor *first*, then install the snapshot the
subscription returned, then apply the queued updates. The steps are the consumer's to take: the
session tracks positions and delivers events, and the consumer calls `Session::applied` and
`Session::installed_snapshot` as it folds them into its state. A `RESYNC_REQUIRED` answer is
returned as `ClientError::ResyncRequired`; what to do about the stream it names is the
consumer's call, because only the consumer knows which stream it asked about.

Receiving an event is not applying it. The session records what arrived; a consumer records what it
folded into its state, and only that moves the position a reconnect subscribes from. An event that
was delivered and never applied arrives again rather than being skipped. A gap in the sequence
leaves the stream owing a snapshot: nothing it delivers establishes a position until one is
installed.

Receipts are carried across, and so are the actions that were sent without any receipt arriving,
which is the one case a receipt tracker cannot name. Each of those carries the intent it was
submitted for (the method and the exact subject), so a person can be told which operation is
uncertain rather than which identifier is. A client reports both as unresolved and asks the host
what became of them; it never redispatches an action whose receipt is incomplete. It stops
submitting once 1,024 actions are unresolved, because an unresolved action is never forgotten and a
client that cannot reach its host would otherwise accumulate uncertainty without bound.

## Actor envelopes

Ordinary live requests are authenticated by the connection plus the host-constructed verified actor
envelope, not by a per-request device signature. The envelope is built once from facts the
connection established, and a caller supplies none of them:

| Field | Where it comes from |
| --- | --- |
| `actor_id` | The principal the host assigns. |
| `ingress` | `paired_device` for a network connection, `local_ipc` for an authenticated OS caller. |
| `device_id` | The paired record the authenticated endpoint identity selected. |
| `grant_id`, `grant_revision` | The grant the request was checked against, when one applies. |
| `controller_generation` | The generation that admitted the connection. |
| `connection_id` | The connection the request arrived on. |

A request names the grant it claims; it cannot name its own device, its ingress or the generation
that admitted it. A local caller carries no device identity: local IPC uses its authenticated OS
caller and a host-stamped freshness context rather than pretending to be a paired device.

Admission resolves the method against the registry first (an unlisted method, an unsupported version
or a forbidden ingress is denied whatever rights the caller holds) and then applies the 0-RTT rule.

## Action windows

A window is a freshness resource, not a permission. The host issues one per authorised connection,
bound to that connection and to the host's boot identity, and renews it on the live connection
without being asked: a renewal arrives as `ControlEvent::ActionWindowRenewed` at half the window's
validity or a little sooner. A connection that admits no mutation is sent no renewal, only the
window its hello carries: the control daemon's connections to a session for attention,
descriptions and checks carry one kind of request each, and no window would be presented on them.

The window a client receives carries a *duration*, not an absolute deadline. The client schedules
its renewal from that duration; the authoritative deadline lives on the host's suspend-aware
continuous clock. The host derives an accepted deadline as the earliest of window expiry, receipt
time plus the requested time to live (capped at five minutes) and any applicable authority or
subject deadline.

A window from another connection, or from before a restart, cannot first-admit anything. Replacing a
window changes the payload digest, so it is never an automatic retry.

### The continuous clock

Every deadline in the transport is measured on a suspend-aware continuous clock. The standard
library offers no clock that is one everywhere: `Instant` is whatever its platform's monotonic
source is, and on Linux that excludes suspended time, so a five-second lease would outlive a
suspension of any length; `SystemTime` keeps running across a suspension but can be stepped in
either direction, so it can be stopped by anything that can step it.

The default implementation therefore reads the operating system's own continuous clock
(`CLOCK_BOOTTIME` on Linux, Android and OpenBSD, and `mach_continuous_time` on Apple platforms),
which is monotonic *and* includes suspended time. No arithmetic of ours stands between the kernel's
answer and a deadline. On platforms the crate does not name it falls back to `Instant`, and whether
that includes suspended time is the platform's answer rather than this crate's; a host there
supplies a qualified platform time adapter through the `ContinuousClock` trait, and until it does,
expiry rests on a clock this build has not qualified.

## The remote dispatch lease

Remote dispatch additionally requires a live worker-held authority lease from the current controller
generation and revision:

* validity is at most five seconds on the continuous clock, and every dispatch checks the deadline
  at the moment it runs rather than trusting a timer that fired earlier;
* renewal happens only after the worker has acknowledged the relevant authority revision;
* losing the generation binding stops renewal, and a replacement generation cannot renew a lease it
  did not issue;
* advancing the authority revision invalidates every outstanding lease at once, because a lease
  carries the revision it was issued at.

The lease is a bounded stop on stale remote work. It is not the revocation barrier: a revocation
reports `pending` per worker until each affected worker has acknowledged the revision or has been
confirmed ended. Cutting a network path or waiting for a lease timer is not completion, because a
paused worker could already be inside a dispatch transition.

The barrier itself belongs to the host, because only the host can ask a worker what its fence did.
`docs/host/README.md` describes what the acknowledgement carries, how it is retained so a lost
answer does not lose it, and why membership comes from the registry's durable rows rather than from
whichever workers a daemon has reached. Nothing in either half ends a process to make a revocation
complete.

The daemon takes the lease when forwarding a paired device's mutation, not when the request arrived.
The deadline the daemon sets on the worker is bounded by the remaining time on the lease. The daemon
includes the lease (identity, controller generation, authority revision, end time) when sending the
mutation to the worker. The worker holds the lease for at most five seconds. It will check the lease
during the serial path just before writing the dispatch marker. It will refuse to run an action if
its lease is not for a generation that it is accepting actions for, or if its lease is not for a
revision that it has acknowledged for that generation and installed, or if its lease has ended. A
stop of owned execution (`session.close`) and a local caller's action need no lease. A worker
of the release before reads the lease too, so the daemon sends it as it does to a worker of its own
release.

## Performance targets

Section 27 sets two targets for the transport. Both are measured over a real connection on
loopback, which is the floor rather than a claim about any network: what they show is that the
application's own scheduling and handshake are not where the delay comes from.

| Requirement | What is measured | Target |
| --- | --- | --- |
| KR-PERF-005 | What application scheduling adds above the measured path round trip while a transfer runs | under 25 ms p95 |
| KR-PERF-006 | The transport's share of a reconnect: connecting, the handshake, opening one stream and carrying a screen-sized frame | under two seconds |

KR-PERF-006 measures the transport's share and nothing beyond it. A frame the size of a 120x40
screen arriving is not a screen rendered from it: installing a snapshot belongs to the terminal and
the client that own its format, and their share of the two seconds is measured where they are.

`crates/kr-transport/tests/perf.rs` is the harness. Run it optimised and serially, because the two
measurements would otherwise time each other:

```bash
cargo test --release -p kr-transport --test perf -- --nocapture --test-threads=1
```

### The conditions a figure is taken under

Section 27 measures against a reference host: at least four processors and 8 GiB of memory, with
the operating system and architecture recorded beside the figure, and the host idle apart from the
measurement. The harness prints every one of those beside every figure. Two rules decide which of
them can suppress an assertion.

A condition counts against the host only when the host can be shown not to meet it. Fewer than
four processors is a shortfall. A memory figure below 8 GiB is a shortfall. A platform that does
not report its memory leaves that condition *unverified*, which the run prints and which is not a
shortfall, because a gap in the harness is not a property of the host. So a run that asserts its
target is a run with no measured shortfall rather than a certified reference-host measurement, and
it says so in those words.

And no condition rests on something the application under test could have caused, or a regression
in that application could switch off the check that would catch it. Section 27's idle host is the
hard one, because no interface reports whether the machine underneath a shared virtual one is
quiet. What the harness reads is the share of the processor time the hypervisor took away from the
whole guest, which is a host fact the measured application cannot produce. It is read once for the
idle phase and once for the loaded phase, because one average over both describes neither, and the
worse of the two decides: above one part in a hundred it is a shortfall. The share is a ratio of
the same counters, so it depends on neither the kernel's tick rate nor how many processors the
reading covers. Linux accounts for stolen time; where a platform does not, the condition is
unverified.

That one part in a hundred is this reference's own exclusion rule, not a figure section 27 states:
section 27 gives the reference host's processors and memory and says the host is idle, and
quantifies nothing about how idle. A zero reading is worth less than it looks, too. It means the
hypervisor reported no loss, which is not the same as an idle host: an environment that keeps no
such accounting reads zero, and throttling and a neighbour inside the same guest cost time without
being stolen.

Beside it the harness records how late a thread of its own was woken while the measurement ran, and
the load average where the platform reports one. Both are evidence for reading a run afterwards and
neither suppresses anything: lateness cannot tell a busy neighbour from a slow processor, and a
one-minute average carries the build that just finished.

KR-PERF-005 is asserted where the host meets every condition it can be shown against, and recorded
with the shortfall named where it does not. The reason lies in how the figure is built: it is a
difference between two percentiles taken on the same host, so noise enters it twice and does not
cancel. On a host the hypervisor kept taking the processor from, the figure alone cannot separate
what the application added from what the host took. It does not follow that contention caused the
whole difference, and nothing here claims it did: what a shortfall withdraws is the assertion, not
the figure. Where a run cannot assert the target it prints its figure, names what was missing and
asserts nothing about the number; the evidence for the target is then the reference-host run in the
release acceptance record.

KR-PERF-006 is asserted on every run, unoptimised builds included. It has held on every host this
has run on by three orders of magnitude, which is why it is asserted unconditionally: that is a
choice about where the line sits rather than a claim that no host could ever miss it.

What both runs assert whatever the host: that the transfer was moving while KR-PERF-005 took its
loaded measurement, and that the frame arrived whole. Without those a harness could pass by
measuring an idle connection twice.

### The property behind the figure

`crates/kr-transport/tests/priority.rs` holds what KR-PERF-005 is about, with nothing timed in it,
so it is asserted on every run: optimised or not, shared runner or reference host. The one deadline
in that file turns a peer that has stopped answering into a named failure instead of a job that runs
until CI kills it, and it decides nothing about the property. What KR-PERF-005 is about is three
things:

**Admission.** At the connection's own default limits, a transfer holding every byte its ceiling
allows still leaves the control reserve: one more transfer frame is refused, and a keystroke the
size of the whole reserve is admitted. The check is exact arithmetic rather than a timing.

**The priority the connection is using.** The connection's own control stream, the one the
handshake opens and the receipts section 23 names travel on, is read back on both sides of it. So
is one stream of every kind the registry opens, again on both sides, because the opening side and
the accepting side install it separately, and the handshake installs its own. A stream whose
priority never reached the connection answers the connection's default of zero and fails there, so
this observes the scheduler's decision arriving rather than the scheduler making it.

**Progress.** Over a real connection, with a transfer that never ends running through it, every
keystroke is answered and each echo carries what was sent; the transfer is still writing when the
keystrokes are done; and a further chunk of it reaches the far end after the keystrokes began,
which is waited for rather than assumed. That is progress on both sides rather than an ordering
between them: on loopback the receiver keeps up, so the standing backlog a keystroke could overtake
is small. The transfer is drained rather than left unread, because a receiver that stops reading
fills the connection's flow-control window, which no stream priority reaches past, and that is the
case named at the end of the streams section rather than this one.

## Local frame writer backpressure

The typed-frame writer over a local connection (`crates/kr-ipc/src/framed.rs`) waits for the peer to
make room between attempts. An attempt never blocks: it writes what the transport takes now and
reports what it could not, and the waiting happens separately, so the decision to send and the
sending are one step that never waits.

The wait differs by transport. On the Unix family the writer parks on the socket's own writability
and wakes when the peer reads. A Windows named pipe has no writability of its own the writer can hold
while the reader holds the other half, so the wait is a bounded poll: it sleeps a millisecond and
attempts again. Measured on Windows Server 2025, a writer waiting on a full pipe for thirty seconds
woke about seventy-four times a second and spent roughly 730 ms of processor time over that span,
about 2.4% of one core.

Because that poll makes progress only when the peer reads, the paths that carry to a peer that may
stop reading bound their own wait instead of relying on the pipe to end it. The worker's delivery
ends on a withdrawal or a send deadline. The controller's attention delivery ends on the expiry of
its release ticket. A local connection to the control daemon ends when a window renewal or an
unsolicited keepalive written by the daemon has waited five seconds for the peer to read it.
`FrameWriter::write_frame` has no bound of its own, and so it is used only where the peer reads what
it is sent: during a handshake, or when the peer is waiting for the answer to a request. The daemon
also writes a control reply or a hello refusal on a local connection with `write_message`, which has
no bound either, so a peer that sends a request and then stops reading holds its connection until
the connection fails. A path whose peer may stop reading uses the checked writes, or the begin and
resume writes under a timeout, instead.

## Wiring a host

### What the host owes

Two contracts the transport cannot keep for the host:

* **Admission and revocation.** The handshake re-reads the paired record as late as the exchange
  allows, but a revocation that lands between that check and the first protected read is the host's
  to fence. The host makes its final record validation and its own registration of the connection
  atomic with its authority store, and keeps that registration revocable for the life of the
  session. Section 9's dispatch barrier covers a worker's dispatch; it does not cover a read or a
  subscription on a connection that was authorised a moment before a device was revoked.
* **Work that must complete.** `HostHandler::serve` is dropped when the control stream ends, which
  is a cancellation: destructors run, but nothing after an outstanding `await` finishes. A durable
  commit or a dispatch marker belongs to an owner that outlives the connection.

A host joins the network with one call:

```rust
let listener = kr_transport::listener::register(config, identity, &transport_key, handler).await?;
```

`HostHandler` is the host's half: where a paired record comes from, what principal a device acts
under, whether pairing is open, what to do with an authorised connection, what to do when a
control stream ends, and, if it wants one, what to hold for each frame the stream's reader has read
(`frame_read`: the hold travels with the frame and is dropped with it, so a host can account for a
request that still waits in the connection's queue). Everything between an incoming QUIC connection and an authorised control stream
(the handshake, the pairing surface, the keepalive, the window renewal and the revocation that
follows a lost control stream) happens inside the call. A host that owns a qualified platform time
adapter uses `register_with_clock` and supplies it.

A host that takes streams from devices names the kinds in `ListenerConfig::accepted_kinds` and reads
`AuthorisedSession::data_streams` on a task the connection owns, never in the loop that answers
control requests: that loop stays inside one request for as long as its effect takes, and a stream
that waits there waits for a request that has nothing to do with it. The listener reads each stream's
header and checks it against the connection and the kind before the host sees the stream (see
"Taking streams from a device").

### How the control daemon keeps them

`crates/kr-controller/src/net` is that host. It is one call at the end of the daemon's startup,
after the reservations are recovered and the worker directory is rebuilt, because a device must not
reach a daemon that does not yet know what it is running. An environment that selects no network
makes no call and serves its local endpoint alone.

| What the transport asks for | Where the daemon keeps it |
| --- | --- |
| `PairedDirectory` | `net::devices`, a durable table of device records keyed by endpoint identity. Revocation is a state of the record, not its absence, so a host can say a device *was* paired |
| `principal_for` | the device principal derived from the identity the host assigned at pairing, so `(actor_id, action_id)` names one device's action |
| `authority_revision` | the revision the lease issuer holds, read before the host's handshake exchange begins and compared with the revision in force when the connection is registered |
| `pairing_surface` | `net::pairing`, over `kr-pairing`'s own state machines. Every host on the network offers it: a host with no owner yet serves exactly the first-owner ceremony, and every confirmation is checked against the owner devices the host has paired |
| `serve` | `net::dispatch`, one authorised connection at a time |
| `control_stream_lost` | the connection's registration is withdrawn, which is what stops its lease being renewed |
| `frame_read` | a mutation is entered among the calls that have not yet claimed the route of their action as soon as its frame is read, and the entry rides the frame to the call that serves it, so a refusal of a copy that arrives while the original waits in the queue is told as a repeat's |

**Admission atomic with registration.** The daemon reads the device record and writes the connection
into its authority store in one critical section, taking the registry lock and then the connection
table, the order a revocation takes. The store is the same one its local callers are registered in,
so a revocation fences both ingresses through one table, and every read, every subscription batch
and every dispatch checks it. Revoking a device writes the record's revocation and advances the
authority revision inside that one critical section too, so no connection can be admitted between
the record being withdrawn and the revision that fences the live ones. A connection whose handshake
began under an older revision than the one in force is refused at registration, because a revocation
recorded in between found no registration of it to withdraw.

**Work that must complete.** A mutation's effect runs on its own task, and the release of what a
connection owned at its worker runs on another, after the handler has been dropped.

**One worker link per remote connection.** A worker's attachments, subscriptions and input lane
belong to the connection that created them, so a device's attachment cannot share a connection
with the daemon's own housekeeping. The daemon opens a link per remote connection and declares it
a proxy before it presents a generation token: a proxy forwards its caller's admitted reads and
mutations and announces nothing, and it never displaces the connection that holds the authority. A
token for a higher generation fences the authority connection and every proxy of it together.
