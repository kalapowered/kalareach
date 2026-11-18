//! One signed managed-service call, and what its answer means.
//!
//! The mailbox, the authority feed and settings sync are three services with one way in. Each
//! method is a POST of a JSON document to a path, authenticated by one credential per method: a
//! signature over the gateway origin, the method, a fresh nonce, the time and the digest of the
//! canonical request body. So the call is written once here and each adapter supplies its path,
//! its method and its body.
//!
//! # What the digest covers
//!
//! These bodies are JSON documents rather than protocol objects, so
//! [`kr_protocol::service::canonical_body_digest`] is what the signature carries: the KR-CBOR-1
//! encoding of the document, with text keys in canonical order and an exact count as an unsigned
//! integer. The document that is digested is the document that is sent, so the service recomputes
//! the digest from the bytes it received and neither half depends on how the other wrote its JSON.
//!
//! # A second authorisation
//!
//! Some resources belong to an account rather than to the key that asks for them: the storage an
//! account pays for, and the recovery bundle an account keeps. A request for one carries two
//! proofs. The credential above says which installation or host is asking and nothing about an
//! account; an account token says which account is signed in and nothing about the key that holds
//! it. [`AccountAuthorisation`] is the second proof: where the token comes from, and the scope the
//! resource reads. The token is taken from its source for each request, before the request is
//! signed, because a token expires and is replaced, and it travels as the request's
//! `authorization` header. The signature covers none of it: a service checks the two proofs apart
//! and binds them to one request itself.
//!
//! # Content
//!
//! Managed storage carries ciphertext in both directions, and ciphertext is content rather than a
//! document. A part's body is the ciphertext, so its signed request travels in a header beside it,
//! and a read is answered with the ciphertext itself on a success. Both go through the one call:
//! the same token, the same credential, the same bound on the signed request and the same boundary
//! between a request that left and one that did not.
//!
//! # Whether a request left
//!
//! A caller whose request came back without an answer has one question: can the request have run?
//! This module answers it exactly, with [`Unanswered`]. Everything it refuses before the transport
//! is given the request is [`Unanswered::NotSent`]: a body it cannot write, a token its source will
//! not give, a credential it cannot make or that falls outside the service's clock window, and a
//! request larger than the method admits. Nothing left this device, so nothing can run. From the
//! moment the transport is given the request, whatever goes wrong is [`Unanswered::Sent`], an
//! answer this client cannot read included, because the service may have received the request and
//! acted on it.
//!
//! # When a request goes once more
//!
//! Section 23 lets a client send a request again without being asked only where the request is
//! safe to repeat. This client judges that for each request, from its method and the body its
//! signature covers. When the service answers a request that is safe with `SERVICE_UNAVAILABLE`
//! and a delay no longer than [`crate::retry::MAX_AUTOMATIC_DELAY`], it has not carried the request
//! out, or has not finished answering it, and either way it asks for the same request again. This
//! client waits that delay and sends the request once more, signed afresh, and the second answer
//! is the answer, whatever it is. Never a third send, and never a request that is not safe.
//!
//! A caller that schedules its own questions to a service, and holds every one of them to the delays
//! that service names, builds the exchange with [`SignedService::leaving_delays_to_the_caller`]:
//! the first answer, delay included, is then the answer, and the caller decides when to ask again.
//!
//! # What is never rendered
//!
//! A request body carries a credential and an answer carries whatever answered, so the types here
//! write their own [`std::fmt::Debug`] under this module's rule: the method, the signer kind and
//! the gateway, and nothing that travelled. A second authorisation renders its scope and never its
//! source or a token, and content renders its length and never its bytes.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use kr_protocol::authority::IdempotencyBehaviour;
use kr_protocol::error::ErrorCode;
use kr_protocol::method::Method;
use kr_protocol::push::PushRequest;
use kr_protocol::scalars::{AuthorisationKey, Nonce256, TimestampMs};
use kr_protocol::service::{
    BodyError, GatewayOrigin, SERVICE_REQUEST_FRESHNESS_MS, ServiceRequestPayload,
    ServiceRequestSignature, ServiceRequestSigner, canonical_body_digest,
};
use serde::{Deserialize, Serialize};

use super::account::AccountTokenSource;
use super::alternatives::Alternatives;
use super::json::Unreadable;
use super::relay::{ServiceHeader, ServiceHttp, ServiceHttpAnswer, ServiceSigner};
use crate::error::{ClientError, Result};
use crate::retry::UserAction;
use crate::shown::{ServiceMessage, Shown};

/// A request's second authorisation: the account token for one scope.
///
/// It names where the token comes from and the scope the resource reads, and holds no token itself:
/// each request takes the one its source holds at that moment. A source that holds none for the
/// scope refuses, and the request is not sent.
#[derive(Clone)]
pub struct AccountAuthorisation {
    tokens: Arc<dyn AccountTokenSource>,
    scope: &'static str,
}

impl fmt::Debug for AccountAuthorisation {
    /// The scope. Never the source or a token.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AccountAuthorisation")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl AccountAuthorisation {
    /// The token `tokens` holds for `scope`, presented with each request made under this.
    #[must_use]
    pub fn new(tokens: Arc<dyn AccountTokenSource>, scope: &'static str) -> Self {
        Self { tokens, scope }
    }

    /// The scope the token is asked for.
    #[must_use]
    pub const fn scope(&self) -> &'static str {
        self.scope
    }
}

/// Why one signed request came back without an answer, and whether it left this device.
///
/// A refusal the service named is an answer, so it is not one of these.
#[derive(Debug)]
pub enum Unanswered {
    /// Refused on this device before the transport was given the request. Nothing left, so
    /// nothing can run.
    NotSent(ClientError),
    /// The transport was given the request, and no answer this client reads came back. The
    /// service may have received the request and acted on it.
    Sent(ClientError),
}

impl From<Unanswered> for ClientError {
    /// The error either way, for a caller that does not ask whether the request left.
    fn from(unanswered: Unanswered) -> Self {
        match unanswered {
            Unanswered::NotSent(error) | Unanswered::Sent(error) => error,
        }
    }
}

/// How one signed request travels.
///
/// Every managed-service method sends its signed request as its body, a JSON document, but one: a
/// storage part, whose body is the ciphertext itself. Its signed request travels in a header
/// instead, as unpadded base64url of the same JSON, so the signature covers the part's declared
/// length and hash rather than its bytes, and the service bounds what it reads before it reads any.
#[derive(Clone, Copy)]
pub(crate) enum Carriage<'a> {
    /// The signed request is the body.
    Body,
    /// The signed request travels in `header`, and `content` is the body.
    Header {
        /// The header's name, lower-cased.
        header: &'static str,
        /// The bytes the signed request describes.
        content: &'a [u8],
    },
}

/// How one request leaves: the instant it is signed at, its second authorisation, and how it
/// travels.
struct Sending<'a> {
    signed_at_ms: Option<u64>,
    account: Option<&'a AccountAuthorisation>,
    carriage: Carriage<'a>,
    /// The body of a push request, whose signature covers [`PushRequest::digest`] and not the
    /// digest of the document.
    push: Option<&'a PushRequest>,
}

/// What a request whose success is content was answered: the bytes, or the refusal the service
/// named.
pub(crate) enum Content {
    /// The bytes a success carried, as they arrived.
    Bytes(Vec<u8>),
    /// The refusal the service named.
    Refused(Refusal),
}

impl fmt::Debug for Content {
    /// How many bytes came back, or the refusal's code and status. Never the bytes.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytes(bytes) => formatter
                .debug_struct("Bytes")
                .field("length", &bytes.len())
                .finish(),
            Self::Refused(refusal) => formatter.debug_tuple("Refused").field(refusal).finish(),
        }
    }
}

/// The exchange a managed-service adapter makes its calls through.
///
/// One gateway, one signer, one transport. An adapter holds this and knows nothing about
/// credentials, envelopes or status codes.
#[derive(Clone)]
pub struct SignedService {
    origin: GatewayOrigin,
    http: Arc<dyn ServiceHttp>,
    signer: Arc<dyn ServiceSigner>,
    /// Whether a request that is safe to repeat goes once more, by itself, after a short delay the
    /// service stated.
    repeats_after_a_delay: bool,
}

impl fmt::Debug for SignedService {
    /// The gateway and which kind of key signs for it. Never the key and never a request.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let signer: ServiceRequestSigner = self.signer.signer();
        formatter
            .debug_struct("SignedService")
            .field("gateway_origin", &self.origin)
            .field("signer", &signer)
            .finish_non_exhaustive()
    }
}

impl SignedService {
    /// Builds the exchange one adapter uses.
    #[must_use]
    pub fn new(
        origin: GatewayOrigin,
        http: Arc<dyn ServiceHttp>,
        signer: Arc<dyn ServiceSigner>,
    ) -> Self {
        Self {
            origin,
            http,
            signer,
            repeats_after_a_delay: true,
        }
    }

    /// The same exchange, answering a delay the service stated with that answer and not with a
    /// second send of its own, for a caller that holds every question it asks to those delays.
    #[must_use]
    pub const fn leaving_delays_to_the_caller(mut self) -> Self {
        self.repeats_after_a_delay = false;
        self
    }

    /// The gateway these calls are addressed to.
    #[must_use]
    pub const fn origin(&self) -> &GatewayOrigin {
        &self.origin
    }

    /// Whether an installation or a host signs for this caller.
    #[must_use]
    pub fn signer_kind(&self) -> ServiceRequestSigner {
        self.signer.signer()
    }

    /// The public half of the key that signs.
    #[must_use]
    pub fn public_key(&self) -> AuthorisationKey {
        self.signer.public_key()
    }

    /// Sends one signed request, signed now, and returns the `data` of the service's envelope.
    ///
    /// `request_limit` is the most bytes the service admits for the whole signed request, which
    /// each method states for itself. A request past it is refused here rather than sent, because
    /// a service that stops reading at its own limit answers a request it never saw whole, and a
    /// caller told "too large" by this client knows it was this client that said so.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Refused`] for a refusal the service named, and
    /// [`ClientError::Host`] for a request this client would not send, a transport failure and an
    /// answer this client cannot read.
    pub async fn call<B: Serialize>(
        &self,
        path: &str,
        method: Method,
        body: &B,
        request_limit: usize,
    ) -> Result<serde_json::Value> {
        self.answer(path, method, body, request_limit).await?.data()
    }

    /// Sends one signed push request, signed now, and returns the `data` of the gateway's envelope.
    ///
    /// The signature covers the body's own push digest ([`PushRequest::digest`]), the one the
    /// gateway recomputes, and the method it names is the one the body belongs to.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Refused`] for a refusal the gateway named, and [`ClientError::Host`]
    /// for a request this client would not send, a transport failure and an answer this client
    /// cannot read.
    pub(super) async fn push_call(
        &self,
        path: &str,
        body: &PushRequest,
        request_limit: usize,
    ) -> Result<serde_json::Value> {
        let sending = Sending {
            signed_at_ms: None,
            account: None,
            carriage: Carriage::Body,
            push: Some(body),
        };
        let (answer, repeat) = self
            .send(path, body.method(), body, request_limit, sending)
            .await?;
        answer_of(&answer, repeat)
            .map_err(|error| unanswered(repeat, answer.status, error))?
            .data()
    }

    /// Sends one signed request, signed now, and returns what the service answered: its `data`, or
    /// the refusal it named, whole.
    ///
    /// For an adapter that reads a refusal as an answer: one whose code says something about the
    /// request that the caller acts on, such as a collection that does not admit it, and one that
    /// carries members beside its code.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Host`] for a request this client would not send, a transport failure
    /// and an answer this client cannot read. A refusal is not an error here.
    pub(crate) async fn answer<B: Serialize>(
        &self,
        path: &str,
        method: Method,
        body: &B,
        request_limit: usize,
    ) -> Result<Answer> {
        Ok(self
            .dispatch(path, method, body, request_limit, None, None)
            .await?)
    }

    /// Sends one signed request, and returns what the service answered, its `data` or the refusal
    /// it named, or why nothing was answered and whether the request left this device.
    ///
    /// `signed_at_ms` is the instant the caller recorded for this attempt, or none to sign it now.
    /// `account` is the request's second authorisation, for a resource that reads one. Its token is
    /// taken first, before the request is signed, so the clock window is checked after any wait for
    /// the token and an attempt that has aged out of it meanwhile is refused here.
    ///
    /// # Errors
    ///
    /// Returns [`Unanswered::NotSent`] for a request this client would not send, whatever the
    /// reason, and [`Unanswered::Sent`] for a transport failure and an answer this client cannot
    /// read. A refusal is not an error here.
    pub(crate) async fn dispatch<B: Serialize>(
        &self,
        path: &str,
        method: Method,
        body: &B,
        request_limit: usize,
        signed_at_ms: Option<u64>,
        account: Option<&AccountAuthorisation>,
    ) -> std::result::Result<Answer, Unanswered> {
        let sending = Sending {
            signed_at_ms,
            account,
            carriage: Carriage::Body,
            push: None,
        };
        let (answer, repeat) = self
            .send(path, method, body, request_limit, sending)
            .await?;
        answer_of(&answer, repeat).map_err(|error| unanswered(repeat, answer.status, error))
    }

    /// Sends one signed request, signed now, that travels as `carriage` says, and returns what the
    /// service answered: its `data`, or the refusal it named.
    ///
    /// For the one request whose body is content rather than a document. Everything else about it
    /// is [`Self::dispatch`]'s: the second authorisation, the clock window, the bound on the signed
    /// request, and whether a request that went unanswered left this device.
    ///
    /// # Errors
    ///
    /// As [`Self::dispatch`].
    pub(crate) async fn dispatch_carried<B: Serialize>(
        &self,
        path: &str,
        method: Method,
        body: &B,
        request_limit: usize,
        account: Option<&AccountAuthorisation>,
        carriage: Carriage<'_>,
    ) -> std::result::Result<Answer, Unanswered> {
        let sending = Sending {
            signed_at_ms: None,
            account,
            carriage,
            push: None,
        };
        let (answer, repeat) = self
            .send(path, method, body, request_limit, sending)
            .await?;
        answer_of(&answer, repeat).map_err(|error| unanswered(repeat, answer.status, error))
    }

