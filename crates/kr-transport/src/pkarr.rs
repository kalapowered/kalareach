//! Pkarr publication and resolution over an HTTP client this crate builds.
//!
//! A Pkarr server keeps each endpoint's signed discovery record: an endpoint publishes it with
//! `PUT <server>/<key>` and a peer reads it with `GET <server>/<key>`, the key being the endpoint
//! identity in z-base-32. iroh has a publisher and a resolver for this, but each builds its own
//! HTTP client, and that client takes the endpoint's proxy only when one is selected: with none, it
//! follows `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY`. Section 26 lets no inherited variable steer
//! a provider's traffic, so the endpoint uses these two instead.
//!
//! They speak the same protocol on the same republish rules. The record is signed and verified by
//! the same record code iroh uses, names are resolved by the endpoint's own DNS resolver and
//! certificates are checked against what the endpoint trusts. What differs is the client's proxy:
//! the one the endpoint's configuration selects, or none, and never one from the environment.

use std::net::SocketAddr;
use std::time::Duration;

use iroh::address_lookup::{
    AddrFilter, AddressLookup, AddressLookupBuilder, AddressLookupBuilderError, EndpointData,
    EndpointInfo, Error as LookupError, Item, ParseError,
};
use iroh::dns::{DNS_TIMEOUT, DnsResolver};
use iroh::{Endpoint, EndpointId, SecretKey};
use iroh_dns::EncodingError;
use iroh_dns::pkarr::{SignedPacket, SignedPacketVerifyError};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::config::{ProxyUrl, Url};
use crate::proxy::{self, FollowFailure, Following, ProxyLoginKind};

/// How an answer from a Pkarr server is labelled among the endpoint's lookup services, which is how
/// iroh's own resolver labels it.
const PROVENANCE: &str = "pkarr";

/// How long one request to a Pkarr server may take, from its start to the last byte of its answer.
///
/// A server that takes a request and never answers would otherwise hold a lookup open for ever, and
/// a publication with it: the publisher would never publish again, and the record it left would
/// lapse after its time to live. A request that runs out of its time fails as any failed request
/// does, and a lookup or a publication goes on from there.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How many redirects a request to a Pkarr server follows when its proxy holds a login: the
/// library's own limit, which the other clients keep.
const REDIRECT_LIMIT: usize = 10;

/// When a name that has had no answer is asked of the DNS resolver's servers again, in
/// milliseconds after the first question: the delays iroh's own lookups use.
const DNS_STAGGERING_MS: &[u64] = &[200, 300, 600, 1000, 2000, 3000];

/// Publishes this endpoint's signed record to one Pkarr server.
///
/// A changed record is published at once, and an unchanged one again every
/// `republish_interval`. A publication that failed is tried again after one second, then two, and
/// so on, until one succeeds.
#[derive(Debug)]
pub(crate) struct Publisher {
    /// The Pkarr server.
    pub(crate) server: Url,
    /// The time to live the record carries, in seconds.
    pub(crate) ttl_seconds: u32,
    /// How often an unchanged record is published again.
    pub(crate) republish_interval: Duration,
    /// What goes into the public record.
    pub(crate) filter: AddrFilter,
    /// The proxy the requests go through, or none.
    pub(crate) proxy: Option<ProxyUrl>,
}

impl AddressLookupBuilder for Publisher {
    fn into_address_lookup(
        self,
        endpoint: &Endpoint,
    ) -> Result<impl AddressLookup, AddressLookupBuilderError> {
        let client = http_client(endpoint, self.proxy.as_ref())?;
        let (records, current) = watch::channel(None);
        let publishing = Publishing {
            client,
            proxy: self.proxy,
            server: self.server.clone(),
            secret_key: endpoint.secret_key().clone(),
            ttl_seconds: self.ttl_seconds,
            republish_interval: self.republish_interval,
        };
        Ok(PublishedRecord {
            endpoint_id: endpoint.id(),
            server: self.server,
            filter: self.filter,
            records,
            _publishing: StopOnDrop(tokio::spawn(publishing.run(current))),
        })
    }
}

/// The record a [`Publisher`] keeps published, as the endpoint's lookup services hold it.
///
/// Dropping it stops the publication.
struct PublishedRecord {
    endpoint_id: EndpointId,
    server: Url,
    filter: AddrFilter,
    records: watch::Sender<Option<EndpointInfo>>,
    _publishing: StopOnDrop,
}

impl std::fmt::Debug for PublishedRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PkarrPublisher")
            .field("server", &self.server.as_str())
            .field("filter", &self.filter)
            .finish_non_exhaustive()
    }
}

