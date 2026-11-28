//! The two views of the document's seven service sections that a daemon holds.
//!
//! [`Declared`] is what the configuration document says, whatever the route allows. It is what
//! every decision about stored state reads: whether a removal the authority feed answered still
//! stands, whether the lease record was kept for this relay and key. [`Served`] is what the daemon
//! starts: the same sections while the route is open, and empty ones while it is closed, so that
//! no service is built and nothing is sent. They are two types so that a function that must see
//! the document, as the two stored-state steps must, cannot be handed the view that a closed route
//! empties: there is no conversion from one to the other and no trait that accepts both.

use std::sync::LazyLock;

use kr_protocol::hostinfo::configuration::{
    AuthoritySelection, MailboxSelection, NetworkSelection, OwnVoiceSelection, RelaySelection,
    StorageSelection, VoiceSelection,
};

/// The seven sections as the configuration document says them, and as the default for a document
/// this host cannot use.
#[derive(Clone, Debug, Default)]
pub struct Declared {
    /// The network section this daemon joined, or did not join, the network under.
    pub network: NetworkSelection,
    /// The voice broker this daemon starts its paired devices' calls at.
    pub voice: VoiceSelection,
    /// The provider whose account this daemon runs its own voice calls on.
    pub own_voice: OwnVoiceSelection,
    /// The managed storage service this daemon uploads its backups to.
    pub storage: StorageSelection,
    /// The authority feed this daemon reads its remote revocations from.
    pub authority: AuthoritySelection,
    /// The mailbox service this daemon places the encrypted objects of its notifications in.
    pub mailbox: MailboxSelection,
    /// The relay lease service this daemon keeps a lease with for each paired device.
    pub relay: RelaySelection,
}

/// The sections of a closed route: none of them selects anything.
static NOTHING: LazyLock<Declared> = LazyLock::new(Declared::default);

/// The sections this daemon serves: those of [`Declared`] while its route is open, and the empty
/// ones while it is closed.
///
/// A service start takes this. The two stored-state steps take [`Declared`], which this is not.
#[derive(Clone, Copy)]
pub struct Served<'a> {
    /// The network section the endpoint is built from.
    pub network: &'a NetworkSelection,
    /// The voice broker the voice module tells devices.
    pub voice: &'a VoiceSelection,
    /// The provider the host's own voice calls run on.
    pub own_voice: &'a OwnVoiceSelection,
    /// The managed storage service the backups go to.
    pub storage: &'a StorageSelection,
    /// The authority feed the host reads.
    pub authority: &'a AuthoritySelection,
    /// The mailbox service the notifications are placed in.
    pub mailbox: &'a MailboxSelection,
    /// The relay lease service the host leases from.
    pub relay: &'a RelaySelection,
}

impl<'a> Served<'a> {
    /// The sections served over `declared`: its own when the route is open, none when it is
    /// closed.
    #[must_use]
    pub fn over(declared: &'a Declared, route_closed: bool) -> Self {
        let sections: &'a Declared = if route_closed { &NOTHING } else { declared };
        Self {
            network: &sections.network,
            voice: &sections.voice,
            own_voice: &sections.own_voice,
            storage: &sections.storage,
            authority: &sections.authority,
            mailbox: &sections.mailbox,
            relay: &sections.relay,
        }
    }
}