    /// Sends one signed request, signed now, whose success is content rather than a document, and
    /// returns the content or the refusal the service named.
    ///
    /// # Errors
    ///
    /// As [`Self::dispatch`]. A success envelope where the status says the request failed is an
    /// answer this client cannot read.
    pub(crate) async fn dispatch_for_content<B: Serialize>(
        &self,
        path: &str,
        method: Method,
        body: &B,
        request_limit: usize,
        account: Option<&AccountAuthorisation>,
    ) -> std::result::Result<Content, Unanswered> {
        let sending = Sending {
            signed_at_ms: None,
            account,
            carriage: Carriage::Body,
            push: None,
        };
        let (answer, repeat) = self
            .send(path, method, body, request_limit, sending)
            .await?;
        let status = answer.status;
        content_of(answer, repeat).map_err(|error| unanswered(repeat, status, error))
    }

    /// The one path every request takes: the document, the token, the credential, the bound, and
    /// then the transport, which is where a request starts to leave this device. What comes back
    /// is the answer, and whether the request is one that may go again, which is how the answer is
    /// read.
    ///
    /// A request that may go again, answered that the service is unavailable with a delay this
    /// client waits inside a call ([`send_again_after`]), goes once more after that delay: signed
    /// afresh, with a nonce of its own, at the instant the caller stated or now, with the same body
    /// and the same token. The second answer is the one returned, whatever it is. A credential that
    /// can no longer be made, because the stated instant has left the service's window meanwhile,
    /// leaves the first answer as the answer.
    async fn send<B: Serialize>(
        &self,
        path: &str,
        method: Method,
        body: &B,
        request_limit: usize,
        sending: Sending<'_>,
    ) -> std::result::Result<(ServiceHttpAnswer, Repeat), Unanswered> {
        let Sending {
            signed_at_ms,
            account,
            carriage,
            push,
        } = sending;
        let document = serde_json::to_value(body).map_err(|error| {
            Unanswered::NotSent(malformed(crate::shown!(
                "a request could not be written: {}",
                Shown::json(&error)
            )))
        })?;
        let repeat = Repeat::of(method, &document);
        let authorisation = match account {
            Some(account) => {
                let token = account
                    .tokens
                    .token(account.scope)
                    .await
                    .map_err(Unanswered::NotSent)?;
                Some(format!("Bearer {}", token.expose()))
            }
            None => None,
        };
        let request = self
            .sign(
                method,
                document.clone(),
                push,
                signed_at_ms.unwrap_or_else(now_ms),
            )
            .map_err(Unanswered::NotSent)?;
        if request.len() > request_limit {
            return Err(Unanswered::NotSent(malformed(crate::shown!(
                "a {} request is at most {} bytes and this one is {}",
                method,
                request_limit,
                request.len()
            ))));
        }
        let url = format!("{}{path}", self.origin.as_str());
        let authorisation = authorisation.as_deref();
        let first = self.post(&url, &request, carriage, authorisation).await?;

        let Some(delay) = send_again_after(repeat, &first).filter(|_| self.repeats_after_a_delay)
        else {
            return Ok((first, repeat));
        };
        tokio::time::sleep(delay).await;
        let again = match self.sign(method, document, push, signed_at_ms.unwrap_or_else(now_ms)) {
            Ok(again) if again.len() <= request_limit => again,
            _ => return Ok((first, repeat)),
        };
        let second = self.post(&url, &again, carriage, authorisation).await?;
        Ok((second, repeat))
    }

    /// Hands one signed request to the transport, travelling as `carriage` says, with the account
    /// token as its `authorization` header when it has one.
    ///
    /// From here the transport holds the request, so whatever goes wrong may have happened after
    /// the service received it.
    async fn post(
        &self,
        url: &str,
        request: &[u8],
        carriage: Carriage<'_>,
        authorisation: Option<&str>,
    ) -> std::result::Result<ServiceHttpAnswer, Unanswered> {
        let token = authorisation.map(|value| ServiceHeader::secret("authorization", value));
        match carriage {
            Carriage::Body => {
                let headers: Vec<ServiceHeader<'_>> = token.into_iter().collect();
                self.http.post_json(url, request, &headers).await
            }
            Carriage::Header { header, content } => {
                let carried = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(request);
                let headers: Vec<ServiceHeader<'_>> =
                    std::iter::once(ServiceHeader::plain(header, carried.as_str()))
                        .chain(token)
                        .collect();
                self.http.post_bytes(url, content, &headers).await
            }
        }
        .map_err(|error| match error {
            // The gate or the connector refused it for the proxy's login: nothing was written.
            ClientError::ProxyLogin(_) => Unanswered::NotSent(error),
            other => Unanswered::Sent(other),
        })
    }

    /// The bytes of one signed request: a push request's body under its own digest, or the document
    /// under the canonical digest of a document.
    fn sign(
        &self,
        method: Method,
        document: serde_json::Value,
        push: Option<&PushRequest>,
        signed_at_ms: u64,
    ) -> Result<Vec<u8>> {
        match push {
            Some(body) => super::push::signed_push_request(
                &self.origin,
                body,
                &*self.signer,
                signed_at_ms,
                fresh_nonce()?,
            ),
            None => self.signed(method, document, signed_at_ms),
        }
    }

    /// The bytes of one signed request: the document, and the credential over its digest.
    fn signed(
        &self,
        method: Method,
        document: serde_json::Value,
        signed_at_ms: u64,
    ) -> Result<Vec<u8>> {
        let payload = ServiceRequestPayload {
            // The failure names which rule the body broke and nothing of the body: a count it
            // cannot carry, or members that are not canonical and distinct.
            body_digest: canonical_body_digest(&document).map_err(|error| {
                malformed(match error {
                    BodyError::Number => {
                        "a request body carries no number that is not an exact count"
                    }
                    BodyError::Members(_) => "a request body's members are canonical and distinct",
                })
            })?,
            gateway_origin: self.origin.clone(),
            method,
            nonce: Nonce256::from_bytes(fresh_nonce()?),
            signed_at_ms: TimestampMs::new(signed_at_ms),
        };
        // The credential names the method it authorises, and the set it may name is the managed
        // surface. A credential for a host method would be a credential aimed at something no
        // service holds the authority to run.
        if !payload.names_a_service_method() {
            return Err(malformed(crate::shown!(
                "{} is not a method a managed service serves",
                method
            )));
        }
        // The service's own rule for when a signature may be admitted, applied against this
        // device's clock before anything is sent. It names the instant and the window, and not
        // the reading it was compared with, because that reading is this device's and says
        // nothing the caller can act on that the instant does not.
        if !payload.is_fresh_at(now_ms()) {
            return Err(ClientError::refusal(
                ErrorCode::ClockUntrusted,
                crate::shown!(
                    "an attempt signed at {} is outside the {} ms a service admits a signature in, by this device's clock",
                    signed_at_ms,
                    SERVICE_REQUEST_FRESHNESS_MS
                ),
            ));
        }

        let signer = self.signer.signer();
        let signature = ServiceRequestSignature {
            signature: self.signer.sign(&payload.signing_input(signer)?)?,
            payload,
            signer,
            public_key: self.signer.public_key(),
        };

        serde_json::to_vec(&SignedServiceRequest {
            body: document,
            signature,
        })
        .map_err(|error| {
            malformed(crate::shown!(
                "a request could not be written: {}",
                Shown::json(&error)
            ))
        })
    }
}

/// A signed request, as the service receives it.
#[derive(Serialize)]
struct SignedServiceRequest {
    /// The document the digest covers.
    body: serde_json::Value,
    /// The proof that a key the service will check made this request.
    signature: ServiceRequestSignature,
}

impl fmt::Debug for SignedServiceRequest {
    /// The method and which kind of key signed. Never the body, the credential or the signature.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SignedServiceRequest")
            .field("method", &self.signature.payload.method)
            .field("signer", &self.signature.signer)
            .finish_non_exhaustive()
    }
}

/// What one signed call was answered.
pub(crate) enum Answer {
    /// The `data` of the service's envelope.
    Data(serde_json::Value),
    /// The refusal the service named.
    Refused(Refusal),
}

impl fmt::Debug for Answer {
    /// Which answer it is, and a refusal's code and status. Never the data.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Data(_) => formatter.write_str("Data(..)"),
            Self::Refused(refusal) => formatter.debug_tuple("Refused").field(refusal).finish(),
        }
    }
}

impl Answer {
    /// The `data`, or the refusal as the error the service named.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Refused`] for a refusal, classified by [`classify`].
    pub(crate) fn data(self) -> Result<serde_json::Value> {
        match self {
            Self::Data(data) => Ok(data),
            Self::Refused(refusal) => Err(refusal.into_error()),
        }
    }
}

/// A refusal the service named, whole: its code, the status it came with, and the answer it
/// arrived in, for an adapter that reads the members its contract gives that code.
///
/// Most adapters want only the error it becomes. One that reads a refusal as an answer, because
/// the code says something about the request the caller acts on, reads the code, and then those
/// members as the shape its contract gives them. The answer was read through
/// [`super::json::read`], so an answer that names any member twice, the code's and the ones an
/// adapter reads among them, is not a refusal this client reads.
pub(crate) struct Refusal {
    /// Whether the request it answered may go again.
    repeat: Repeat,
    status: u16,
    /// The code the service named, when it is one of [`SERVICE_CODES`]: this client's own
    /// constant, never the text that arrived.
    code: Option<&'static str>,
    message: ServiceMessage,
    retry_after_seconds: Option<u64>,
    /// The alternatives the service named beside a refusal for a short budget, which change what a
    /// person is told and nothing a caller does.
    alternatives: Alternatives,
    /// The whole answer the refusal arrived in, which [`Self::members`] reads again.
    answer: Vec<u8>,
}

impl fmt::Debug for Refusal {
    /// The code when the contract names it, and the status. Never a code it does not name, the
    /// message or the answer, which are the service's.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Refusal")
            .field(
                "code",
                &self.code.unwrap_or("[a code this client does not know]"),
            )
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl Refusal {
    /// The service's code for the refusal, when this client's contract names it.
    pub(crate) fn code(&self) -> Option<&'static str> {
        self.code
    }

    /// The members the refusal carried beside its code, read as the shape `T` gives them.
    ///
    /// # Errors
    ///
    /// Returns an unknown outcome when the refusal does not carry them in that shape.
    pub(crate) fn members<T: for<'de> Deserialize<'de>>(&self, what: &'static str) -> Result<T> {
        #[derive(Deserialize)]
        struct Carried<T> {
            error: T,
        }
        super::json::read::<Carried<T>>(&self.answer)
            .map(|carried| carried.error)
            .map_err(|fault| unreadable_answer(what, fault))
    }

    /// The error the service named, with the delay it asked for when it named one.
    pub(crate) fn into_error(self) -> ClientError {
        let message = plain_message(self.code, &self.message);
        let (code, action, message) = if leaves_outcome_unknown(self.repeat, self.code) {
            (
                ErrorCode::OutcomeUnknown,
                UserAction::CheckTheOutcome,
                crate::shown!(
                    "the service failed while it handled this request, so whether it carried the \
                     request out is unknown: {}",
                    message
                ),
            )
        } else {
            let (code, action) = classify(self.code, self.status);
            (code, action, message)
        };
        ClientError::Refused {
            error: crate::error::refusal(code, message),
            retry_after_seconds: self.retry_after_seconds,
            action,
            service_code: self.code,
            alternatives: self.alternatives,
        }
    }
}

/// What a person is told about one refusal: the service's own message, except where the code says
/// more about this request than the service's words do.
///
/// `SIGNED_BEFORE_CUTOFF` is that exception. The service words it for a write that may have run
/// before, and an exchange reads it as an answer before it could become an error. Every other
/// request reaches it as an error, and for those what matters is what the refusal means: nothing
/// ran, nothing was recorded, and asking again can succeed only once the service's cutoff falls
/// behind the clocks.
fn plain_message(code: Option<&str>, message: &ServiceMessage) -> Shown {
    match code {
        Some("SIGNED_BEFORE_CUTOFF") => Shown::said(
            "nothing ran and nothing was recorded: the service holds this request as signed \
             before its collection's cutoff, which runs ahead of the clocks, and asking again can \
             succeed only once the cutoff falls behind them",
        ),
        _ => Shown::service(message),
    }
}

/// The `data` of a service envelope, or the refusal it carried.
///
/// A refusal is the service's answer about the request rather than a transport failure, so it
/// arrives whole, and becomes the error the service named when an adapter asks for the `data`.
///
/// A body that is not this service's envelope is not a refusal at all: it is something in front of
/// the service, a truncated answer, or something that is not this service. [`unreadable`] is what
/// those become, classified by the status that carried them. A text that names one member twice,
/// in the envelope or anywhere inside it, is one of them: [`super::json::read`] refuses it before
/// any member is read.
///
/// So is an envelope that is not exactly the service's. It writes `ok` with `data`, or `ok` with
/// `error`, and nothing else, so another member beside them, or a success and a refusal at once,
/// says the answer is not the service's own. Inside `data` and `error` the members are each
/// adapter's to read, and a member it does not read is one a newer service may add.
fn answer_of(answer: &ServiceHttpAnswer, repeat: Repeat) -> Result<Answer> {
    /// The two members beside `ok` are each absent (`None`) or present, and a present one may be
    /// `null` (`Some(None)`), so a member that is there with nothing in it is still there.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        ok: bool,
        #[serde(default, deserialize_with = "present")]
        data: Option<Option<serde_json::Value>>,
        #[serde(default, deserialize_with = "present")]
        error: Option<Option<Named>>,
    }

    /// Reads a member that is there, `null` included.
    fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
    where
        D: serde::Deserializer<'de>,
        T: Deserialize<'de>,
    {
        T::deserialize(deserializer).map(Some)
    }

    /// The members every refusal carries, read directly: a field named twice is refused here.
    #[derive(Deserialize)]
    struct Named {
        code: String,
        message: String,
        /// The service names this in camel case, as its whole envelope does.
        #[serde(default, rename = "retryAfterSeconds")]
        retry_after_seconds: Option<u64>,
        /// What a service adds when a budget was short. Read as a list of texts when it is one and
        /// left out when it is anything else, so that no shape of it makes a refusal unreadable.
        #[serde(default)]
        alternatives: Option<serde_json::Value>,
    }

    let envelope = super::json::read::<Envelope>(&answer.body).map_err(|fault| {
        unreadable(
            answer.status,
            crate::shown!("its answer is not one this client reads: {}", fault),
        )
    })?;

    if envelope.ok {
        if envelope.error.is_some() {
            return Err(unreadable(
                answer.status,
                "its answer is a success and a refusal at once",
            ));
        }
        return envelope
            .data
            .flatten()
            .map(Answer::Data)
            .ok_or_else(|| unreadable(answer.status, "its answer carries no data"));
    }

    if envelope.data.is_some() {
        return Err(unreadable(answer.status, "its refusal carries data"));
    }
    let Some(named) = envelope.error.flatten() else {
        return Err(unreadable(answer.status, "its refusal names no error"));
    };
    Ok(Answer::Refused(Refusal {
        repeat,
        status: answer.status,
        code: named_code(&named.code),
        message: ServiceMessage::from_refusal(named.message),
        retry_after_seconds: named.retry_after_seconds,
        alternatives: Alternatives::from_member(named.alternatives),
        answer: answer.body.clone(),
    }))
}