impl AddressLookup for PublishedRecord {
    fn publish(&self, data: &EndpointData) {
        let info = EndpointInfo::from_parts(
            self.endpoint_id,
            data.apply_filter(&self.filter).into_owned(),
        );
        // Only a record that differs from the one held wakes the publisher: an address change the
        // filter removes is not a change to the public record.
        self.records.send_if_modified(|held| {
            if held.as_ref() == Some(&info) {
                false
            } else {
                *held = Some(info);
                true
            }
        });
    }
}

/// What the publishing task holds.
struct Publishing {
    client: reqwest::Client,
    proxy: Option<ProxyUrl>,
    server: Url,
    secret_key: SecretKey,
    ttl_seconds: u32,
    republish_interval: Duration,
}

impl Publishing {
    /// Publishes the record whenever it changes, again at the republish interval, and again after a
    /// failure, until the record's holder is dropped.
    async fn run(self, mut records: watch::Receiver<Option<EndpointInfo>>) {
        let mut failures: u64 = 0;
        let next = tokio::time::sleep(Duration::MAX);
        tokio::pin!(next);
        loop {
            let record = records.borrow_and_update().clone();
            if let Some(record) = record {
                match self.publish(&record).await {
                    Ok(()) => {
                        failures = 0;
                        next.as_mut()
                            .reset(tokio::time::Instant::now() + self.republish_interval);
                    }
                    Err(error) => {
                        failures += 1;
                        let retry = Duration::from_secs(failures);
                        tracing::warn!(
                            server = %self.server,
                            %error,
                            failures,
                            ?retry,
                            "the discovery record could not be published"
                        );
                        next.as_mut().reset(tokio::time::Instant::now() + retry);
                    }
                }
            }
            tokio::select! {
                changed = records.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                () = &mut next => {}
            }
        }
    }

    /// Signs `record` and puts it on the server.
    async fn publish(&self, record: &EndpointInfo) -> Result<(), PkarrError> {
        let packet = record
            .to_pkarr_signed_packet(&self.secret_key, self.ttl_seconds)
            .map_err(PkarrError::Signing)?;
        let request = self
            .client
            .put(record_url(&self.server, &packet.public_key().to_z32())?)
            .body(packet.to_relay_payload())
            .build()
            .map_err(request_error)?;
        let response = send(&self.client, self.proxy.as_ref(), request).await?;
        if !response.status().is_success() {
            return Err(PkarrError::Status(response.status().as_u16()));
        }
        Ok(())
    }
}

/// Resolves other endpoints' signed records from one Pkarr server.
#[derive(Debug)]
pub(crate) struct Resolver {
    /// The Pkarr server.
    pub(crate) server: Url,
    /// The proxy the requests go through, or none.
    pub(crate) proxy: Option<ProxyUrl>,
}

impl AddressLookupBuilder for Resolver {
    fn into_address_lookup(
        self,
        endpoint: &Endpoint,
    ) -> Result<impl AddressLookup, AddressLookupBuilderError> {
        Ok(Resolving {
            client: http_client(endpoint, self.proxy.as_ref())?,
            proxy: self.proxy,
            server: self.server,
        })
    }
}

/// A [`Resolver`], as the endpoint's lookup services hold it.
struct Resolving {
    client: reqwest::Client,
    proxy: Option<ProxyUrl>,
    server: Url,
}

impl std::fmt::Debug for Resolving {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PkarrResolver")
            .field("server", &self.server.as_str())
            .finish_non_exhaustive()
    }
}

impl AddressLookup for Resolving {
    fn resolve(
        &self,
        endpoint_id: EndpointId,
    ) -> Option<futures::stream::BoxStream<'static, Result<Item, LookupError>>> {
        let client = self.client.clone();
        let proxy = self.proxy.clone();
        let server = self.server.clone();
        let lookup = async move {
            let info = read_record(&client, proxy.as_ref(), &server, endpoint_id)
                .await
                .map_err(|error| LookupError::from_err(PROVENANCE, error))?;
            Ok(Item::new(info, PROVENANCE, None))
        };
        Some(Box::pin(futures::stream::once(lookup)))
    }
}

