//! The computers an account lists.
//!
//! A person's account keeps a list of the computers that signed in to it, which every application
//! of the account can read and a host adds itself to. The list is a directory a service keeps, and
//! the service is not trusted: nothing here is evidence that a device may reach a computer, and no
//! other module reads an entry as one. An answer that is not exactly what this module reads is
//! refused whole ([`wire`] holds every form and bound), and no entry of it is shown.

mod wire;

use std::fmt;
use std::sync::Arc;

use kr_protocol::error::ErrorCode;
use kr_protocol::scalars::{AuthorisationKey, EndpointKey};

use super::ServiceFuture;
use super::account::AccountToken;
use super::relay::ManagedRelayLeaseService;
use crate::error::{ClientError, Result};
use crate::shown::Said;

pub use wire::{MAX_MACHINES, PUBLISH_DOMAIN, PUBLISH_METHOD};

/// The identifier the service gave one entry of the list, which is what a remove names. It is
/// made again whenever the entry's host signs in again, so an old one never removes a later entry.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ListingId(String);

impl ListingId {
    /// The text the service wrote; the readers of this module have checked its form.
    fn from_text(text: &str) -> Self {
        Self(text.to_owned())
    }

    /// The identifier as the service writes it.
    #[must_use]
    pub const fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for ListingId {
    /// Nothing: the identifier is text the service wrote, and a rendering does not repeat it.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("ListingId").finish_non_exhaustive()
    }
}

/// One computer the account lists, as the service says it.
///
/// Nothing in it is checked against anything the service did not say: the keys are the service's
/// word for which computer this is, and it is a display aid until a pairing this device holds
/// matches both of them.
#[derive(Clone, PartialEq, Eq)]
pub struct Machine {
    /// What a remove names.
    pub listing_id: ListingId,
    /// The computer's authorisation key.
    pub host_key: AuthorisationKey,
    /// The computer's endpoint.
    pub endpoint_id: EndpointKey,
    /// The computer's platform as a word of 1 to 16 characters of `a-z`, `0-9`, `_` and `-`.
    pub os: String,
    /// When the entry was made, in UTC milliseconds by the service's clock.
    pub listed_at_ms: u64,
}

impl fmt::Debug for Machine {
    /// The time alone: the identifier, the keys and the platform word are text the service wrote,
    /// and a rendering does not repeat them.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Machine")
            .field("listed_at_ms", &self.listed_at_ms)
            .finish_non_exhaustive()
    }
}

/// What the service answered to a read of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineList {
    /// At most [`MAX_MACHINES`] entries, in the order the service gave them, none naming one host
    /// key or one identifier twice.
    pub machines: Vec<Machine>,
    /// When the service read the list, in UTC milliseconds by its clock.
    pub read_at_ms: u64,
}

/// A host's entry to publish.
#[derive(Clone, PartialEq, Eq)]
pub struct PublishRequest {
    account_id: String,
    endpoint_id: EndpointKey,
    os: String,
}

impl PublishRequest {
    /// The entry of the host whose endpoint is `endpoint_id`, on the platform `os`, for the
    /// account `account_id` as the account system names it.
    ///
    /// # Errors
    ///
    /// Returns an error when `account_id` is empty or `os` is not 1 to 16 characters of `a-z`,
    /// `0-9`, `_` and `-`.
    pub fn new(account_id: &str, endpoint_id: EndpointKey, os: &str) -> Result<Self> {
        if account_id.is_empty() || !wire::is_os(os) {
            return Err(ClientError::refusal(
                kr_protocol::error::ErrorCode::InvalidArgument,
                crate::shown::Shown::said("a computer's entry names no account or no platform"),
            ));
        }
        Ok(Self {
            account_id: account_id.to_owned(),
            endpoint_id,
            os: os.to_owned(),
        })
    }

    const fn account_id(&self) -> &str {
        self.account_id.as_str()
    }

    const fn endpoint_id(&self) -> EndpointKey {
        self.endpoint_id
    }

    const fn os(&self) -> &str {
        self.os.as_str()
    }
}

impl fmt::Debug for PublishRequest {
    /// Nothing: the account's identifier is in it, and a rendering does not repeat it.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PublishRequest")
            .finish_non_exhaustive()
    }
}

/// What a publish came to, in the three words the service has for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishState {
    /// The service answers `listed`. That is the service's word about the entry of the endpoint
    /// that the publish named, and it does not prove that the entry of this publish's own sign-in
    /// stands: a publish that a later sign-in has superseded can be answered `listed` and change
    /// nothing. A read of the list shows what is listed, and even that is only the service's word.
    Listed,
    /// The account lists as many computers as it keeps, and the host's is not among them.
    Full,
    /// The person removed this host's entry, and a removed entry is not made again by this
    /// sign-in.
    Removed,
}

/// The scopes a service offers, as its metadata names them.
///
/// A scope joins a request only where this names it: a service that has not been given a scope
/// refuses a request that asks for it, so the sign-in of an older service is whole without it.
#[derive(Clone, PartialEq, Eq)]
pub struct OfferedScopes(Vec<String>);

impl OfferedScopes {
    /// Reads the service's metadata document. The whole document is refused when anything the
    /// reader takes from it breaks a rule; a caller then asks for no scope that is optional.
    ///
    /// # Errors
    ///
    /// Returns an error when the text is not a JSON document that names a list of at most 64
    /// scopes of 1 to 64 printable ASCII characters without a space, none repeated, or when it
    /// names one member twice.
    pub fn from_metadata(document: &[u8]) -> Result<Self> {
        let value: serde_json::Value = super::json::read(document).map_err(|fault| {
            wire::unread(
                wire::Kind::Read,
                200,
                crate::shown!(
                    "the service's metadata is not one this client reads: {}",
                    fault
                ),
            )
        })?;
        wire::read_offered(&value).map(Self)
    }