/// The `data` of an answer from a service that proves its caller by an account's bearer token,
/// or the error the service named.
///
/// The envelope is the one [`answer_of`] reads, so an answer that is not exactly the service's is
/// unreadable and not a refusal. A success envelope under a status that says the request failed is
/// not this service's answer either.
pub(super) fn data_or_refusal(
    answer: &ServiceHttpAnswer,
    repeat: Repeat,
) -> Result<serde_json::Value> {
    match answer_of(answer, repeat)? {
        Answer::Refused(refusal) => Err(refusal.into_error()),
        Answer::Data(_) if !(200..300).contains(&answer.status) => Err(unreadable(
            answer.status,
            "its answer is a success under a status that says the request failed",
        )),
        Answer::Data(data) => Ok(data),
    }
}

/// The bytes a success carried, or the refusal a failure carried.
///
/// A request whose success is content is answered with the content itself on a success status and
/// with the service's envelope otherwise. So a success is its bytes, whatever they are: they are
/// content, and nothing here reads them. Anything else is read as an envelope, and a refusal is the
/// one thing it may be, because a success envelope under a status that says the request failed is
/// not this service's answer.
fn content_of(answer: ServiceHttpAnswer, repeat: Repeat) -> Result<Content> {
    if (200..300).contains(&answer.status) {
        return Ok(Content::Bytes(answer.body));
    }
    match answer_of(&answer, repeat)? {
        Answer::Refused(refusal) => Ok(Content::Refused(refusal)),
        Answer::Data(_) => Err(unreadable(
            answer.status,
            "its answer is a success under a status that says the request failed",
        )),
    }
}

/// Every refusal code this client's service contract names: the codes [`classify`] maps, which
/// are also every code an adapter reads a refusal by. A refusal keeps the one it named, or none.
const SERVICE_CODES: [&str; 20] = [
    "UNAUTHENTICATED",
    "REAUTHENTICATION_REQUIRED",
    "FORBIDDEN",
    "RATE_LIMITED",
    "QUOTA_EXHAUSTED",
    "NOT_CONFIGURED",
    "INTERNAL",
    "INVALID_REQUEST",
    "INVALID_ARGUMENT",
    "NOT_FOUND",
    "METHOD_NOT_ALLOWED",
    "ID_CONFLICT",
    "CONFLICT",
    "REQUEST_FENCED",
    "COLLECTION_ABSENT",
    "KEY_EPOCH_RETIRED",
    "SIGNED_BEFORE_CUTOFF",
    "COLLECTION_DELETED",
    "SERVICE_UNAVAILABLE",
    "OUTCOME_UNKNOWN",
];

/// The code the contract names that `text` spells, as this client's own constant.
pub(super) fn named_code(text: &str) -> Option<&'static str> {
    SERVICE_CODES.iter().copied().find(|known| *known == text)
}

/// The protocol code one service error code means, and what a person does about it.
///
/// The status decides the codes this service does not name, because a body carrying an unknown code
/// is either a newer service or something in front of it.
///
/// Two of the service's codes map to one protocol code and mean different things to a person, and
/// section 23's required set has one `PERMISSION_DENIED`, so the difference is carried as the
/// action beside it rather than as a code the protocol does not define.
///
/// Neither of them is a sign-in. These methods are proven by a credential this device mints for
/// itself, not by an account, so a credential the service would not admit is a wrong origin, a
/// method the signature does not name, a body it does not cover, a clock outside the freshness
/// window or a nonce already spent. Signing in changes none of those: what does is this device's
/// own configuration, so `UNAUTHENTICATED` asks for that and `FORBIDDEN` says this key may not do
/// this, which is a matter for the host's records rather than for a login.
///
/// Settings sync answers three codes of its own about a request identity rather than about the
/// caller. `ID_CONFLICT` is section 23's own code: another request already wore the identity,
/// which is a client fault. `REQUEST_FENCED` has none, because nothing in section 23 is a request
/// identity that was ended before it ran: it is the refusal of that identity, so it is reported as
/// the permission it is, and with nothing for a person to do, because the device that ended the
/// request settles it from the fence's own answer. `INVALID_ARGUMENT` is a value this client
/// should not have sent, as `INVALID_REQUEST` is.
///
/// And two about a shared collection, which its adapter reads as answers before they ever become
/// errors. `COLLECTION_ABSENT` is a collection that does not exist or does not list the caller,
/// one answer for both, reported as the unknown object it is to this device. `KEY_EPOCH_RETIRED` is
/// a write sealed under a key the collection no longer writes with: this device's view has fallen
/// behind the collection's key records, which a refresh brings up to date.
///
/// `SIGNED_BEFORE_CUTOFF` refuses a request signed before the collection's cutoff, running nothing
/// and recording nothing. An exchange reads it as an answer about its attempt. Every other request
/// is signed when it is sent, or, for a key-record offer, at the instant its caller recorded, which
/// this client sends only while it is fresh. The service checks freshness first, so a refusal of
/// one says that the collection's record of what it swept runs ahead of the clocks. Nothing on this
/// device can correct that, and the request as sent is not at fault, so it is `CLOCK_UNTRUSTED`,
/// which retries nothing by itself, and the person waits: asking again can succeed only once the
/// cutoff falls behind the clocks.
///
/// Managed storage and the backup manifest answer two more. `COLLECTION_DELETED` is a backup
/// collection its owner deleted from the account console: its archive takes no upload and its
/// manifest no publication again, whoever sends them, and backing up again means enrolling a new
/// collection. That is a change of configuration and never an update of this client, so it is the
/// permission it refuses, with that action, and the service's own message names the new
/// collection. `SERVICE_UNAVAILABLE` is a service with no room for this request now: a write fence,
/// a tenant being moved, or a part the isolate cannot hold yet. It is capacity rather than a
/// fault, and it names the delay to wait.
///
/// `OUTCOME_UNKNOWN` is section 23's own code, and the service says it only when nothing can settle
/// whether a request took effect: an authority-feed change or a settings-sync exchange that names
/// no request identity whose object threw or did not answer in time. It is never retried, whatever
/// the request, so it is that outcome for every request, and what a person does is check whether
/// the request went through before asking for it again.
///
/// An upload that spends an account's storage without the account's proof is answered
/// `QUOTA_EXHAUSTED`, the same code an exhausted allowance is, with a message that says where
/// backup storage comes from. The ledger's own `PAYMENT_REQUIRED` never reaches this client.
///
/// `CONFLICT` is a request made against something that changed after the caller read it. Nothing
/// was done, and the request was not wrong when it was sent, so it is the subject changing under
/// the request, and refreshing the view is what a person does. A storage retention change reads
/// its conflict as an answer carrying the retention as it stands; one whose members that adapter
/// cannot read, and a conflict from any other method, reach a caller as this.
fn classify(code: Option<&str>, status: u16) -> (ErrorCode, UserAction) {
    match code {
        Some("UNAUTHENTICATED") => (ErrorCode::PermissionDenied, UserAction::FixConfiguration),
        Some("REAUTHENTICATION_REQUIRED") => (ErrorCode::PermissionDenied, UserAction::SignIn),
        Some("FORBIDDEN") => (ErrorCode::PermissionDenied, UserAction::FixConfiguration),
        Some("RATE_LIMITED") => (ErrorCode::RateLimited, UserAction::Wait),
        Some("QUOTA_EXHAUSTED") => (ErrorCode::QuotaExceeded, UserAction::Wait),
        Some("NOT_CONFIGURED") => (ErrorCode::HostNotConfigured, UserAction::FixConfiguration),
        Some("INTERNAL") => (ErrorCode::UpstreamUnavailable, UserAction::Wait),
        Some("INVALID_REQUEST" | "INVALID_ARGUMENT" | "NOT_FOUND" | "METHOD_NOT_ALLOWED") => {
            (ErrorCode::InvalidArgument, UserAction::Update)
        }
        Some("ID_CONFLICT") => (ErrorCode::IdConflict, UserAction::Update),
        Some("CONFLICT") => (ErrorCode::DraftConflict, UserAction::Resync),
        Some("REQUEST_FENCED") => (ErrorCode::PermissionDenied, UserAction::Nothing),
        Some("COLLECTION_ABSENT") => (ErrorCode::UnknownSession, UserAction::Nothing),
        Some("KEY_EPOCH_RETIRED") => (ErrorCode::ResyncRequired, UserAction::Resync),
        Some("SIGNED_BEFORE_CUTOFF") => (ErrorCode::ClockUntrusted, UserAction::Wait),
        Some("COLLECTION_DELETED") => (ErrorCode::PermissionDenied, UserAction::FixConfiguration),
        Some("SERVICE_UNAVAILABLE") => (ErrorCode::ServiceCapacity, UserAction::Wait),
        Some("OUTCOME_UNKNOWN") => (ErrorCode::OutcomeUnknown, UserAction::CheckTheOutcome),
        _ if status >= 500 => (ErrorCode::UpstreamUnavailable, UserAction::Wait),
        _ => (ErrorCode::InvalidArgument, UserAction::Update),
    }
}

/// An answer this client could not read, classified by the status that carried it.
///
/// What a caller may do about it turns on one question: whether the request may have been carried
/// out. A success status with an unreadable body is the dangerous case, because the service acted
/// and this client cannot see what it did, so it is an unknown outcome and never retried
/// automatically. A fault or a rate limit is transient. A gateway's 502 or 504 is too, here: it can
/// follow the service acting on the request, and [`unanswered`] decides by the request whether
/// that makes the outcome unknown. Anything else without an envelope never reached this service's
/// own routes, which is a configuration between here and it.
fn unreadable(status: u16, what: impl Into<Shown>) -> ClientError {
    let code = if (200..300).contains(&status) {
        ErrorCode::OutcomeUnknown
    } else if status >= 500 || status == 408 || status == 429 {
        ErrorCode::UpstreamUnavailable
    } else {
        ErrorCode::HostNotConfigured
    };

    ClientError::refusal(
        code,
        crate::shown!("the service answered {} and {}", status, what.into()),
    )
}

/// Why a request that left this device went unanswered.
///
/// A gateway in front of the service answers 502 or 504 when the service's answer did not reach it,
/// which it can do after the service acted on the request. So an answer of either with no envelope
/// of the service's is an unknown outcome, never sent again, unless the request is safe to send
/// again ([`Repeat`]).
fn unanswered(repeat: Repeat, status: u16, error: ClientError) -> Unanswered {
    if matches!(status, 502 | 504) && repeat == Repeat::Unsafe {
        return Unanswered::Sent(ClientError::refusal(
            ErrorCode::OutcomeUnknown,
            crate::shown!(
                "a gateway answered with status {} and the service's own answer was lost, so \
                 whether the service carried the request out is unknown",
                status
            ),
        ));
    }
    Unanswered::Sent(error)
}

/// Whether a refusal the service named leaves the outcome of the request it answered unknown.
///
/// `INTERNAL` is the service failing while it handled the request, which it can do after it acted
/// on it. So for a request that is not safe to send again ([`Repeat`]) it says nothing about
/// whether the request ran, as a gateway's lost answer does not ([`unanswered`]), and it is an
/// unknown outcome, never sent again. For any other request it is the transient failure
/// [`classify`] names.
fn leaves_outcome_unknown(repeat: Repeat, code: Option<&str>) -> bool {
    code == Some("INTERNAL") && repeat == Repeat::Unsafe
}

/// Whether a request may be sent again, signed afresh, without a second effect or a different
/// one.
///
/// Decided for each request, from its method and the body its signature covers, because two
/// methods carry requests of both kinds. An authority-feed read is a read, and each of the feed's
/// changes replaces what the feed holds with nothing to tell a repeat from a later change: a
/// delegation sent again after a later one would undo it. Every settings-sync request is answered
/// from the receipt its identity names, except an exchange that names none, which no receipt can
/// settle and which sent again is a second write. Every other method is as [`repeat_is_safe`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Repeat {
    /// Sent again, it is answered as a repeat of itself.
    Safe,
    /// Sent again, it could act twice or undo a later request. This client never sends it again,
    /// and an answer that may have followed its effect leaves its outcome unknown.
    Unsafe,
}

impl Repeat {
    /// What one request of `method` that carries `body` is.
    pub(crate) fn of(method: Method, body: &serde_json::Value) -> Self {
        let safe = match method {
            Method::AuthoritySync => body.get("read").is_some(),
            Method::SyncCompareExchange => body.get("exchange").is_none_or(|exchange| {
                exchange
                    .get("request_id")
                    .is_some_and(|identity| !identity.is_null())
            }),
            _ => repeat_is_safe(method),
        };
        if safe { Self::Safe } else { Self::Unsafe }
    }
}

/// Whether a request of `method` may be sent again, for a method whose requests are all alike.
///
/// A read changes nothing. A write qualifies when every operation its method carries is answered,
/// on a repeat under a fresh signature, without a second effect or a different one: a delivery by
/// its envelope identifier, an acknowledgement by its position, a manifest by its generation and
/// its enrolment revision, a retention change by its revision, and an upload by its part numbers
/// and its upload identifier. A creation signed afresh meets the object the first may have made and
/// makes nothing more while that object is live; after its hold is released, it makes a new upload
/// in place of the one that lapsed. A deletion does not qualify, because the service keeps a
/// deletion's first target only for the signature that asked for it and a later object may hold
/// the identity by then. A method added later does not either, until it is shown to. The authority
/// feed and settings sync are decided by the request ([`Repeat::of`]).
fn repeat_is_safe(method: Method) -> bool {
    matches!(
        method.entry().idempotency,
        IdempotencyBehaviour::IdempotentRead
    ) || matches!(
        method,
        Method::MailboxDeliver
            | Method::MailboxAcknowledge
            | Method::BackupManifest
            | Method::StorageRetentionSet
            | Method::StorageUploadCreate
            | Method::StorageUploadPart
            | Method::StorageUploadComplete
            | Method::StorageUploadAbort
    )
}