/// Reads `endpoint_id`'s record from `server` and verifies that the endpoint signed it.
async fn read_record(
    client: &reqwest::Client,
    proxy: Option<&ProxyUrl>,
    server: &Url,
    endpoint_id: EndpointId,
) -> Result<EndpointInfo, PkarrError> {
    let request = client
        .get(record_url(server, &endpoint_id.to_z32())?)
        .build()
        .map_err(request_error)?;
    let response = send(client, proxy, request).await?;
    if !response.status().is_success() {
        return Err(PkarrError::Status(response.status().as_u16()));
    }
    let payload = bounded_body(response).await?;
    let packet = SignedPacket::from_relay_payload(&endpoint_id, &payload)
        .map_err(PkarrError::Verification)?;
    EndpointInfo::from_pkarr_signed_packet(&packet).map_err(PkarrError::Content)
}

/// Reads a response's body, refusing one longer than any signed record can be.
///
/// The server's answer is read before it is verified, so it is bounded before it is read whole.
async fn bounded_body(mut response: reqwest::Response) -> Result<Vec<u8>, PkarrError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_error)? {
        if body.len() + chunk.len() > SignedPacket::MAX_BYTES {
            return Err(PkarrError::TooLong);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Returns where on `server` the record under `key` lives: the key appended as one more path
/// segment, as iroh's own clients address it.
fn record_url(server: &Url, key: &str) -> Result<Url, PkarrError> {
    let mut url = server.clone();
    url.path_segments_mut()
        .map_err(|()| PkarrError::Server(server.clone()))?
        .push(key);
    Ok(url)
}

/// Builds the HTTP client a Pkarr service uses: the endpoint's certificate trust and DNS
/// resolver, and the selected proxy or none.
///
/// Naming no proxy is what keeps the environment out. A client given neither a proxy nor
/// `no_proxy` reads `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` when it is built, and an explicit
/// proxy is used for every request, `NO_PROXY` or not.
fn http_client(
    endpoint: &Endpoint,
    proxy: Option<&ProxyUrl>,
) -> Result<reqwest::Client, AddressLookupBuilderError> {
    let builder = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .tls_backend_preconfigured(endpoint.tls_config().clone())
        .dns_resolver(EndpointDns(endpoint.dns_resolver()?.clone()));
    let builder = match proxy {
        Some(proxy) => proxy::proxied(builder, proxy)
            .map_err(|error| AddressLookupBuilderError::from_err(PROVENANCE, error))?,
        None => builder.no_proxy(),
    };
    builder
        .build()
        .map_err(|error| AddressLookupBuilderError::from_err(PROVENANCE, error))
}

/// Sends `request`. A client whose proxy holds a login follows redirects through
/// [`proxy::follow`], so the gate runs for each hop and a refusal names the hop that failed; any
/// other client keeps the library's policy.
async fn send(
    client: &reqwest::Client,
    proxy: Option<&ProxyUrl>,
    request: reqwest::Request,
) -> Result<reqwest::Response, PkarrError> {
    let Some(proxy) = proxy.filter(|proxy| proxy.login().is_some()) else {
        return client.execute(request).await.map_err(request_error);
    };
    let following = Following {
        limit: REDIRECT_LIMIT,
        deadline: Some(REQUEST_TIMEOUT),
    };
    proxy::follow(client, request, following, |url| {
        proxy::admit(Some(proxy), url)
    })
    .await
    .map_err(|error| {
        proxy::note_failure(proxy, &error.url, &error);
        if let Some(kind) = proxy::proxy_login_kind(&error) {
            return PkarrError::ProxyLogin(kind);
        }
        match error.failure {
            FollowFailure::Send(error) => PkarrError::Request(error),
            other => PkarrError::Redirect(other),
        }
    })
}

/// A failed request as an error of this module: the proxy's refusal of the login when the chain
/// holds one, and the library's error otherwise.
fn request_error(error: reqwest::Error) -> PkarrError {
    match proxy::proxy_login_kind(&error) {
        Some(kind) => PkarrError::ProxyLogin(kind),
        None => PkarrError::Request(error),
    }
}

/// The endpoint's own DNS resolver, as the HTTP client asks it for a server's addresses.
struct EndpointDns(DnsResolver);

impl reqwest::dns::Resolve for EndpointDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let resolver = self.0.clone();
        let name = name.as_str().to_owned();
        Box::pin(async move {
            // Collected here, because the answer borrows the resolver this future owns.
            let addresses: Vec<SocketAddr> = resolver
                .lookup_ipv4_ipv6_staggered(name, DNS_TIMEOUT, DNS_STAGGERING_MS)
                .await
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?
                .map(|address| SocketAddr::new(address, 0))
                .collect();
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Why one publication or one lookup failed.
#[derive(Debug, thiserror::Error)]
enum PkarrError {
    /// The server's URL cannot take another path segment.
    #[error("the Pkarr server URL {0} cannot name a record")]
    Server(Url),
    /// The request did not complete.
    #[error("the request to the Pkarr server failed: {0}")]
    Request(reqwest::Error),
    /// The proxy refused the login this host holds, or asks for a sign-in method this host does not
    /// support, or the request was not sent for a login's sake.
    #[error("the request to the Pkarr server was not sent: {}", .0.sentence())]
    ProxyLogin(ProxyLoginKind),
    /// The server's redirects could not be followed.
    #[error("the request to the Pkarr server could not follow its redirects: {0}")]
    Redirect(FollowFailure),
    /// The server answered with something other than success.
    #[error("the Pkarr server answered with HTTP status {0}")]
    Status(u16),
    /// The record could not be signed.
    #[error("the discovery record could not be signed: {0}")]
    Signing(EncodingError),
    /// The server returned more than any signed record can be.
    #[error("the Pkarr server returned more than a signed record can hold")]
    TooLong,
    /// The server returned something that is not a record the endpoint signed.
    #[error("the record the Pkarr server returned is not one the endpoint it names signed: {0}")]
    Verification(SignedPacketVerifyError),
    /// The record is signed but does not describe an endpoint.
    #[error("the record the Pkarr server returned does not describe an endpoint: {0}")]
    Content(ParseError),
}

/// A task that is stopped when its handle is dropped.
struct StopOnDrop(JoinHandle<()>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// The stand-in proxy and the certificates of the suites that run it from `tests/`.
#[cfg(test)]
#[path = "../../kr-client/src/services/http/connect_proxy.rs"]
mod connect_proxy;
#[cfg(test)]
#[path = "../../kr-controller/tests/net_support/pooled_origin.rs"]
mod pooled_origin;
#[cfg(test)]
#[path = "../tests/support/tls.rs"]
#[allow(dead_code)]
mod tls;

#[cfg(test)]
mod tests {
    use super::connect_proxy::{ConnectProxy, Login};
    use super::tls;
    use kr_crypto::secret::SecretVec;

    use super::*;
    use crate::proxy::{ProxyCredential, StopKind, Target};

    fn login(password: &str) -> ProxyCredential {
        ProxyCredential::new(
            SecretVec::new(b"user".to_vec()),
            SecretVec::new(password.as_bytes().to_vec()),
        )
        .expect("a login")
    }

    fn through(proxy: &ConnectProxy, login: &ProxyCredential) -> (ProxyUrl, reqwest::Client) {
        let url = proxy
            .url
            .parse::<ProxyUrl>()
            .expect("a proxy address")
            .with_login(login.clone());
        let builder = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .tls_backend_preconfigured((*tls::client_config(&[])).clone());
        let client = proxy::proxied(builder, &url)
            .expect("a proxy the library takes")
            .build()
            .expect("a client");
        (url, client)
    }

    async fn get(
        client: &reqwest::Client,
        proxy: &ProxyUrl,
        address: &str,
    ) -> Result<reqwest::Response, PkarrError> {
        let request = client.get(address).build().expect("a request");
        send(client, Some(proxy), request).await
    }

    /// A Pkarr request whose login the proxy refuses ends with the kind and sets the verdict, and the
    /// next request is stopped before it reaches the proxy.
    ///
    /// Covers KR-REQ-10.02.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pkarr_request_the_proxy_refuses_ends_with_its_kind_and_is_not_sent_again() {
        let proxy = ConnectProxy::authenticating("user", "password", "Basic").await;
        let login = login("wrong");
        let (url, client) = through(&proxy, &login);
        let refused = get(&client, &url, "https://127.0.0.1:9/key")
            .await
            .expect_err("a refusal");
        assert!(matches!(
            refused,
            PkarrError::ProxyLogin(ProxyLoginKind::Refused)
        ));
        assert_eq!(login.stopped(), Some(StopKind::Refused));
        let again = get(&client, &url, "https://127.0.0.1:9/key")
            .await
            .expect_err("stopped");
        assert!(matches!(
            again,
            PkarrError::ProxyLogin(ProxyLoginKind::Refused)
        ));
        assert_eq!(proxy.logins(), vec![Login::Wrong], "no second login");
    }

    /// With the verdict set, a Pkarr request writes nothing, and a plain `http` server is refused
    /// before any connection while a login is held.
    ///
    /// Covers KR-REQ-10.02.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pkarr_request_after_the_verdict_or_to_plain_http_reaches_no_proxy() {
        let proxy = ConnectProxy::authenticating("user", "password", "Basic").await;
        let login = login("password");
        let (url, client) = through(&proxy, &login);
        let clear = get(&client, &url, "http://127.0.0.1:9/key")
            .await
            .expect_err("plain http");
        assert!(matches!(
            clear,
            PkarrError::ProxyLogin(ProxyLoginKind::ClearTextTarget)
        ));
        login.refuse(StopKind::Refused);
        let stopped = get(&client, &url, "https://127.0.0.1:9/key")
            .await
            .expect_err("stopped");
        assert!(matches!(
            stopped,
            PkarrError::ProxyLogin(ProxyLoginKind::Refused)
        ));
        assert_eq!(proxy.accepted(), 0, "the proxy saw no connection");
        assert_eq!(proxy.bytes_read(), 0);
    }

    /// Where a stand-in origin that answers `407` ends its connection.
    #[derive(Clone, Copy)]
    enum Closes {
        /// Right after its answer.
        AfterAnswer,
        /// When the head of the next request arrives on the connection, with no answer to it.
        AtNextRequest,
    }

    /// What a case of the origin's own `407` runs against.
    struct Rig {
        proxy: ConnectProxy,
        login: ProxyCredential,
        url: ProxyUrl,
        client: reqwest::Client,
        address: String,
        /// Stops the origin when the case ends or panics.
        stop: StopOnDrop,
    }

    /// An origin that answers the first request of each connection with a `407` of its own and
    /// ends the connection at `closes`, the stand-in proxy that opens a tunnel to it for a login,
    /// and a client that goes through the proxy with that login. The answer says that the origin
    /// closes, as a server that ends a connection after an answer does, so the client opens a new
    /// connection for its next request and writes none on a connection the origin ends. The
    /// origin reads a request's head within a size limit of its own, and each step it takes (the
    /// TLS handshake, the first head, the answer with its flush, the wait for a next head) ends
    /// within a limit that is longer than the client's request time-out, or the task returns.
    async fn origin_answering_407(closes: Closes) -> Rig {
        use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

        // The legal request head here is under a kilobyte; a client that writes more is wrong, and
        // the origin ends its connection rather than keep reading.
        const HEAD_LIMIT: usize = 16 * 1024;
        // The longest that any one step of the origin waits for its peer. It is derived from the
        // client's request time-out and stands above it, so that a stall which the client's own
        // limit names ends at the client with its error, and never first at the origin.
        const STEP_WAIT: Duration = REQUEST_TIMEOUT.saturating_add(Duration::from_secs(5));

        /// Whether a whole request head arrived, within the limit.
        async fn read_head<S: AsyncRead + Unpin>(stream: &mut S) -> bool {
            let mut head = Vec::new();
            let mut chunk = [0_u8; 512];
            while !head.ends_with(b"\r\n\r\n") {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => return false,
                    Ok(read) => head.extend_from_slice(&chunk[..read]),
                }
                if head.len() > HEAD_LIMIT {
                    return false;
                }
            }
            true
        }

        let authority = tls::Authority::new("a pkarr origin authority");
        let acceptor = tokio_rustls::TlsAcceptor::from(authority.server_config("127.0.0.1"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let origin = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(Ok(mut stream)) =
                        tokio::time::timeout(STEP_WAIT, acceptor.accept(stream)).await
                    else {
                        return;
                    };
                    if !matches!(
                        tokio::time::timeout(STEP_WAIT, read_head(&mut stream)).await,
                        Ok(true)
                    ) {
                        return;
                    }
                    // The origin ends the connection, after this answer or at the next
                    // request, and says so: an answer that does not is for a persistent
                    // connection, and the client keeps it for its next request. The answer is
                    // flushed, so that it leaves the TLS layer before the connection ends; the
                    // write and the flush share one limit.
                    let answered = tokio::time::timeout(STEP_WAIT, async {
                        stream
                            .write_all(
                                b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"origin\"\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                            )
                            .await?;
                        stream.flush().await
                    })
                    .await;
                    if !matches!(answered, Ok(Ok(()))) {
                        return;
                    }
                    if matches!(closes, Closes::AtNextRequest) {
                        // The connection stays open for the next request, and that request's
                        // head ends it with no answer. The wait has four ends: a whole head, a
                        // limit of time or of size, a failed read, or the end of the stream. No
                        // case reads which one it was: each ends the connection with no answer,
                        // and the cases judge only what the client got from the origin.
                        let _ = tokio::time::timeout(STEP_WAIT, read_head(&mut stream)).await;
                    }
                });
            }
        });
        let proxy = ConnectProxy::authenticating("user", "password", "Basic").await;
        let login = login("password");
        let url = proxy
            .url
            .parse::<ProxyUrl>()
            .expect("a proxy address")
            .with_login(login.clone());
        let builder = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .tls_backend_preconfigured(
                (*tls::client_config(std::slice::from_ref(&authority.der))).clone(),
            );
        let client = proxy::proxied(builder, &url)
            .expect("a proxy the library takes")
            .build()
            .expect("a client");
        Rig {
            proxy,
            login,
            url,
            client,
            address: format!("https://127.0.0.1:{port}/key"),
            stop: StopOnDrop(origin),
        }
    }

    /// A `407` that the origin answers inside a tunnel that opened is the origin's own status: the
    /// verdict on the login stays clear, and the next request is sent as before. The origin closes
    /// after its answer and says so, so the second request goes through a new tunnel with the same
    /// login, and the case does not order the client's pool against the end of the stream.
    ///
    /// Covers KR-REQ-10.02.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_407_from_the_origin_inside_a_tunnel_sets_no_verdict() {
        let Rig {
            proxy,
            login,
            url,
            client,
            address,
            stop: _stop,
        } = origin_answering_407(Closes::AfterAnswer).await;
        for n in 1..=2 {
            let answered = match get(&client, &url, &address).await {
                Ok(answered) => answered,
                Err(error) => panic!(
                    "request {n} of 2: the origin's own answer: {error:?}; the logins so far: {:?}",
                    proxy.logins()
                ),
            };
            assert_eq!(answered.status().as_u16(), 407);
            assert_eq!(login.stopped(), None, "the origin's 407 is not the proxy's");
        }
        assert!(
            proxy.logins().iter().all(|login| *login == Login::Right),
            "{:?}",
            proxy.logins()
        );
    }

    /// A `407` from an origin that ends its connection at the next request's head, with no answer
    /// to it: the verdict on the login stays clear, and the next request is sent as before. The
    /// case runs on one thread and reads each answer whole. For an answer that does not say that
    /// the origin closes, the first connection is back in the pool before the second request asks
    /// for one, which fixes the order that the client's pool and the end of the stream take in
    /// the case above, and the second request is written on a connection that the origin then
    /// ends. The origin's answer does say so, so that connection never goes into the pool and the
    /// second request goes through a new tunnel.
    ///
    /// Covers KR-REQ-10.02.
    #[tokio::test]
    async fn a_407_from_an_origin_that_closes_at_the_next_request_sets_no_verdict() {
        let Rig {
            proxy,
            login,
            url,
            client,
            address,
            stop: _stop,
        } = origin_answering_407(Closes::AtNextRequest).await;
        for n in 1..=2 {
            let answered = match get(&client, &url, &address).await {
                Ok(answered) => answered,
                Err(error) => panic!(
                    "request {n} of 2: the origin's own answer: {error:?}; the logins so far: {:?}",
                    proxy.logins()
                ),
            };
            assert_eq!(answered.status().as_u16(), 407);
            assert_eq!(login.stopped(), None, "the origin's 407 is not the proxy's");
            answered.bytes().await.expect("the complete answer");
        }
        assert!(
            proxy.logins().iter().all(|login| *login == Login::Right),
            "{:?}",
            proxy.logins()
        );
    }

    /// A request on a tunnel that is already open, and kept in the pool, is stopped once another
    /// client has set the verdict: the origin counts no request after it, the proxy no further
    /// connection, and a publication is stopped as a resolution is. The case runs on one thread,
    /// its origin answers with no body and it reads each answer whole, so the first connection is
    /// back in the pool before the next request asks for one.
    ///
    /// Covers KR-REQ-10.02.
    #[tokio::test]
    async fn a_refused_login_stops_a_request_on_a_tunnel_that_is_already_open() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let authority = tls::Authority::new("a pkarr origin authority");
        let acceptor = tokio_rustls::TlsAcceptor::from(authority.server_config("127.0.0.1"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&requests);
        let origin = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let counted = std::sync::Arc::clone(&counted);
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    // Every request the connection carries is counted and answered, and the
                    // connection is kept open for the next.
                    loop {
                        let mut head = Vec::new();
                        let mut chunk = [0_u8; 512];
                        while !head.ends_with(b"\r\n\r\n") {
                            match stream.read(&mut chunk).await {
                                Ok(0) | Err(_) => return,
                                Ok(read) => head.extend_from_slice(&chunk[..read]),
                            }
                        }
                        counted.fetch_add(1, Ordering::SeqCst);
                        if stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                });
            }
        });
        let _stop = StopOnDrop(origin);
        let proxy = ConnectProxy::authenticating("user", "password", "Basic").await;
        let login = login("password");
        let url = proxy
            .url
            .parse::<ProxyUrl>()
            .expect("a proxy address")
            .with_login(login.clone());
        let builder = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .tls_backend_preconfigured(
                (*tls::client_config(std::slice::from_ref(&authority.der))).clone(),
            );
        let client = proxy::proxied(builder, &url)
            .expect("a proxy the library takes")
            .build()
            .expect("a client");
        let address = format!("https://127.0.0.1:{port}/key");

        // A resolution and a publication, one tunnel: the second request rides the first's.
        let resolved = get(&client, &url, &address)
            .await
            .expect("the origin answers");
        assert_eq!(resolved.status().as_u16(), 200);
        resolved.bytes().await.expect("the complete answer");
        let published = send(
            &client,
            Some(&url),
            client.put(&address).build().expect("a request"),
        )
        .await
        .expect("the origin answers");
        assert_eq!(published.status().as_u16(), 200);
        published.bytes().await.expect("the complete answer");
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        assert_eq!(
            proxy.logins(),
            vec![Login::Right],
            "one tunnel carried both requests"
        );

        // Another client's refusal sets the verdict; the tunnel is still open.
        login.refuse(StopKind::Refused);
        let resolution = get(&client, &url, &address).await;
        assert!(
            matches!(
                resolution,
                Err(PkarrError::ProxyLogin(ProxyLoginKind::Refused))
            ),
            "the resolution is stopped before it leaves"
        );
        let publication = send(
            &client,
            Some(&url),
            client.put(&address).build().expect("a request"),
        )
        .await;
        assert!(
            matches!(
                publication,
                Err(PkarrError::ProxyLogin(ProxyLoginKind::Refused))
            ),
            "the publication is stopped before it leaves"
        );
        assert_eq!(
            requests.load(Ordering::SeqCst),
            2,
            "the open tunnel carried no request after the verdict"
        );
        assert_eq!(proxy.logins(), vec![Login::Right], "no further connection");
    }

    /// A refusal the library cannot name, an `HTTP/1.0 407`, is a failed request that queues the
    /// target the failed hop named for the one re-check.
    ///
    /// Covers KR-REQ-10.02.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pkarr_request_refused_in_http_one_point_zero_queues_its_target() {
        let proxy = ConnectProxy::authenticating_in_http10("user", "password", "Basic").await;
        let login = login("wrong");
        let (url, client) = through(&proxy, &login);
        let failed = get(&client, &url, "https://127.0.0.1:9/key")
            .await
            .expect_err("an unreadable refusal");
        assert!(matches!(failed, PkarrError::Request(_)));
        assert_eq!(login.stopped(), None);
        assert_eq!(
            login.suspicion().take(),
            Some(Target {
                host: "127.0.0.1".to_owned(),
                port: 9
            })
        );
    }

    /// A Pkarr publication that a server redirects from an address the proxy tunnels to an address
    /// it refuses in words no library reads (`HTTP/1.0 407`) fails at the second address, and the
    /// address queued for the proxy's re-check is the second, not the first. The first hop is
    /// written the login and the second is written the same login by the same writer.
    ///
    /// Covers KR-REQ-10.02.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pkarr_redirect_to_a_failing_address_is_rechecked_at_that_address() {
        let authority = tls::Authority::new("a pkarr origin authority");
        let proxy = ConnectProxy::authenticating_in_http10("user", "password", "Basic").await;
        let second = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let second_port = second.local_addr().expect("an address").port();
        drop(second);
        proxy.refuse_target(&format!("127.0.0.1:{second_port}"));
        let first = super::pooled_origin::PooledOrigin::answering(
            tokio_rustls::TlsAcceptor::from(authority.server_config("127.0.0.1")),
            format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://127.0.0.1:{second_port}/key\r\nContent-Length: 0\r\n\r\n"
            )
            .into_bytes(),
        )
        .await;
        let login = login("password");
        let url = proxy
            .url
            .parse::<ProxyUrl>()
            .expect("a proxy address")
            .with_login(login.clone());
        let builder = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .tls_backend_preconfigured(
                (*tls::client_config(std::slice::from_ref(&authority.der))).clone(),
            );
        let client = proxy::proxied(builder, &url)
            .expect("a proxy the library takes")
            .build()
            .expect("a client");

        let request = client
            .put(format!("https://127.0.0.1:{}/key", first.port))
            .build()
            .expect("a request");
        let failed = send(&client, Some(&url), request)
            .await
            .expect_err("the second address is refused");
        assert!(
            !matches!(failed, PkarrError::ProxyLogin(_)),
            "the library has no word for the refusal: {failed}"
        );
        assert_eq!(first.requests(), 1, "the first address answered once");
        assert!(
            login.stopped().is_none(),
            "no verdict was set by the refusal"
        );
        let suspected = login
            .suspicion()
            .take()
            .expect("the failed request queued an address");
        assert_eq!(
            suspected.port, second_port,
            "the address queued is the one that failed, not the one that answered"
        );
    }

    /// A redirect of a publication (`307`, `308`) or of a lookup (`302`) to a plain `http` address
    /// is refused at the hop while a login is held: the origin answered once, the proxy saw the one
    /// connection and no other, and no verdict was set.
    ///
    /// Covers KR-REQ-10.02.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pkarr_redirect_to_plain_http_is_refused_at_the_hop() {
        let authority = tls::Authority::new("a pkarr origin authority");
        for (method, status) in [("PUT", 307_u16), ("PUT", 308), ("GET", 302)] {
            let proxy = ConnectProxy::authenticating("user", "password", "Basic").await;
            let first = super::pooled_origin::PooledOrigin::answering(
                tokio_rustls::TlsAcceptor::from(authority.server_config("127.0.0.1")),
                format!(
                    "HTTP/1.1 {status} Redirect\r\nLocation: http://127.0.0.1:9/key\r\nContent-Length: 0\r\n\r\n"
                )
                .into_bytes(),
            )
            .await;
            let login = login("password");
            let url = proxy
                .url
                .parse::<ProxyUrl>()
                .expect("a proxy address")
                .with_login(login.clone());
            let builder = reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .tls_backend_preconfigured(
                    (*tls::client_config(std::slice::from_ref(&authority.der))).clone(),
                );
            let client = proxy::proxied(builder, &url)
                .expect("a proxy the library takes")
                .build()
                .expect("a client");
            let request = client
                .request(
                    method.parse().expect("a method"),
                    format!("https://127.0.0.1:{}/key", first.port),
                )
                .build()
                .expect("a request");
            let refused = send(&client, Some(&url), request)
                .await
                .expect_err("the hop to plain http is refused");
            assert!(
                matches!(
                    refused,
                    PkarrError::ProxyLogin(ProxyLoginKind::ClearTextTarget)
                ),
                "{method} {status}: {refused}"
            );
            assert_eq!(first.requests(), 1, "{method} {status}: one answer");
            assert_eq!(proxy.accepted(), 1, "{method} {status}: one connection");
            assert!(login.stopped().is_none(), "{method} {status}: no verdict");
        }
    }

    /// A Pkarr client writes the login to an `https` proxy only after the proxy's certificate has
    /// been verified: a proxy whose certificate is not trusted reads no byte of a request, and one
    /// that is trusted is written the login once.
    ///
    /// This is a guard: the library's own order of writes holds it, and the proxy's received bytes
    /// are the evidence.
    ///
    /// Covers KR-REQ-10.02.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pkarr_client_writes_the_login_to_an_https_proxy_only_after_tls() {
        let authority = tls::Authority::new("a proxy authority");
        let acceptor = tokio_rustls::TlsAcceptor::from(authority.server_config("127.0.0.1"));
        let proxy =
            ConnectProxy::authenticating_over_tls(acceptor, "user", "password", "Basic").await;
        let login = login("password");
        let url = proxy
            .url
            .parse::<ProxyUrl>()
            .expect("a proxy address")
            .with_login(login.clone());
        let client_trusting = |roots: &[Vec<u8>]| {
            let builder = reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .tls_backend_preconfigured((*tls::client_config(roots)).clone());
            proxy::proxied(builder, &url)
                .expect("a proxy the library takes")
                .build()
                .expect("a client")
        };

        let untrusting = client_trusting(&[]);
        get(&untrusting, &url, "https://127.0.0.1:9/key")
            .await
            .expect_err("a proxy that is not trusted");
        assert_eq!(proxy.bytes_read(), 0, "no byte reached an untrusted proxy");
        assert!(proxy.logins().is_empty());

        let trusting = client_trusting(std::slice::from_ref(&authority.der));
        let _ = get(&trusting, &url, "https://127.0.0.1:9/key").await;
        assert_eq!(
            proxy.logins(),
            vec![Login::Right],
            "the trusted proxy was written the login once"
        );
    }
}