    /// Whether the service names `scope`.
    #[must_use]
    pub fn offers(&self, scope: &str) -> bool {
        self.0.iter().any(|offered| offered == scope)
    }
}

impl fmt::Debug for OfferedScopes {
    /// How many: a scope is text the service wrote.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OfferedScopes")
            .field("count", &self.0.len())
            .finish()
    }
}

/// The entries of a read of the account's computers, with the sign-in that read them.
#[derive(Clone, PartialEq, Eq)]
pub struct ListedMachines {
    /// The sign-in the list was read with, as [`super::account::AccountStatus::SignedIn`] names it.
    /// A caller that acts on an entry of this list gives this generation with the entry, so that
    /// the act can refuse when the sign-in is no longer the one that read the list.
    pub generation: String,
    /// The list.
    pub list: MachineList,
}

impl fmt::Debug for ListedMachines {
    /// The list: the sign-in's name is left out, as the status that gives it leaves it out.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ListedMachines")
            .field("list", &self.list)
            .finish_non_exhaustive()
    }
}

/// What a read of the account's computers came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachinesRead {
    /// The service's list.
    Listed(ListedMachines),
    /// This sign-in was not granted the scope that lists the computers.
    NoScope,
    /// The scopes the caller holds as offered do not name the scope that lists the computers. That
    /// is a statement about those scopes, not about the service: a caller whose read of the
    /// service's metadata failed holds no scopes at all, and must show a failure (try again) and
    /// not "this service lists no computers".
    NotOffered,
}

/// The routes that keep an account's list of computers.
///
/// Every request carries the account's token for the scope the route needs; a publish also carries
/// the host's own signature.
pub trait MachineService: Send + Sync + fmt::Debug {
    /// Reads the list. The token is for the list scope.
    fn list<'a>(&'a self, access: &'a AccountToken) -> ServiceFuture<'a, MachineList>;

    /// Adds the host's entry, or says why it is not there. The token is for the publish scope.
    ///
    /// An error can be an unknown outcome: the service may have added the entry before its answer
    /// was lost, could not be read, or said that it could not tell. The action is then to check the
    /// outcome (read the list), and the publish is never sent again at once. An error that says the
    /// service is not available now is safe to wait on: a repeated publish writes the same entry
    /// again, so it changes nothing that the first did not.
    fn publish<'a>(
        &'a self,
        access: &'a AccountToken,
        request: &'a PublishRequest,
    ) -> ServiceFuture<'a, PublishState>;

    /// Removes an entry. The token is for the list scope. A listing already gone is a success.
    ///
    /// An error can be an unknown outcome: the service may have removed the entry before its answer
    /// was lost, could not be read, or said that it could not tell. The action is then to check the
    /// outcome (read the list), and the remove is never sent again at once. An error that says the
    /// service is not available now is safe to wait on: a repeated remove finishes what the first
    /// began, and a listing that is already gone is a success.
    fn remove<'a>(
        &'a self,
        access: &'a AccountToken,
        listing: &'a ListingId,
    ) -> ServiceFuture<'a, ()>;
}

/// The managed service's routes, reached through the relay client: the same origin, transport and
/// host signer.
#[derive(Clone)]
pub struct ManagedMachineService {
    relay: Arc<ManagedRelayLeaseService>,
}

crate::debug_fields!(ManagedMachineService { relay });

impl ManagedMachineService {
    /// The routes of the service `relay` addresses.
    #[must_use]
    pub const fn new(relay: Arc<ManagedRelayLeaseService>) -> Self {
        Self { relay }
    }
}

/// What a failed exchange of a read says to a caller: the service is not available now.
///
/// A read changes nothing, so an exchange that ended with no answer, or none that could be read,
/// leaves nothing undone: the transport's own class for that, an unknown outcome, is the class of a
/// publish and of a remove alone. A failure of another class (an address that did not resolve, a
/// request this client would not send) keeps its class.
pub(crate) fn read_failed(error: ClientError) -> ClientError {
    if error.code() == ErrorCode::OutcomeUnknown {
        ClientError::refusal(
            ErrorCode::UpstreamUnavailable,
            crate::shown!("the service could not be read: {}", error.said()),
        )
    } else {
        error
    }
}

impl MachineService for ManagedMachineService {
    fn list<'a>(&'a self, access: &'a AccountToken) -> ServiceFuture<'a, MachineList> {
        Box::pin(async move {
            let answer = self
                .relay
                .read_as_account(wire::LIST_PATH, access)
                .await
                .map_err(read_failed)?;
            wire::read_list(&wire::read_envelope(&answer, wire::Kind::Read)?)
        })
    }

    fn publish<'a>(
        &'a self,
        access: &'a AccountToken,
        request: &'a PublishRequest,
    ) -> ServiceFuture<'a, PublishState> {
        Box::pin(async move {
            let body = wire::PublishBody::of(request);
            let signing_input = body.signing_input()?;
            let answer = self
                .relay
                .post_signed(
                    wire::PUBLISH_PATH,
                    wire::PUBLISH_METHOD,
                    body,
                    signing_input,
                    Some(access),
                )
                .await?;
            wire::read_publish(&wire::read_envelope(&answer, wire::Kind::Change)?)
        })
    }

    fn remove<'a>(
        &'a self,
        access: &'a AccountToken,
        listing: &'a ListingId,
    ) -> ServiceFuture<'a, ()> {
        Box::pin(async move {
            let answer = self
                .relay
                .post_as_account(wire::REMOVE_PATH, &wire::RemoveBody::of(listing), access)
                .await?;
            wire::read_remove(&wire::read_envelope(&answer, wire::Kind::Change)?)
        })
    }
}