/// How long to wait before a request goes once more, when it may.
///
/// It may when it is safe to repeat and its first answer is the service's `SERVICE_UNAVAILABLE`,
/// which says the service did not carry the request out or did not finish answering it and asks
/// for the same request again after a delay. The delay is the service's, and it is waited only
/// when it is one this client waits inside a call ([`crate::retry::MAX_AUTOMATIC_DELAY`]); a
/// longer one is the caller's to schedule. Anything else is answered by what came back: another
/// refusal, a request that is not safe, a gateway's page and an answer without a delay.
fn send_again_after(repeat: Repeat, answer: &ServiceHttpAnswer) -> Option<Duration> {
    if repeat == Repeat::Unsafe || answer.status != 503 {
        return None;
    }
    let Ok(Answer::Refused(refusal)) = answer_of(answer, repeat) else {
        return None;
    };
    if refusal.code != Some("SERVICE_UNAVAILABLE") {
        return None;
    }
    let delay = Duration::from_secs(refusal.retry_after_seconds?);
    (delay <= crate::retry::MAX_AUTOMATIC_DELAY).then_some(delay)
}

/// An answer that was read and is not the shape this client expected.
///
/// The service answered, so whatever it did is done; what this client lacks is the answer. It is
/// therefore an unknown outcome, like any other answer that could not be read.
///
/// What it says about the answer is [`super::json::Unreadable`] and nothing else: an answer
/// carries whatever answered, and `serde_json`'s own message would quote the part it rejected.
pub(crate) fn unreadable_answer(
    what: impl Into<Shown>,
    fault: impl Into<Unreadable>,
) -> ClientError {
    let fault: Unreadable = fault.into();
    ClientError::refusal(
        ErrorCode::OutcomeUnknown,
        crate::shown!("this client cannot read {}: {}", what.into(), fault),
    )
}

/// A request this client would not send. Nothing left this device.
pub(crate) fn malformed(message: impl Into<Shown>) -> ClientError {
    ClientError::refusal(ErrorCode::InvalidArgument, message.into())
}

/// This machine's clock, in UTC milliseconds.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// A fresh nonce from the operating system's generator.
fn fresh_nonce() -> Result<[u8; 32]> {
    let mut nonce = [0u8; 32];
    kr_crypto::random_bytes(&mut nonce).map_err(|error| {
        malformed(crate::shown!(
            "a nonce could not be drawn: {}",
            Shown::crypto(&error)
        ))
    })?;
    Ok(nonce)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::rendering::{NEVER_RENDERED, renders_only};

    fn origin() -> GatewayOrigin {
        GatewayOrigin::new("https://reach.kala.to").expect("an origin")
    }

    fn credential() -> ServiceRequestSignature {
        let payload = ServiceRequestPayload {
            body_digest: canonical_body_digest(&serde_json::json!({})).expect("a digest"),
            gateway_origin: origin(),
            method: Method::AuthoritySync,
            nonce: Nonce256::from_bytes([0x3c; 32]),
            signed_at_ms: TimestampMs::new(1_800_000_000_000),
        };
        ServiceRequestSignature {
            payload,
            signer: ServiceRequestSigner::Host,
            public_key: AuthorisationKey::from_bytes([0x11; 32]),
            signature: kr_protocol::scalars::Signature64::from_bytes([0x22; 64]),
        }
    }

    #[test]
    fn a_rendering_of_a_signed_request_carries_neither_its_body_nor_its_credential() {
        let request = SignedServiceRequest {
            body: serde_json::json!({ "note": NEVER_RENDERED }),
            signature: credential(),
        };
        renders_only(
            &request,
            r#"SignedServiceRequest{method:AuthoritySync,signer:Host,..}"#,
        );
    }

    #[test]
    fn a_refusal_carries_the_services_own_message_and_nothing_else_of_the_answer() {
        let error = answer_of(&ServiceHttpAnswer {
            status: 403,
            body: format!(
                r#"{{"ok":false,"error":{{"code":"FORBIDDEN","message":"Only the host issues its own revisions.","detail":"{NEVER_RENDERED}"}}}}"#
            )
            .into_bytes(),
        }, Repeat::Safe)
        .and_then(Answer::data)
        .expect_err("a refusal");

        assert!(
            error
                .to_string()
                .contains("Only the host issues its own revisions.")
        );
        for rendering in [
            error.to_string(),
            format!("{error:?}"),
            format!("{error:#?}"),
        ] {
            assert!(!rendering.contains(NEVER_RENDERED), "{rendering}");
        }
        assert_eq!(error.code(), ErrorCode::PermissionDenied);
    }

    #[test]
    fn an_answer_this_client_cannot_read_is_reported_without_quoting_it() {
        let error = answer_of(
            &ServiceHttpAnswer {
                status: 200,
                body: NEVER_RENDERED.as_bytes().to_vec(),
            },
            Repeat::Safe,
        )
        .expect_err("that is not this service's envelope");
        for rendering in [
            error.to_string(),
            format!("{error:?}"),
            format!("{error:#?}"),
        ] {
            assert!(!rendering.contains(NEVER_RENDERED), "{rendering}");
        }
        assert_eq!(error.code(), ErrorCode::OutcomeUnknown);
    }

    #[test]
    fn a_refusal_that_names_one_of_its_members_twice_is_not_one_this_client_reads() {
        // The code, the message and the retry delay: whichever of two values a reader kept, it
        // would be acting on an answer the service did not give once.
        for body in [
            r#"{"ok":false,"error":{"code":"COLLECTION_ABSENT","code":"INVALID_ARGUMENT","message":"refused"}}"#,
            r#"{"ok":false,"error":{"code":"RATE_LIMITED","message":"wait","message":"now"}}"#,
            r#"{"ok":false,"error":{"code":"RATE_LIMITED","message":"wait","retryAfterSeconds":1,"retryAfterSeconds":900}}"#,
        ] {
            let error = answer_of(
                &ServiceHttpAnswer {
                    status: 409,
                    body: body.as_bytes().to_vec(),
                },
                Repeat::Safe,
            )
            .expect_err("not a refusal this client reads");
            assert!(matches!(error, ClientError::Host(_)), "{body}");
        }

        // A member an adapter reads beside the code is held to the same rule, and so is one that
        // nothing reads: the whole answer is refused before any member of it is read.
        for body in [
            r#"{"ok":false,"error":{"code":"KEY_EPOCH_RETIRED","message":"retired","key_epoch":"1","key_epoch":"2"}}"#,
            r#"{"ok":false,"error":{"code":"RATE_LIMITED","message":"wait","detail":"a","detail":"b"}}"#,
        ] {
            let error = answer_of(
                &ServiceHttpAnswer {
                    status: 409,
                    body: body.as_bytes().to_vec(),
                },
                Repeat::Safe,
            )
            .expect_err("not a refusal this client reads");
            assert!(matches!(error, ClientError::Host(_)), "{body}");
            assert!(
                error
                    .to_string()
                    .contains("names one member of an object twice"),
                "{error}"
            );
        }

        // The control: the same refusal naming its epoch once carries it to the adapter.
        #[derive(Deserialize)]
        struct Epoch {
            key_epoch: String,
        }
        let answer = answer_of(&ServiceHttpAnswer {
            status: 409,
            body: br#"{"ok":false,"error":{"code":"KEY_EPOCH_RETIRED","message":"retired","key_epoch":"1"}}"#.to_vec(),
        }, Repeat::Safe)
        .expect("a refusal");
        let Answer::Refused(refusal) = answer else {
            panic!("a refusal: {answer:?}");
        };
        assert_eq!(refusal.code(), Some("KEY_EPOCH_RETIRED"));
        assert_eq!(
            refusal
                .members::<Epoch>("an epoch")
                .expect("an epoch")
                .key_epoch,
            "1"
        );
    }

    /// KR-REQ-04.19: a success whose `data` names a member twice, at any depth, is an answer this
    /// client cannot read, which after a success is an unknown outcome; and what it says names the
    /// rule and the place, not the text.
    #[test]
    fn a_success_that_names_a_member_twice_anywhere_is_an_unknown_outcome() {
        for body in [
            format!(
                r#"{{"ok":true,"data":{{"note":"{NEVER_RENDERED}","note":"{NEVER_RENDERED}"}}}}"#
            ),
            format!(r#"{{"ok":true,"data":{{"pages":[{{"at":"1","at":"{NEVER_RENDERED}"}}]}}}}"#),
            format!(r#"{{"ok":true,"ok":true,"data":{{"note":"{NEVER_RENDERED}"}}}}"#),
        ] {
            let error = answer_of(
                &ServiceHttpAnswer {
                    status: 200,
                    body: body.clone().into_bytes(),
                },
                Repeat::Safe,
            )
            .expect_err("a member named twice");
            assert_eq!(error.code(), ErrorCode::OutcomeUnknown, "{body}");
            for rendering in [
                error.to_string(),
                format!("{error:?}"),
                format!("{error:#?}"),
            ] {
                assert!(!rendering.contains(NEVER_RENDERED), "{rendering}");
            }
            assert!(
                error
                    .to_string()
                    .contains("names one member of an object twice at line 1"),
                "{error}"
            );
        }
    }

    /// KR-REQ-04.19: the envelope is `ok` with `data`, or `ok` with `error`, and nothing else. The
    /// service writes no other member and never both, so an answer that carries another member, or
    /// is a success and a refusal at once, is not its envelope, and the status decides what that
    /// is, as it does for any answer this client cannot read.
    #[test]
    fn an_envelope_that_carries_any_other_member_is_not_one_this_client_reads() {
        for (status, body, expected) in [
            (
                200,
                r#"{"ok":true,"data":{"note":"x"},"extra":1}"#,
                ErrorCode::OutcomeUnknown,
            ),
            (
                200,
                r#"{"ok":true,"data":{"note":"x"},"error":{"code":"FORBIDDEN","message":"no"}}"#,
                ErrorCode::OutcomeUnknown,
            ),
            (
                403,
                r#"{"ok":false,"error":{"code":"FORBIDDEN","message":"no"},"retryAfterSeconds":5}"#,
                ErrorCode::HostNotConfigured,
            ),
            (
                403,
                r#"{"ok":false,"error":{"code":"FORBIDDEN","message":"no"},"data":{"note":"x"}}"#,
                ErrorCode::HostNotConfigured,
            ),
            // A member that is there with nothing in it is there all the same.
            (
                200,
                r#"{"ok":true,"data":{},"error":null}"#,
                ErrorCode::OutcomeUnknown,
            ),
            (
                429,
                r#"{"ok":false,"error":{"code":"RATE_LIMITED","message":"wait"},"data":null}"#,
                ErrorCode::UpstreamUnavailable,
            ),
        ] {
            let error = answer_of(
                &ServiceHttpAnswer {
                    status,
                    body: body.as_bytes().to_vec(),
                },
                Repeat::Safe,
            )
            .expect_err(body);
            assert!(matches!(error, ClientError::Host(_)), "{body}");
            assert_eq!(error.code(), expected, "{body}");
        }

        // The controls: the two envelopes the service writes are read as they always were, and the
        // members a refusal carries beside its code stay the adapter's to read.
        let answer = answer_of(
            &ServiceHttpAnswer {
                status: 200,
                body: br#"{"ok":true,"data":{"note":"x","more":1}}"#.to_vec(),
            },
            Repeat::Safe,
        )
        .expect("an answer");
        assert!(matches!(answer, Answer::Data(_)), "{answer:?}");
        let answer = answer_of(&ServiceHttpAnswer {
            status: 409,
            body: br#"{"ok":false,"error":{"code":"KEY_EPOCH_RETIRED","message":"retired","key_epoch":"1","missing":["x"]}}"#.to_vec(),
        }, Repeat::Safe)
        .expect("a refusal");
        let Answer::Refused(refusal) = answer else {
            panic!("a refusal: {answer:?}");
        };
        assert_eq!(refusal.code(), Some("KEY_EPOCH_RETIRED"));
    }

    #[test]
    fn a_success_with_no_data_is_an_unknown_outcome_rather_than_an_empty_answer() {
        let error = answer_of(
            &ServiceHttpAnswer {
                status: 200,
                body: br#"{"ok":true}"#.to_vec(),
            },
            Repeat::Safe,
        )
        .expect_err("an envelope with no data");
        assert_eq!(error.code(), ErrorCode::OutcomeUnknown);
    }

    /* ---------------------------------------------------------------------- */
    /* A second authorisation, and whether a request left                      */
    /* ---------------------------------------------------------------------- */

    use std::sync::Mutex;

    use crate::services::ServiceFuture;
    use crate::services::account::{AccountToken, AccountTokenSource};

    /// The account token the scripted source hands out.
    const TOKEN: &str = "an-account-token";

    /// One request as the transport was given it.
    struct Sent {
        body: Vec<u8>,
        headers: Vec<(String, String)>,
        /// Whether it was given content to send rather than a document.
        content: bool,
    }

    /// A transport that keeps every request it is given, headers included, and answers each one
    /// alike: with an answer, or with a failure of its own.
    struct Wire {
        sent: Mutex<Vec<Sent>>,
        answer: std::result::Result<ServiceHttpAnswer, ErrorCode>,
    }

    impl fmt::Debug for Wire {
        /// How many requests it was given. Never one of them.
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter
                .debug_struct("Wire")
                .field("requests", &self.requests())
                .finish_non_exhaustive()
        }
    }

    impl Wire {
        fn answering(answer: std::result::Result<ServiceHttpAnswer, ErrorCode>) -> Arc<Self> {
            Arc::new(Self {
                sent: Mutex::new(Vec::new()),
                answer,
            })
        }

        fn data() -> Arc<Self> {
            Self::answering(Ok(ServiceHttpAnswer {
                status: 200,
                body: br#"{"ok":true,"data":{"note":"answered"}}"#.to_vec(),
            }))
        }

        fn requests(&self) -> usize {
            self.sent.lock().expect("the requests").len()
        }

        fn headers(&self) -> Vec<Vec<(String, String)>> {
            self.sent
                .lock()
                .expect("the requests")
                .iter()
                .map(|sent| sent.headers.clone())
                .collect()
        }

        fn bodies(&self) -> Vec<Vec<u8>> {
            self.sent
                .lock()
                .expect("the requests")
                .iter()
                .map(|sent| sent.body.clone())
                .collect()
        }

        /// Whether each request was sent as content rather than as a document.
        fn contents(&self) -> Vec<bool> {
            self.sent
                .lock()
                .expect("the requests")
                .iter()
                .map(|sent| sent.content)
                .collect()
        }

        /// Keeps one request and answers it as this wire answers every request.
        fn take(
            &self,
            body: &[u8],
            headers: &[ServiceHeader<'_>],
            content: bool,
        ) -> ServiceFuture<'static, ServiceHttpAnswer> {
            self.sent.lock().expect("the requests").push(Sent {
                body: body.to_vec(),
                headers: headers
                    .iter()
                    .map(|header| (header.name.to_owned(), header.value.to_owned()))
                    .collect(),
                content,
            });
            let answer = self
                .answer
                .clone()
                .map_err(|code| ClientError::refusal(code, Shown::said("the connection dropped")));
            Box::pin(async move { answer })
        }
    }

    impl ServiceHttp for Wire {
        fn post_json<'a>(
            &'a self,
            _url: &'a str,
            body: &'a [u8],
            headers: &'a [ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            self.take(body, headers, false)
        }

        fn post_bytes<'a>(
            &'a self,
            _url: &'a str,
            body: &'a [u8],
            headers: &'a [ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            self.take(body, headers, true)
        }
    }

    /// An installation's key, signing as a client signs.
    #[derive(Debug)]
    struct Key(kr_crypto::keys::AuthorisationKeyPair);

    impl ServiceSigner for Key {
        fn signer(&self) -> ServiceRequestSigner {
            ServiceRequestSigner::Installation
        }

        fn public_key(&self) -> AuthorisationKey {
            *self.0.public()
        }

        fn sign(&self, message: &[u8]) -> Result<kr_protocol::scalars::Signature64> {
            let transcript = kr_crypto::sign::SigningTranscript::from_canonical_bytes(
                ServiceRequestSigner::Installation.domain(),
                message.to_vec(),
            )
            .expect("a domain-tagged transcript");
            Ok(kr_crypto::sign::sign(&self.0, &transcript).expect("a signature"))
        }
    }

    /// Where account tokens come from: one token for any scope, or none at all, and a record of
    /// every scope it was asked for.
    #[derive(Debug)]
    struct Tokens {
        token: Option<&'static str>,
        asked: Mutex<Vec<String>>,
    }

    impl Tokens {
        fn holding(token: Option<&'static str>) -> Arc<Self> {
            Arc::new(Self {
                token,
                asked: Mutex::new(Vec::new()),
            })
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().expect("the scopes").clone()
        }
    }

    impl AccountTokenSource for Tokens {
        fn token<'a>(&'a self, scope: &'a str) -> ServiceFuture<'a, AccountToken> {
            self.asked
                .lock()
                .expect("the scopes")
                .push(scope.to_owned());
            let token = match self.token {
                Some(token) => AccountToken::new(token),
                None => Err(ClientError::refusal(
                    ErrorCode::HostNotConfigured,
                    Shown::said("no account is signed in on this device"),
                )),
            };
            Box::pin(async move { token })
        }
    }

    fn service(wire: &Arc<Wire>) -> SignedService {
        service_over(Arc::clone(wire) as Arc<dyn ServiceHttp>)
    }

    fn service_over(http: Arc<dyn ServiceHttp>) -> SignedService {
        SignedService::new(
            origin(),
            http,
            Arc::new(Key(
                kr_crypto::keys::AuthorisationKeyPair::generate().expect("a key pair")
            )),
        )
    }

    fn presenting(tokens: &Arc<Tokens>) -> AccountAuthorisation {
        AccountAuthorisation::new(
            Arc::clone(tokens) as Arc<dyn AccountTokenSource>,
            "backup.write",
        )
    }

    /// One request, signed now, with or without a second authorisation.
    async fn send(
        service: &SignedService,
        account: Option<&AccountAuthorisation>,
    ) -> std::result::Result<Answer, Unanswered> {
        service
            .dispatch(
                "/api/sync/exchange",
                Method::SyncCompareExchange,
                &serde_json::json!({ "note": "a request" }),
                256 * 1024,
                None,
                account,
            )
            .await
    }

    /// The body digest the credential of one sent request covers.
    fn digest_of(body: &[u8]) -> kr_protocol::scalars::Digest256 {
        let request: serde_json::Value = serde_json::from_slice(body).expect("a signed request");
        let signature: ServiceRequestSignature =
            serde_json::from_value(request["signature"].clone()).expect("a credential");
        signature.payload.body_digest
    }

    /// A second authorisation is the account token for the scope it names, carried as the
    /// request's `authorization` header and nowhere else: not in the body, and not in what the
    /// signature covers, which is the same with it as without it.
    #[tokio::test]
    async fn a_second_authorisation_travels_as_the_authorization_header_and_nowhere_else() {
        let wire = Wire::data();
        let service = service(&wire);
        let tokens = Tokens::holding(Some(TOKEN));
        let account = presenting(&tokens);

        let answer = send(&service, Some(&account)).await.expect("an answer");
        assert!(matches!(answer, Answer::Data(_)), "{answer:?}");
        send(&service, None).await.expect("an answer");

        assert_eq!(tokens.asked(), ["backup.write"], "one token, for its scope");
        assert_eq!(
            wire.headers(),
            [
                vec![("authorization".to_owned(), format!("Bearer {TOKEN}"))],
                Vec::new(),
            ],
            "the token beside the request that presents it, and no header beside the one that does not"
        );
        let bodies = wire.bodies();
        assert!(
            bodies
                .iter()
                .all(|body| !String::from_utf8_lossy(body).contains(TOKEN)),
            "the token is never in a body"
        );
        assert_eq!(
            digest_of(&bodies[0]),
            digest_of(&bodies[1]),
            "the signature covers the document, which is the same document either way"
        );
    }

    /// A token its source will not give is a request this client does not send: nothing reaches
    /// the transport, and the refusal is the source's own.
    #[tokio::test]
    async fn a_request_whose_token_its_source_will_not_give_is_not_sent() {
        let wire = Wire::data();
        let tokens = Tokens::holding(None);
        let refused = send(&service(&wire), Some(&presenting(&tokens)))
            .await
            .expect_err("no token");
        let Unanswered::NotSent(error) = refused else {
            panic!("nothing was sent: {refused:?}");
        };
        assert_eq!(error.code(), ErrorCode::HostNotConfigured);
        assert_eq!(wire.requests(), 0);
        assert_eq!(tokens.asked(), ["backup.write"]);
    }

    /// Every other refusal this client makes before the transport is given the request is not
    /// sent either: an attempt outside the service's clock window, a request larger than the
    /// method admits, and a method no managed service serves.
    #[tokio::test]
    async fn a_request_this_client_refuses_is_not_sent_whatever_the_reason() {
        let wire = Wire::data();
        let service = service(&wire);
        let tokens = Tokens::holding(Some(TOKEN));
        let account = presenting(&tokens);
        let document = serde_json::json!({ "note": "a request" });
        let long_ago = now_ms() - 2 * SERVICE_REQUEST_FRESHNESS_MS;

        for (what, refused, code) in [
            (
                "an attempt signed outside the window",
                service
                    .dispatch(
                        "/api/sync/exchange",
                        Method::SyncCompareExchange,
                        &document,
                        256 * 1024,
                        Some(long_ago),
                        Some(&account),
                    )
                    .await,
                ErrorCode::ClockUntrusted,
            ),
            (
                "a request past its limit",
                service
                    .dispatch(
                        "/api/sync/exchange",
                        Method::SyncCompareExchange,
                        &document,
                        64,
                        None,
                        Some(&account),
                    )
                    .await,
                ErrorCode::InvalidArgument,
            ),
            (
                "a method no managed service serves",
                service
                    .dispatch(
                        "/api/sync/exchange",
                        Method::SessionList,
                        &document,
                        256 * 1024,
                        None,
                        None,
                    )
                    .await,
                ErrorCode::InvalidArgument,
            ),
        ] {
            match refused {
                Err(Unanswered::NotSent(error)) => assert_eq!(error.code(), code, "{what}"),
                other => panic!("{what} is not sent: {other:?}"),
            }
        }
        assert_eq!(wire.requests(), 0, "nothing reached the transport");
    }

    /// Sends one request of `method` with no second authorisation, as an adapter of that method does.
    async fn dispatched(
        service: &SignedService,
        method: Method,
    ) -> std::result::Result<Answer, Unanswered> {
        service
            .dispatch(
                "/api/a-method",
                method,
                &serde_json::json!({ "note": "a request" }),
                256 * 1024,
                None,
                None,
            )
            .await
    }

    /// KR-REQ-23.57: a gateway's 502 or 504 with no envelope of the service's can follow the
    /// service acting on the request, so a deletion or an authority feed request it answers has an
    /// unknown outcome, which nothing sends again: the service holds a deletion's first target only
    /// for the signature that asked for it, and a delegation has nothing to tell a repeat from a
    /// later change. The controls: the service's own refusal on a 502 is an answer, and a request
    /// that is safe to send again (a keyed delivery, an upload part, a read) stays transient on a
    /// 503 and on a gateway's 502 or 504 alike.
    #[tokio::test]
    async fn kr_req_23_57_a_gateway_that_lost_a_deletion_or_an_authority_request_leaves_its_outcome_unknown()
     {
        let page = b"<html><body>Bad Gateway</body></html>".to_vec();
        for method in [Method::StorageObjectDelete, Method::AuthoritySync] {
            for status in [502, 504] {
                let wire = Wire::answering(Ok(ServiceHttpAnswer {
                    status,
                    body: page.clone(),
                }));
                match dispatched(&service(&wire), method).await {
                    Err(Unanswered::Sent(error)) => {
                        assert_eq!(
                            error.code(),
                            ErrorCode::OutcomeUnknown,
                            "{method:?} {status}"
                        );
                        assert_eq!(
                            error
                                .decision(crate::retry::RequestClass::IdempotentRead)
                                .recovery,
                            crate::retry::Recovery::QueryOutcome
                        );
                    }
                    other => panic!("{method:?} {status} may have run: {other:?}"),
                }
            }
            let wire = Wire::answering(Ok(ServiceHttpAnswer {
                status: 502,
                body: br#"{"ok":false,"error":{"code":"INTERNAL","message":"Not now."}}"#.to_vec(),
            }));
            match dispatched(&service(&wire), method).await {
                Ok(Answer::Refused(refusal)) => assert_eq!(refusal.code(), Some("INTERNAL")),
                other => panic!("{method:?}: the service's refusal is an answer: {other:?}"),
            }
        }
        for method in [
            Method::MailboxDeliver,
            Method::StorageUploadPart,
            Method::StorageObjectRead,
        ] {
            for status in [502, 503, 504] {
                let wire = Wire::answering(Ok(ServiceHttpAnswer {
                    status,
                    body: page.clone(),
                }));
                match dispatched(&service(&wire), method).await {
                    Err(Unanswered::Sent(error)) => assert_eq!(
                        error.code(),
                        ErrorCode::UpstreamUnavailable,
                        "{method:?} {status}"
                    ),
                    other => panic!("{method:?} {status} may have run: {other:?}"),
                }
            }
        }
    }

    /// KR-REQ-23.57: the service answers `INTERNAL` when it failed while it handled a request,
    /// which it can do after it acted on it. So for a request that is not safe to send again, a
    /// write of the authority feed or a deletion, it is an unknown outcome, which nothing sends
    /// again. The refusal is still the service's answer, code and words. The controls: on a read,
    /// and on a write that is safe to send again, it stays the transient failure it was.
    #[tokio::test]
    async fn kr_req_23_57_an_internal_failure_of_a_request_not_safe_to_repeat_leaves_its_outcome_unknown()
     {
        let internal = |status| ServiceHttpAnswer {
            status,
            body: br#"{"ok":false,"error":{"code":"INTERNAL","message":"The service failed."}}"#
                .to_vec(),
        };
        for method in [Method::AuthoritySync, Method::StorageObjectDelete] {
            for status in [500, 502, 503] {
                let wire = Wire::answering(Ok(internal(status)));
                let refusal = match dispatched(&service(&wire), method).await {
                    Ok(Answer::Refused(refusal)) => refusal,
                    other => panic!("{method:?} {status}: the service's refusal: {other:?}"),
                };
                assert_eq!(refusal.code(), Some("INTERNAL"));
                let error = refusal.into_error();
                assert_eq!(
                    error.code(),
                    ErrorCode::OutcomeUnknown,
                    "{method:?} {status}"
                );
                assert_eq!(
                    error
                        .decision(crate::retry::RequestClass::IdempotentRead)
                        .recovery,
                    crate::retry::Recovery::QueryOutcome,
                    "{method:?} {status}"
                );
                assert!(
                    error.to_string().contains("The service failed."),
                    "{method:?} {status}: {error}"
                );
                assert_eq!(wire.requests(), 1, "{method:?} {status}: sent once");
            }
        }
        for method in [
            Method::MailboxRead,
            Method::StorageObjectRead,
            Method::MailboxDeliver,
            Method::StorageUploadPart,
            Method::SyncCompareExchange,
        ] {
            let wire = Wire::answering(Ok(internal(500)));
            let error = match dispatched(&service(&wire), method).await {
                Ok(Answer::Refused(refusal)) => refusal.into_error(),
                other => panic!("{method:?}: the service's refusal: {other:?}"),
            };
            assert_eq!(
                (error.code(), error.user_action()),
                (ErrorCode::UpstreamUnavailable, UserAction::Wait),
                "{method:?}"
            );
        }
    }

    /* ---------------------------------------------------------------------- */
    /* Once more, when the service asks for the same request again             */
    /* ---------------------------------------------------------------------- */

    /// What the service answers a request whose object had not answered by the route's deadline,
    /// word for word: `SERVICE_UNAVAILABLE`, the outcome not known, and when to send it again.
    fn unavailable(retry_after_seconds: Option<u64>) -> ServiceHttpAnswer {
        let delay = retry_after_seconds.map_or_else(String::new, |seconds| {
            format!(r#","retryAfterSeconds":{seconds}"#)
        });
        ServiceHttpAnswer {
            status: 503,
            body: format!(
                r#"{{"ok":false,"error":{{"code":"SERVICE_UNAVAILABLE","message":"The mailbox did not finish answering that request, and what became of it is not known. Send it again shortly."{delay}}}}}"#
            )
            .into_bytes(),
        }
    }

    /// A refusal with this status, code and delay.
    fn refusal(status: u16, code: &str, retry_after_seconds: Option<u64>) -> ServiceHttpAnswer {
        let mut error = serde_json::json!({ "code": code, "message": "Refused." });
        if let Some(seconds) = retry_after_seconds {
            error["retryAfterSeconds"] = seconds.into();
        }
        ServiceHttpAnswer {
            status,
            body: serde_json::to_vec(&serde_json::json!({ "ok": false, "error": error }))
                .expect("a refusal"),
        }
    }

    /// What a delivery the mailbox stored is answered.
    fn stored() -> ServiceHttpAnswer {
        ServiceHttpAnswer {
            status: 200,
            body: br#"{"ok":true,"data":{"state":"stored","sequence":"1"}}"#.to_vec(),
        }
    }

    /// A transport that answers each request with the next answer of its script, and the last one
    /// again once the script has run out, and notes when each request reached it.
    struct Script {
        answers: Mutex<std::collections::VecDeque<ServiceHttpAnswer>>,
        sent: Mutex<Vec<(tokio::time::Instant, Vec<u8>)>>,
    }

    impl fmt::Debug for Script {
        /// How many requests it was given. Never one of them.
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter
                .debug_struct("Script")
                .field("requests", &self.requests())
                .finish_non_exhaustive()
        }
    }

    impl Script {
        fn answering(answers: impl IntoIterator<Item = ServiceHttpAnswer>) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers.into_iter().collect()),
                sent: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> usize {
            self.sent.lock().expect("the requests").len()
        }

        /// Each request as it arrived: when, on the test's clock, and its bytes.
        fn sent(&self) -> Vec<(tokio::time::Instant, Vec<u8>)> {
            self.sent.lock().expect("the requests").clone()
        }

        fn take(&self, body: &[u8]) -> ServiceFuture<'static, ServiceHttpAnswer> {
            self.sent
                .lock()
                .expect("the requests")
                .push((tokio::time::Instant::now(), body.to_vec()));
            let mut answers = self.answers.lock().expect("the script");
            let answer = if answers.len() > 1 {
                answers.pop_front()
            } else {
                answers.front().cloned()
            }
            .expect("a script with an answer");
            Box::pin(async move { Ok(answer) })
        }
    }

    impl ServiceHttp for Script {
        fn post_json<'a>(
            &'a self,
            _url: &'a str,
            body: &'a [u8],
            _headers: &'a [ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            self.take(body)
        }

        fn post_bytes<'a>(
            &'a self,
            _url: &'a str,
            body: &'a [u8],
            _headers: &'a [ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            self.take(body)
        }
    }

    /// The credential one sent request carries.
    fn credential_of(body: &[u8]) -> ServiceRequestSignature {
        let request: serde_json::Value = serde_json::from_slice(body).expect("a signed request");
        serde_json::from_value(request["signature"].clone()).expect("a credential")
    }

    /// Sends one request of `method` carrying `body`, signed at `signed_at_ms` or now, as an
    /// adapter of that method does.
    async fn asked(
        http: &Arc<Script>,
        method: Method,
        body: serde_json::Value,
        signed_at_ms: Option<u64>,
    ) -> std::result::Result<Answer, Unanswered> {
        service_over(Arc::clone(http) as Arc<dyn ServiceHttp>)
            .dispatch(
                "/api/a-method",
                method,
                &body,
                256 * 1024,
                signed_at_ms,
                None,
            )
            .await
    }

    /// A request of each kind the service answers as a repeat of itself, as the adapters build it.
    fn safe_requests() -> Vec<(Method, serde_json::Value)> {
        let identity = "0192f6d4-3c1e-7d2a-9b8c-5e4f3a2b1c0d";
        vec![
            (
                Method::MailboxDeliver,
                serde_json::json!({ "recipient_key": "a key" }),
            ),
            (
                Method::MailboxRead,
                serde_json::json!({ "recipient_key": "a key" }),
            ),
            (
                Method::MailboxAcknowledge,
                serde_json::json!({ "through_sequence": "1" }),
            ),
            (
                Method::BackupManifest,
                serde_json::json!({ "fetch": { "archive_id": "an archive" } }),
            ),
            (Method::AuthoritySync, serde_json::json!({ "read": {} })),
            (
                Method::SyncCompareExchange,
                serde_json::json!({ "exchange": { "request_id": identity, "collection_id": "c" } }),
            ),
            (
                Method::SyncCompareExchange,
                serde_json::json!({ "compare": { "collection_id": "c" } }),
            ),
            (
                Method::SyncCompareExchange,
                serde_json::json!({ "status": { "request_id": identity } }),
            ),
        ]
    }

    /// A refusal as a service words one when a budget is short: the usual members, a member this
    /// reader does not know (which a later service may add, and which must not make the refusal
    /// unreadable), and a list of alternatives inside the error object when it names any.
    fn refusal_naming(
        status: u16,
        code: &str,
        retry_after_seconds: u64,
        alternatives: &[&str],
    ) -> ServiceHttpAnswer {
        let mut error = serde_json::json!({
            "code": code,
            "message": "Refused.",
            "retryAfterSeconds": retry_after_seconds,
            "furtherMember": { "of": "a later service" },
        });
        if !alternatives.is_empty() {
            error["alternatives"] = serde_json::json!(alternatives);
        }
        ServiceHttpAnswer {
            status,
            body: serde_json::to_vec(&serde_json::json!({ "ok": false, "error": error }))
                .expect("a refusal"),
        }
    }

    /// What a caller acts on in a refusal: its code, its action, the service's own code and the
    /// delay it named.
    fn acted_on(error: &ClientError) -> (ErrorCode, UserAction, Option<&'static str>, Option<u64>) {
        let ClientError::Refused {
            retry_after_seconds,
            ..
        } = error
        else {
            panic!("a refusal, not {error:?}");
        };
        (
            error.code(),
            error.user_action(),
            error.service_code(),
            *retry_after_seconds,
        )
    }

    /// KR-REQ-17.48: a refusal for a short budget names alternatives inside its error object, beside
    /// its code, its message and its delay. It is read as the same code, the same action and the
    /// same delay as the refusal that names none, for a rate limit and for a service that cannot
    /// answer, and a request goes as many times as it does without them: once, or once more after
    /// a short delay when it is safe to repeat. What a caller does turns on the code and the delay
    /// alone.
    #[tokio::test(start_paused = true)]
    async fn kr_req_17_48_a_refusal_that_names_alternatives_is_read_as_one_that_does_not() {
        let mut requests = safe_requests();
        requests.push((
            Method::AuthoritySync,
            serde_json::json!({ "publish": { "request": {} } }),
        ));
        requests.push((
            Method::SyncCompareExchange,
            serde_json::json!({ "exchange": { "request_id": null } }),
        ));
        for (status, code, expected, once_more_after_short_delays) in [
            (429, "RATE_LIMITED", ErrorCode::RateLimited, false),
            (503, "SERVICE_UNAVAILABLE", ErrorCode::ServiceCapacity, true),
        ] {
            for delay in [2_u64, 60, 3_600, 86_400] {
                for (method, body) in &requests {
                    let mut readings = Vec::new();
                    for alternatives in [
                        &[][..],
                        &["A path of its own.", "A second path of its own."][..],
                    ] {
                        let script =
                            Script::answering([refusal_naming(status, code, delay, alternatives)]);
                        let refused = match asked(&script, *method, body.clone(), None).await {
                            Ok(Answer::Refused(refusal)) => refusal,
                            other => panic!("{status} {code} {method:?} {body}: {other:?}"),
                        };
                        let error = refused.into_error();
                        let named: Vec<String> = error
                            .alternatives()
                            .as_given()
                            .iter()
                            .map(|one| one.as_str().to_owned())
                            .collect();
                        assert_eq!(named, alternatives, "{status} {code}: what it names");
                        readings.push((acted_on(&error), script.requests()));
                    }
                    let case = format!("{status} {code} after {delay} {method:?} {body}");
                    assert_eq!(readings[0], readings[1], "{case}");
                    let ((read, action, service_code, named), sent) = readings[0];
                    assert_eq!(read, expected, "{case}");
                    assert_eq!(action, UserAction::Wait, "{case}");
                    assert_eq!(service_code, Some(code), "{case}");
                    assert_eq!(named, Some(delay), "{case}");
                    let safe = Repeat::of(*method, body) == Repeat::Safe;
                    let again = once_more_after_short_delays && safe && delay <= 10;
                    assert_eq!(sent, if again { 2 } else { 1 }, "{case}: sent");
                }
            }
        }
    }

    /// KR-REQ-17.48: a list of alternatives that is not a list of texts is no reason to refuse to
    /// read what the service decided. The refusal is read as one that names none: the same code,
    /// action and delay, and nothing to show.
    #[tokio::test(start_paused = true)]
    async fn kr_req_17_48_an_alternatives_member_of_another_shape_names_none() {
        for member in [
            serde_json::json!("A path of its own."),
            serde_json::json!({ "first": "A path of its own." }),
            serde_json::json!(["A path of its own.", 7]),
            serde_json::json!(7),
            serde_json::Value::Null,
        ] {
            let body = serde_json::to_vec(&serde_json::json!({
                "ok": false,
                "error": {
                    "code": "SERVICE_UNAVAILABLE",
                    "message": "Refused.",
                    "retryAfterSeconds": 600,
                    "alternatives": member
                }
            }))
            .expect("a refusal");
            let script = Script::answering([ServiceHttpAnswer { status: 503, body }]);
            let refused = match asked(
                &script,
                Method::AuthoritySync,
                serde_json::json!({ "publish": { "request": {} } }),
                None,
            )
            .await
            {
                Ok(Answer::Refused(refusal)) => refusal,
                other => panic!("{member}: {other:?}"),
            };
            let error = refused.into_error();
            assert!(error.alternatives().is_empty(), "{member}");
            assert_eq!(
                acted_on(&error),
                (
                    ErrorCode::ServiceCapacity,
                    UserAction::Wait,
                    Some("SERVICE_UNAVAILABLE"),
                    Some(600)
                ),
                "{member}"
            );
        }
    }

    /// KR-REQ-23.57: a request that is safe to repeat, answered that the service did not finish
    /// answering it and asked to be sent again shortly, goes once more after the delay the service
    /// stated, signed afresh, and the second answer is the answer. A mailbox delivery is one: the
    /// service keys it by its envelope identifier and answers a repeat with the first delivery.
    #[tokio::test(start_paused = true)]
    async fn kr_req_23_57_a_request_safe_to_repeat_goes_once_more_after_the_delay_the_service_stated()
     {
        for (method, body) in safe_requests() {
            let script = Script::answering([unavailable(Some(2)), stored()]);
            match asked(&script, method, body.clone(), None).await {
                Ok(Answer::Data(data)) => assert_eq!(data["state"], "stored", "{method:?} {body}"),
                other => panic!("{method:?} {body}: the second answer: {other:?}"),
            }
            let sent = script.sent();
            assert_eq!(sent.len(), 2, "{method:?} {body}: once more, and once only");
            assert!(
                sent[1].0 - sent[0].0 >= Duration::from_secs(2),
                "{method:?} {body}: after the delay the service stated"
            );
            // Signed afresh: the same body, under a nonce of its own.
            let (first, second) = (credential_of(&sent[0].1), credential_of(&sent[1].1));
            assert_ne!(
                first.payload.nonce, second.payload.nonce,
                "{method:?} {body}"
            );
            assert_eq!(
                first.payload.body_digest, second.payload.body_digest,
                "{method:?} {body}"
            );
        }
    }

    /// KR-REQ-23.57: the second send is the last. Answered the same way again, the request comes
    /// back as that second refusal, with the delay it stated, for the caller to act on.
    #[tokio::test(start_paused = true)]
    async fn kr_req_23_57_a_second_answer_that_the_service_is_unavailable_is_the_answer() {
        let script = Script::answering([unavailable(Some(2)), unavailable(Some(3)), stored()]);
        let refusal = match asked(
            &script,
            Method::MailboxDeliver,
            serde_json::json!({ "recipient_key": "a key" }),
            None,
        )
        .await
        {
            Ok(Answer::Refused(refusal)) => refusal,
            other => panic!("the second refusal: {other:?}"),
        };
        assert_eq!(script.requests(), 2, "never a third send");
        assert_eq!(refusal.code(), Some("SERVICE_UNAVAILABLE"));
        match refusal.into_error() {
            ClientError::Refused {
                error,
                retry_after_seconds,
                ..
            } => {
                assert_eq!(error.code, ErrorCode::ServiceCapacity);
                assert_eq!(retry_after_seconds, Some(3), "the second answer's delay");
            }
            other => panic!("a refusal: {other:?}"),
        }
    }

    /// KR-REQ-23.57: a request that is not safe to repeat is never sent again, whatever the service
    /// asked: each of the authority feed's six changes, any of which sent again could undo a later
    /// one; a settings-sync exchange that names no request identity, which no receipt can settle;
    /// and a deletion.
    #[tokio::test(start_paused = true)]
    async fn kr_req_23_57_a_request_not_safe_to_repeat_is_never_sent_again() {
        for (method, body) in [
            (
                Method::AuthoritySync,
                serde_json::json!({ "publish": { "request": {} } }),
            ),
            (
                Method::AuthoritySync,
                serde_json::json!({ "revise": { "revision": {} } }),
            ),
            (
                Method::AuthoritySync,
                serde_json::json!({ "acknowledge": { "acknowledgement": {} } }),
            ),
            (
                Method::AuthoritySync,
                serde_json::json!({ "reject": { "request_id": "a request", "reason": "no_owner_authority" } }),
            ),
            (
                Method::AuthoritySync,
                serde_json::json!({ "delegate": { "owner_key_ids": [] } }),
            ),
            (
                Method::AuthoritySync,
                serde_json::json!({ "remove": { "host_key_id": "a host" } }),
            ),
            (
                Method::SyncCompareExchange,
                serde_json::json!({ "exchange": { "collection_id": "c", "object_id": "o" } }),
            ),
            (
                Method::SyncCompareExchange,
                serde_json::json!({ "exchange": { "request_id": null, "collection_id": "c" } }),
            ),
            (
                Method::StorageObjectDelete,
                serde_json::json!({ "object_id": "an object" }),
            ),
        ] {
            let script = Script::answering([unavailable(Some(2)), stored()]);
            match asked(&script, method, body.clone(), None).await {
                Ok(Answer::Refused(refusal)) => {
                    assert_eq!(
                        refusal.code(),
                        Some("SERVICE_UNAVAILABLE"),
                        "{method:?} {body}"
                    );
                }
                other => panic!("{method:?} {body}: the first refusal: {other:?}"),
            }
            assert_eq!(script.requests(), 1, "{method:?} {body}: sent once");
        }
    }

    /// KR-REQ-23.57: only the service's own `SERVICE_UNAVAILABLE`, with a delay this client waits
    /// inside a call, asks for the same request again. Every other answer is the answer at once,
    /// even for a request that is safe to repeat: a rate limit, a quota, a fault, a gateway's page,
    /// an unavailable service that states no delay, and one whose delay is longer than a call waits.
    #[tokio::test(start_paused = true)]
    async fn kr_req_23_57_an_answer_that_is_not_the_services_request_to_send_again_is_the_answer() {
        for answer in [
            refusal(429, "RATE_LIMITED", Some(2)),
            refusal(403, "QUOTA_EXHAUSTED", Some(2)),
            refusal(500, "INTERNAL", Some(2)),
            refusal(503, "INTERNAL", Some(2)),
            unavailable(None),
            unavailable(Some(11)),
            ServiceHttpAnswer {
                status: 503,
                body: b"<html><body>Service Unavailable</body></html>".to_vec(),
            },
        ] {
            let script = Script::answering([answer.clone(), stored()]);
            let outcome = asked(
                &script,
                Method::MailboxDeliver,
                serde_json::json!({ "recipient_key": "a key" }),
                None,
            )
            .await;
            assert!(
                !matches!(outcome, Ok(Answer::Data(_))),
                "{} {}: the first answer",
                answer.status,
                String::from_utf8_lossy(&answer.body)
            );
            assert_eq!(
                script.requests(),
                1,
                "{} {}: sent once",
                answer.status,
                String::from_utf8_lossy(&answer.body)
            );
        }
    }

    /// KR-REQ-23.57: an attempt the caller recorded as signed at one instant goes again under that
    /// same instant, so a settings-sync attempt stays inside the window its fence names, and under a
    /// nonce of its own, because the service spends each nonce once.
    #[tokio::test(start_paused = true)]
    async fn kr_req_23_57_a_request_sent_once_more_keeps_the_instant_its_caller_stated() {
        let stated = now_ms() - 1_000;
        let script = Script::answering([unavailable(Some(1)), stored()]);
        let identity = "0192f6d4-3c1e-7d2a-9b8c-5e4f3a2b1c0d";
        let answer = asked(
            &script,
            Method::SyncCompareExchange,
            serde_json::json!({ "exchange": { "request_id": identity, "collection_id": "c" } }),
            Some(stated),
        )
        .await;
        assert!(matches!(answer, Ok(Answer::Data(_))), "{answer:?}");
        let sent = script.sent();
        let (first, second) = (credential_of(&sent[0].1), credential_of(&sent[1].1));
        assert_eq!(first.payload.signed_at_ms, TimestampMs::new(stated));
        assert_eq!(second.payload.signed_at_ms, TimestampMs::new(stated));
        assert_ne!(first.payload.nonce, second.payload.nonce);
    }

    /// KR-REQ-23.57: what may go again is decided for each request, and the same rule decides what
    /// a lost answer means. A gateway's 502 or `INTERNAL` after an authority-feed read is transient,
    /// because a read is a read; after a settings-sync exchange that names no request identity it
    /// is an unknown outcome, because nothing can say whether that write ran.
    #[tokio::test]
    async fn kr_req_23_57_a_lost_answer_means_what_the_request_allows() {
        let page = ServiceHttpAnswer {
            status: 502,
            body: b"<html><body>Bad Gateway</body></html>".to_vec(),
        };
        let internal = refusal(500, "INTERNAL", None);
        for (method, body, expected) in [
            (
                Method::AuthoritySync,
                serde_json::json!({ "read": {} }),
                ErrorCode::UpstreamUnavailable,
            ),
            (
                Method::SyncCompareExchange,
                serde_json::json!({ "exchange": { "collection_id": "c" } }),
                ErrorCode::OutcomeUnknown,
            ),
        ] {
            let script = Script::answering([page.clone()]);
            match asked(&script, method, body.clone(), None).await {
                Err(Unanswered::Sent(error)) => assert_eq!(error.code(), expected, "{body}"),
                other => panic!("{body}: a lost answer: {other:?}"),
            }
            let script = Script::answering([internal.clone()]);
            match asked(&script, method, body.clone(), None).await {
                Ok(Answer::Refused(refusal)) => {
                    assert_eq!(refusal.into_error().code(), expected, "{body}");
                }
                other => panic!("{body}: the service's refusal: {other:?}"),
            }
        }
    }

    /// KR-REQ-23.57: the service's `OUTCOME_UNKNOWN` says that nothing can settle whether the
    /// request took effect, and it is not retryable. It reaches the caller as that outcome, with the
    /// person asked to check whether the request went through, after one send, whatever the request:
    /// the two the service answers with it (an authority-feed change and a settings-sync exchange
    /// that names no request identity) and a request that is safe to repeat. A stated delay, which
    /// the service never sends with it, does not make it one to send again.
    #[tokio::test(start_paused = true)]
    async fn kr_req_23_57_an_unknown_outcome_is_sent_once_and_asks_the_person_to_check_it() {
        for (method, body) in [
            (
                Method::AuthoritySync,
                serde_json::json!({ "publish": { "request": {} } }),
            ),
            (
                Method::SyncCompareExchange,
                serde_json::json!({ "exchange": { "collection_id": "c", "object_id": "o" } }),
            ),
            (
                Method::MailboxDeliver,
                serde_json::json!({ "recipient_key": "a key" }),
            ),
        ] {
            for delay in [None, Some(2)] {
                let script = Script::answering([refusal(504, "OUTCOME_UNKNOWN", delay), stored()]);
                let refused = match asked(&script, method, body.clone(), None).await {
                    Ok(Answer::Refused(refused)) => refused,
                    other => panic!("{method:?} {body}: the refusal: {other:?}"),
                };
                assert_eq!(script.requests(), 1, "{method:?} {body}: sent once");
                assert_eq!(refused.code(), Some("OUTCOME_UNKNOWN"), "{method:?} {body}");
                match refused.into_error() {
                    ClientError::Refused { error, action, .. } => {
                        assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{method:?} {body}");
                        assert_eq!(action, UserAction::CheckTheOutcome, "{method:?} {body}");
                    }
                    other => panic!("{method:?} {body}: a refusal: {other:?}"),
                }
            }
        }
    }

    /// From the moment the transport is given a request, whatever goes wrong may have happened
    /// after the service received it: a transport that fails, and an answer this client cannot
    /// read. A refusal the service named is an answer, sent and answered.
    #[tokio::test]
    async fn a_request_the_transport_was_given_may_have_run_whatever_comes_back() {
        let tokens = Tokens::holding(Some(TOKEN));
        let account = presenting(&tokens);
        for (what, answer, code) in [
            (
                "a transport that failed",
                Err(ErrorCode::UpstreamUnavailable),
                ErrorCode::UpstreamUnavailable,
            ),
            (
                "a fault with no envelope",
                Ok(ServiceHttpAnswer {
                    status: 502,
                    body: b"<html>Bad Gateway</html>".to_vec(),
                }),
                ErrorCode::UpstreamUnavailable,
            ),
            (
                "a success this client cannot read",
                Ok(ServiceHttpAnswer {
                    status: 200,
                    body: b"not an envelope".to_vec(),
                }),
                ErrorCode::OutcomeUnknown,
            ),
        ] {
            let wire = Wire::answering(answer);
            match send(&service(&wire), Some(&account)).await {
                Err(Unanswered::Sent(error)) => assert_eq!(error.code(), code, "{what}"),
                other => panic!("{what} may have run: {other:?}"),
            }
            assert_eq!(wire.requests(), 1, "{what}");
        }

        let wire = Wire::answering(Ok(ServiceHttpAnswer {
            status: 404,
            body: br#"{"ok":false,"error":{"code":"COLLECTION_ABSENT","message":"absent"}}"#
                .to_vec(),
        }));
        match send(&service(&wire), Some(&account)).await {
            Ok(Answer::Refused(refusal)) => assert_eq!(refusal.code(), Some("COLLECTION_ABSENT")),
            other => panic!("a refusal is an answer: {other:?}"),
        }
    }

    /// A token source that holds each caller until the test lets one through, as a refresh in
    /// flight does.
    #[derive(Debug)]
    struct Refreshing {
        through: tokio::sync::Semaphore,
    }

    impl Refreshing {
        fn holding() -> Arc<Self> {
            Arc::new(Self {
                through: tokio::sync::Semaphore::new(0),
            })
        }

        fn let_one_through(&self) {
            self.through.add_permits(1);
        }
    }

    impl AccountTokenSource for Refreshing {
        fn token<'a>(&'a self, _scope: &'a str) -> ServiceFuture<'a, AccountToken> {
            Box::pin(async move {
                self.through
                    .acquire()
                    .await
                    .expect("the source stays open")
                    .forget();
                AccountToken::new(TOKEN)
            })
        }
    }

    /// Whether a request left is decided by the path each call takes, so two calls in flight at
    /// once through one exchange each say their own. One waits for its token, as a refresh makes
    /// it wait, while the other's request leaves and its answer is lost: that one may have run.
    /// Meanwhile the instant the first was to be signed at, inside the service's window when the
    /// call began, falls out of it, and the first is refused here when its token arrives: nothing
    /// of it ever reached the transport.
    #[tokio::test]
    async fn two_calls_in_flight_at_once_each_say_whether_their_own_request_left() {
        let wire = Wire::answering(Err(ErrorCode::UpstreamUnavailable));
        let service = service(&wire);
        let refreshing = Refreshing::holding();
        let waits = AccountAuthorisation::new(
            Arc::clone(&refreshing) as Arc<dyn AccountTokenSource>,
            "backup.write",
        );
        let held = presenting(&Tokens::holding(Some(TOKEN)));
        let signed_at_ms = now_ms() + 1_000 - SERVICE_REQUEST_FRESHNESS_MS;
        assert!(
            now_ms().abs_diff(signed_at_ms) <= SERVICE_REQUEST_FRESHNESS_MS,
            "inside the window when the call begins"
        );
        let document = serde_json::json!({ "note": "a request" });
        let waiting = service.dispatch(
            "/api/sync/exchange",
            Method::SyncCompareExchange,
            &document,
            256 * 1024,
            Some(signed_at_ms),
            Some(&waits),
        );
        let meanwhile = async {
            let lost = send(&service, Some(&held)).await;
            assert_eq!(
                wire.requests(),
                1,
                "the call waiting for its token has sent nothing"
            );
            tokio::time::sleep(std::time::Duration::from_millis(2_000)).await;
            refreshing.let_one_through();
            lost
        };
        let (refused, lost) = tokio::join!(waiting, meanwhile);
        match refused {
            Err(Unanswered::NotSent(error)) => assert_eq!(error.code(), ErrorCode::ClockUntrusted),
            other => panic!("aged out while it waited, and not sent: {other:?}"),
        }
        assert!(matches!(lost, Err(Unanswered::Sent(_))), "{lost:?}");
        assert_eq!(
            wire.requests(),
            1,
            "only the lost request reached the transport"
        );
    }

    /// A caller that does not ask whether its request left gets the error it always got.
    #[test]
    fn an_unanswered_request_is_the_error_it_carries_to_a_caller_that_does_not_ask() {
        for unanswered in [
            Unanswered::NotSent(malformed("refused here")),
            Unanswered::Sent(malformed("refused there")),
        ] {
            let expected = match &unanswered {
                Unanswered::NotSent(error) | Unanswered::Sent(error) => error.to_string(),
            };
            assert_eq!(ClientError::from(unanswered).to_string(), expected);
        }
    }

    #[test]
    fn a_rendering_of_a_second_authorisation_names_its_scope_and_nothing_else() {
        renders_only(
            &presenting(&Tokens::holding(Some(NEVER_RENDERED))),
            r#"AccountAuthorisation{scope:"backup.write",..}"#,
        );
    }

    /* ---------------------------------------------------------------------- */
    /* What a failure says of a request and its answer                          */
    /* ---------------------------------------------------------------------- */

    /// A refusal a service names becomes an error that says the service's message, through the
    /// door kept for words a service writes to be shown to a person, and nothing else its answer
    /// carried: the marker planted in each other member, name and value of the answer in turn is
    /// in no rendering of what comes back. A refusal whose code says more than its words is said in
    /// this program's words, whatever the service wrote.
    #[test]
    fn a_service_refusal_says_its_own_message_and_nothing_else_it_carried() {
        use crate::shown::marker::{
            MARKER, NEUTRAL, assert_unmarked, failure_renderings, json_plantings,
        };

        let refusal = |code: &str, message: &str| {
            serde_json::json!({
                "ok": false,
                "error": {
                    "code": code,
                    "message": message,
                    "retryAfterSeconds": 5,
                    "detail": { "note": "a note", "items": ["an item", 7] },
                },
            })
        };
        let read = |document: &serde_json::Value| {
            answer_of(
                &ServiceHttpAnswer {
                    status: 403,
                    body: serde_json::to_vec(document).expect("an answer"),
                },
                Repeat::Safe,
            )
            .and_then(Answer::data)
            .expect_err("a refusal, or an answer this client cannot read")
        };

        // The neutral control: the code as this client classifies it, the service's message and
        // the delay it asked for.
        assert_eq!(
            read(&refusal("FORBIDDEN", NEUTRAL)).to_string(),
            "PERMISSION_DENIED: neutral-value (retry after 5s)"
        );
        // The negative control: the message is the one member said whole.
        let said = read(&refusal("FORBIDDEN", MARKER)).to_string();
        assert!(said.contains(MARKER), "{said}");

        let mut plantings = 0;
        for planted in json_plantings(&refusal("FORBIDDEN", "the service's own words"), MARKER) {
            if planted.at == "Text at /error/message" {
                continue;
            }
            plantings += 1;
            assert_unmarked(&planted.at, &failure_renderings(read(&planted.input)));
        }
        assert!(plantings > 10, "{plantings} plantings");

        let cutoff = read(&refusal("SIGNED_BEFORE_CUTOFF", MARKER));
        assert!(
            cutoff
                .to_string()
                .starts_with("CLOCK_UNTRUSTED: nothing ran and nothing was recorded"),
            "{cutoff}"
        );
        assert_unmarked(
            "a refusal signed before a cutoff",
            &failure_renderings(cutoff),
        );
    }

    /// A request that went unanswered says why in this program's words, and nothing it carried:
    /// not the account token beside it, not a body whose writer failed, which is said by the kind
    /// of fault, and not a body past its method's bound, which is said by its length. What an
    /// answer this client cannot read held is said by its kind too.
    #[tokio::test]
    async fn an_unanswered_request_says_nothing_of_its_body_or_its_account_token() {
        use crate::shown::marker::{MARKER, NEUTRAL, assert_unmarked, failure_renderings};

        /// A body whose writer fails with the words it is given.
        struct Unwritable(&'static str);

        impl Serialize for Unwritable {
            fn serialize<S: serde::Serializer>(
                &self,
                _serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom(self.0))
            }
        }

        let account = presenting(&Tokens::holding(Some(MARKER)));
        let wire = Wire::data();
        let client = service(&wire);

        for planted in [MARKER, NEUTRAL] {
            // The negative control: the writer's own failure says the words it was given.
            let own = serde_json::to_value(Unwritable(planted)).expect_err("the writer fails");
            assert!(own.to_string().contains(planted), "{own}");
            let refused = client
                .dispatch(
                    "/api/sync/exchange",
                    Method::SyncCompareExchange,
                    &Unwritable(planted),
                    256 * 1024,
                    None,
                    Some(&account),
                )
                .await;
            let Err(Unanswered::NotSent(error)) = refused else {
                panic!("a body its writer cannot write is not sent: {refused:?}");
            };
            // The neutral control: the class of the fault and where it is.
            assert_eq!(
                error.to_string(),
                "INVALID_ARGUMENT: a request could not be written: it is not the shape this client \
                 reads at line 0 column 0"
            );
            assert_unmarked("a body its writer cannot write", &failure_renderings(error));
        }

        let document = serde_json::json!({ "note": MARKER.repeat(8) });
        let refused = client
            .dispatch(
                "/api/sync/exchange",
                Method::SyncCompareExchange,
                &document,
                64,
                None,
                Some(&account),
            )
            .await;
        let Err(Unanswered::NotSent(error)) = refused else {
            panic!("a request past its bound is not sent: {refused:?}");
        };
        let said = error.to_string();
        assert!(
            said.starts_with(
                "INVALID_ARGUMENT: a sync.compare_exchange request is at most 64 bytes and this one \
                 is "
            ),
            "{said}"
        );
        assert_unmarked("a request past its bound", &failure_renderings(error));
        assert_eq!(wire.requests(), 0, "nothing reached the transport");

        for answer in [
            Err(ErrorCode::UpstreamUnavailable),
            Ok(ServiceHttpAnswer {
                status: 200,
                body: MARKER.as_bytes().to_vec(),
            }),
        ] {
            let wire = Wire::answering(answer);
            let unanswered = send(&service(&wire), Some(&account)).await;
            let Err(Unanswered::Sent(error)) = unanswered else {
                panic!("a request the transport was given may have run: {unanswered:?}");
            };
            // The negative control: the token travelled beside the request.
            assert_eq!(
                wire.headers(),
                [vec![(
                    "authorization".to_owned(),
                    format!("Bearer {MARKER}")
                )]]
            );
            assert_unmarked("a request that may have run", &failure_renderings(error));
        }
    }

    /* ---------------------------------------------------------------------- */
    /* A request whose body is content, and an answer that is content          */
    /* ---------------------------------------------------------------------- */

    /// The content a carried request describes, as a storage part would be.
    const CONTENT: &[u8] = &[0x00, 0xff, 0x7b, 0x22, 0x0a, 0xc3, 0x28];

    /// One request carried in a header beside `CONTENT`, signed now.
    async fn carry(
        service: &SignedService,
        account: Option<&AccountAuthorisation>,
    ) -> std::result::Result<Answer, Unanswered> {
        service
            .dispatch_carried(
                "/api/storage/upload/part",
                Method::StorageUploadPart,
                &serde_json::json!({ "note": "a part" }),
                8 * 1024,
                account,
                Carriage::Header {
                    header: "kr-service-request",
                    content: CONTENT,
                },
            )
            .await
    }

    /// A request carried in a header is the same signed request, as unpadded base64url of its
    /// JSON, and the body is the content and nothing else. The account token goes beside it, as it
    /// goes beside every request that presents one, and neither the header nor the body holds it.
    #[tokio::test]
    async fn a_request_carried_in_a_header_travels_beside_its_content_and_its_token() {
        use base64::Engine as _;

        let wire = Wire::data();
        let service = service(&wire);
        let tokens = Tokens::holding(Some(TOKEN));
        let answer = carry(&service, Some(&presenting(&tokens)))
            .await
            .expect("an answer");
        assert!(matches!(answer, Answer::Data(_)), "{answer:?}");

        assert_eq!(wire.contents(), [true], "sent as content");
        assert_eq!(
            wire.bodies(),
            [CONTENT.to_vec()],
            "the content, byte for byte"
        );
        let headers = wire.headers();
        assert_eq!(headers[0].len(), 2, "{:?}", headers[0]);
        assert_eq!(headers[0][0].0, "kr-service-request");
        assert_eq!(
            headers[0][1],
            ("authorization".to_owned(), format!("Bearer {TOKEN}"))
        );
        let document = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&headers[0][0].1)
            .expect("unpadded base64url");
        assert!(
            !String::from_utf8_lossy(&document).contains(TOKEN),
            "the token is never in the signed request"
        );
        let request: serde_json::Value =
            serde_json::from_slice(&document).expect("a signed request");
        assert_eq!(request["body"], serde_json::json!({ "note": "a part" }));
        assert_eq!(
            digest_of(&document),
            canonical_body_digest(&request["body"]).expect("a digest"),
            "the signature covers the document, and not the content beside it"
        );
        assert_eq!(
            request["signature"]["payload"]["method"],
            "storage.upload.part"
        );
    }

    /// The boundary is the same one: a request carried in a header whose token its source will
    /// not give is not sent, and nothing reaches the transport.
    #[tokio::test]
    async fn a_request_carried_in_a_header_is_not_sent_without_its_token() {
        let wire = Wire::data();
        let refused = carry(&service(&wire), Some(&presenting(&Tokens::holding(None))))
            .await
            .expect_err("no token");
        assert!(matches!(refused, Unanswered::NotSent(_)), "{refused:?}");
        assert_eq!(wire.requests(), 0);
    }

    /// A success whose answer is content is the bytes, whatever they are, because nothing here
    /// reads content. A failure is read as the envelope it is, and a success envelope where a
    /// failure status says otherwise is not an answer this client reads.
    #[tokio::test]
    async fn a_success_whose_answer_is_content_comes_back_as_its_bytes() {
        let read = |wire: &Arc<Wire>| {
            let service = service(wire);
            async move {
                service
                    .dispatch_for_content(
                        "/api/storage/object/read",
                        Method::StorageObjectRead,
                        &serde_json::json!({ "note": "a read" }),
                        8 * 1024,
                        None,
                    )
                    .await
            }
        };

        // Bytes that happen to look like an envelope are still the bytes.
        for body in [
            CONTENT.to_vec(),
            br#"{"ok":false,"error":{"code":"FORBIDDEN","message":"no"}}"#.to_vec(),
            Vec::new(),
        ] {
            let wire = Wire::answering(Ok(ServiceHttpAnswer {
                status: 200,
                body: body.clone(),
            }));
            match read(&wire).await {
                Ok(Content::Bytes(bytes)) => assert_eq!(bytes, body),
                other => panic!("the bytes: {other:?}"),
            }
            assert_eq!(wire.contents(), [false], "the request is a document");
        }

        let wire = Wire::answering(Ok(ServiceHttpAnswer {
            status: 404,
            body:
                br#"{"ok":false,"error":{"code":"NOT_FOUND","message":"No such stored object."}}"#
                    .to_vec(),
        }));
        match read(&wire).await {
            Ok(Content::Refused(refusal)) => assert_eq!(refusal.code(), Some("NOT_FOUND")),
            other => panic!("a refusal: {other:?}"),
        }

        for (status, body, code) in [
            (
                404,
                br#"{"ok":true,"data":{"note":"x"}}"#.to_vec(),
                ErrorCode::HostNotConfigured,
            ),
            (
                502,
                b"<html>Bad Gateway</html>".to_vec(),
                ErrorCode::UpstreamUnavailable,
            ),
        ] {
            let wire = Wire::answering(Ok(ServiceHttpAnswer { status, body }));
            match read(&wire).await {
                Err(Unanswered::Sent(error)) => assert_eq!(error.code(), code, "{status}"),
                other => panic!("not an answer this client reads: {other:?}"),
            }
        }
    }

    #[test]
    fn a_rendering_of_content_carries_its_length_and_never_its_bytes() {
        renders_only(
            &Content::Bytes(NEVER_RENDERED.as_bytes().to_vec()),
            &format!("Bytes{{length:{}}}", NEVER_RENDERED.len()),
        );
    }

    /// The storage and backup services' own refusals say what a person does. A collection deleted
    /// from the account console takes nothing again, whoever asks, which a new collection is the
    /// way round: a change of configuration, and never an update. A service with no room for the
    /// request now is a capacity to wait for, with the delay it named.
    #[test]
    fn a_storage_refusal_says_what_a_person_does_about_it() {
        for (status, code, message, expected, action) in [
            (
                410,
                "COLLECTION_DELETED",
                "That backup collection was deleted from the account console. Enrol a new collection to back up again.",
                ErrorCode::PermissionDenied,
                UserAction::FixConfiguration,
            ),
            (
                503,
                "SERVICE_UNAVAILABLE",
                "This service has no room for that part at the moment. Send it again shortly.",
                ErrorCode::ServiceCapacity,
                UserAction::Wait,
            ),
        ] {
            let error = answer_of(
                &ServiceHttpAnswer {
                    status,
                    body: serde_json::to_vec(&serde_json::json!({
                        "ok": false,
                        "error": { "code": code, "message": message, "retryAfterSeconds": 2 },
                    }))
                    .expect("a refusal"),
                },
                Repeat::Safe,
            )
            .and_then(Answer::data)
            .expect_err("a refusal");
            assert_eq!(error.code(), expected, "{code}");
            assert_eq!(error.user_action(), action, "{code}");
            assert!(error.to_string().contains(message), "{error}");
            let ClientError::Refused {
                retry_after_seconds,
                ..
            } = error
            else {
                panic!("a refusal the service named: {error:?}");
            };
            assert_eq!(retry_after_seconds, Some(2));
        }
    }

    /// A refusal as its service sent it, with `code` as the code it names.
    fn refused_with(code: &str, status: u16) -> ServiceHttpAnswer {
        let body =
            serde_json::json!({ "ok": false, "error": { "code": code, "message": "refused" } });
        ServiceHttpAnswer {
            status,
            body: serde_json::to_vec(&body).expect("a body"),
        }
    }

    /// A refusal's code is said when the service's contract names it and is replaced otherwise,
    /// so a code the service or something in front of it wrote is never rendered. Planted as the
    /// code in each spelling a code could carry it, the marker is in neither `Debug` form of the
    /// refusal, of the answer it arrived in or of the content it refused, and the refusal keeps no
    /// code at all; the error it becomes is classified by its status alone.
    #[test]
    fn a_refusal_code_the_contract_does_not_name_is_never_rendered() {
        use crate::shown::marker::{assert_unmarked, debug_renderings, planted_spellings};

        for planted in planted_spellings() {
            let answer = refused_with(&planted, 418);
            let Ok(Answer::Refused(refusal)) = answer_of(&answer, Repeat::Safe) else {
                panic!("a refusal");
            };
            assert_eq!(refusal.code(), None);
            renders_only(
                &refusal,
                r#"Refusal{code:"[acodethisclientdoesnotknow]",status:418,..}"#,
            );
            let mut renderings = debug_renderings(&refusal);
            let Ok(content) = content_of(refused_with(&planted, 418), Repeat::Safe) else {
                panic!("a refusal of content");
            };
            renderings.extend(debug_renderings(&content));
            let answered = answer_of(&answer, Repeat::Safe).expect("a refusal");
            renderings.extend(debug_renderings(&answered));
            assert_unmarked(&planted, &renderings);
            assert_eq!(refusal.into_error().code(), ErrorCode::InvalidArgument);
        }
    }

    /// The neutral control: a code the contract names is said as itself, in every rendering the
    /// refusal has.
    #[test]
    fn a_refusal_code_the_contract_names_is_said_as_itself() {
        let answer = refused_with("FORBIDDEN", 403);
        let Ok(Answer::Refused(refusal)) = answer_of(&answer, Repeat::Safe) else {
            panic!("a refusal");
        };
        assert_eq!(refusal.code(), Some("FORBIDDEN"));
        renders_only(&refusal, r#"Refusal{code:"FORBIDDEN",status:403,..}"#);
        renders_only(
            &answer_of(&answer, Repeat::Safe).expect("a refusal"),
            r#"Refused(Refusal{code:"FORBIDDEN",status:403,..})"#,
        );
        renders_only(
            &content_of(refused_with("FORBIDDEN", 403), Repeat::Safe).expect("a refusal"),
            r#"Refused(Refusal{code:"FORBIDDEN",status:403,..})"#,
        );
    }

    /// The exchange names its gateway and the kind of key that signs, and nothing else.
    #[test]
    fn a_signed_service_renders_its_gateway_and_its_signer() {
        let wire = Wire::answering(Err(ErrorCode::UpstreamUnavailable));
        renders_only(
            &service(&wire),
            r#"SignedService{gateway_origin:GatewayOrigin("https://reach.kala.to"),signer:Installation,..}"#,
        );
    }

    /// A transport whose every request ends the way the service client ends one that a proxy's
    /// login stopped before anything was written.
    struct Stopped(Box<dyn Fn() -> ClientError + Send + Sync>);

    impl fmt::Debug for Stopped {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("Stopped")
        }
    }

    impl ServiceHttp for Stopped {
        fn post_json<'a>(
            &'a self,
            _url: &'a str,
            _body: &'a [u8],
            _headers: &'a [crate::services::ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            let failure = (self.0)();
            Box::pin(async move { Err(failure) })
        }

        fn post_bytes<'a>(
            &'a self,
            _url: &'a str,
            _body: &'a [u8],
            _headers: &'a [crate::services::ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            let failure = (self.0)();
            Box::pin(async move { Err(failure) })
        }
    }

    /// KR-REQ-10.02: a signed request that a proxy's login stopped is not sent, for every kind of
    /// stop, and a transport failure of any other sort is a request that may have been.
    #[tokio::test]
    async fn a_request_a_proxy_login_stopped_is_unanswered_and_not_sent() {
        use kr_transport::proxy::ProxyLoginKind;

        let dispatch = |http: Arc<dyn ServiceHttp>| async move {
            service_over(http)
                .dispatch(
                    "/api/a-method",
                    Method::MailboxDeliver,
                    &serde_json::json!({ "recipient_key": "a key" }),
                    256 * 1024,
                    None,
                    None,
                )
                .await
        };
        for kind in [
            ProxyLoginKind::Needed,
            ProxyLoginKind::Refused,
            ProxyLoginKind::Unsupported,
            ProxyLoginKind::ClearTextTarget,
        ] {
            let answer = dispatch(Arc::new(Stopped(Box::new(move || {
                ClientError::ProxyLogin(kind)
            }))))
            .await;
            assert!(
                matches!(&answer, Err(Unanswered::NotSent(ClientError::ProxyLogin(seen))) if *seen == kind),
                "{kind:?}"
            );
        }
        let control = dispatch(Arc::new(Stopped(Box::new(|| {
            ClientError::Transport(kr_transport::TransportError::Bind("a failure".to_owned()))
        }))))
        .await;
        assert!(matches!(control, Err(Unanswered::Sent(_))));
    }
}
