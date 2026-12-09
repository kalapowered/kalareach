//! The KalaReach wire contract.
//!
//! Rust is canonical. Every wire type lives here as a serde type; the JSON Schema in
//! `packages/protocol/schema/` and the TypeScript package are generated from these types and
//! checked in continuous integration, so the two languages cannot drift.
//!
//! # Two representations, one contract
//!
//! Each type has one canonical wire form and one JSON form:
//!
//! * The wire form is KR-CBOR-1 (see the `kr-cbor` crate). Identifiers are 16-byte strings,
//!   counters are unsigned 64-bit integers, timestamps are integer UTC milliseconds and text is
//!   valid UTF-8. Signatures and digests always cover these bytes.
//! * The JSON form is the managed HTTP representation. Identifiers are hyphenated text, opaque
//!   bytes are unpadded base64url and counters are decimal strings so a JavaScript consumer cannot
//!   lose precision. Nothing is ever signed from JSON.
//!
//! [`scalars`] implements both forms; every other module builds on them.
//!
//! # Modules
//!
//! | Module | What it holds |
//! | --- | --- |
//! | [`scalars`] | Identifier, counter, timestamp and byte-string scalars, and `Nullable` |
//! | [`ids`] | One type per identifier in the identity and object model |
//! | [`rights`] | The closed action-right vocabulary |
//! | [`actor`] | The host-constructed verified actor envelope and its ingress classes |
//! | [`grant`] | Grants, selectors, history scope, expiry and the delegation rule |
//! | [`authority`] | The authority vocabulary every method entry is written in |
//! | [`method`] | The method registry: one exhaustive entry per method, and the deny rule |
//! | [`envelope`] | Request, mutation, response and notification envelopes |
//! | [`extension`] | Extensions, negotiated by identifier and schema hash |
//! | [`receipt`] | Receipt states and the transition contract |
//! | [`action`] | Observation evidence, the revocation barrier's report and the host time contract |
//! | [`agent`] | The agent-state reads, the five agent mutations and the plugin action call |
//! | [`broker`] | Broker grants, decoding trust, action tokens, launch profiles and the capability map |
//! | [`gateway`] | The native proxy contract: declarative and rich method tables, pending arbitration and volatile-native mode |
//! | [`relay`] | Relay leases, consumption receipts and relay instance registration |
//! | [`error`] | Error codes, retry categories and the error object |
//! | [`frame`] | Stream headers and the length-delimited frame codec |
//! | [`hello`] | Version negotiation and the `kr-connect/1` proof transcript |
//! | [`pairing`] | Pairing contexts, bundles, transcripts, QR payloads and owner confirmation |
//! | [`preauth`] | What an unpaired connection may send on the bounded pairing surface |
//! | [`invitation`] | The issuing owner's pairing methods, the rendezvous relay payload and the pairing security event |
//! | [`rendezvous`] | The rendezvous room's frames, and the codec of the pairing messages it relays |
//! | [`confirmation`] | Requesting, listing and answering an owner confirmation |
//! | [`mailbox`] | Stored mailbox envelopes and their size buckets |
//! | [`metrics`] | The metrics a host reports about itself, their closed labels, the vector both repositories hold their declaration to and the recorder that counts them |
//! | [`service`] | The credential every managed-service method authenticates with |
//! | [`push`] | Push registration, sender authorisation and delivery |
//! | [`delivery`] | The credential an external notification destination sends with |
//! | [`archive`] | Backup key wraps, manifests, descriptors and recovery material |
//! | [`collection_keys`] | A synchronised collection's key record: its members, its epoch and each member's key wrap |
//! | [`account`] | Membership leases and the organisation policy-signing authority chain |
//! | [`catalogue`] | The plugin catalogue and plugin method groups: enrolments, installations and what a package may do |
//! | [`desktop`] | The desktop execution context, capability evidence and the power setting |
//! | [`digest`] | The mutation payload digest |
//! | [`project`] | Project repositories, workspaces, inclusion previews and repository operations |
//! | [`changeset`] | Immutable change-set versions, materialisations and the diff apply contract |
//! | [`agent_programs`] | The search path a host looks for agent programs on, and what the look found |
//! | [`launch_commands`] | The launch commands a host saves, and the three methods that list, save and remove them |
//! | [`limits`] | Protocol defaults |
//! | [`ordering`] | Which requests on a connection a keystroke goes ahead of, and the order that reading ahead keeps |
//! | [`local`] | The local IPC handshake and the control-stream message union |
//! | [`machine`] | Machine groups: the group an environment records, and the steps that change it |
//! | [`identity`] | Boot, process-start and worker-profile identities |
//! | [`offer`] | A file offered to the owner's phone: its figures, its methods, the daemon's three calls to a worker and the cleaned name |
//! | [`question`] | Agent questions, their answers, alerts and the caller token |
//! | [`session`] | The session lifecycle, closure records and the session method group |
//! | [`sharing`] | Roles, invitation previews, the notices a grant carries and the sharing method group |
//! | [`skill`] | Contact-skill installation: agents, scopes and the exact change manifest |
//! | [`attachment`] | Attachments, geometry ownership and the attachment method group |
//! | [`attention`] | The attention inbox, review acknowledgements and the changed-since-last-visit view |
//! | [`attention_rule`] | The attention rule set, each rule's escalation ladder and its de-duplication window |
//! | [`input`] | The single input lease and the input method group |
//! | [`root`] | The trusted root integration: the editor fence, its events and the launch transaction |
//! | [`recovery`] | Subscriptions, snapshots, history pages and resynchronisation |
//! | [`semantic`] | The semantic snapshot's bounds and the continuation that stands where they stop |
//! | [`hostinfo`] | Host and environment reads, and read-only diagnostics |
//! | [`privacy`] | Privacy mode: its switch, its report and the generation each worker is told |
//! | [`worker`] | Worker descriptors, the startup rendezvous, the verify challenge and the generation token |
//! | [`update`] | Host updates: what a release is, compatibility levels and the control daemon's handover |
//! | [`schema`] | Deterministic JSON Schema and method-table generation |
//! | [`vectors`] | The cross-language vectors under `fixtures/service` and `fixtures/push` |
//! | [`wire`] | Reading a message: byte rules, then its schema, then its type |
//! | [`voice`] | The five voice method shapes, the voice grant's vocabulary and the voice confirmation |
//!
//! # What this crate does not do
//!
//! It carries no transport, no cryptography and no storage. It defines the types those layers
//! exchange, the rules a receiver can check without any of them, and the digests they sign.
//!
//! # Example
//!
//! ```
//! use kr_protocol::actor::ActorIngress;
//! use kr_protocol::authority::{AuthorityDecision, DenialReason, EffectClass};
//! use kr_protocol::method::{MethodVersion, decide};
//!
//! // A listed method resolves to its exhaustive authority entry.
//! let decision = decide("session.read", MethodVersion::V1, ActorIngress::PairedDevice);
//! let AuthorityDecision::Listed(entry) = decision else {
//!     unreachable!("session.read is listed");
//! };
//! assert_eq!(entry.effect, EffectClass::Read);
//!
//! // Anything unlisted is denied, and private IPC methods are unreachable from the network.
//! assert_eq!(
//!     decide("host.shutdown", MethodVersion::V1, ActorIngress::PairedDevice),
//!     AuthorityDecision::Denied(DenialReason::UnlistedMethod)
//! );
//! assert_eq!(
//!     decide("root.editor.enter", MethodVersion::V1, ActorIngress::PairedDevice),
//!     AuthorityDecision::Denied(DenialReason::ForbiddenIngress {
//!         ingress: ActorIngress::PairedDevice
//!     })
//! );
//! ```

pub mod account;
pub mod action;
pub mod actor;
pub mod admission;
pub mod agent;
pub mod agent_programs;
pub mod archive;
pub mod attachment;
pub mod attention;
pub mod attention_rule;
pub mod authority;
pub mod automation;
pub mod backup_bundle;
pub mod backup_checkpoint;
pub mod backup_read;
pub mod backup_setup;
pub mod broker;
pub mod capability;
pub mod catalogue;
pub mod changeset;
pub mod collection_keys;
pub mod confirmation;
pub mod delivery;
pub mod describe;
pub mod desktop;
pub mod digest;
pub mod envelope;
pub mod error;
pub mod extension;
pub mod frame;
pub mod gateway;
pub mod glance;
pub mod grant;
pub mod hello;
pub mod host_account;
pub mod hostinfo;
pub mod identity;
pub mod ids;
pub mod input;
pub mod insertion;
pub mod invitation;
pub mod launch_commands;
pub mod limits;
pub mod local;
pub mod machine;
pub mod mailbox;
pub mod method;
pub mod metrics;
pub mod network_proxy;
pub mod numbering;
pub mod offer;
pub mod ordering;
pub mod organisation;
pub mod pairing;
pub mod paste;
pub mod preauth;
pub mod privacy;
pub mod project;
pub mod projection;
pub mod push;
pub mod question;
pub mod receipt;
pub mod recovery;
pub mod relay;
pub mod rendezvous;
pub mod retained;
pub mod rights;
pub mod root;
pub mod scalars;
pub mod schema;
pub mod semantic;
pub mod service;
pub mod session;
pub mod session_command_result;
pub mod session_external;
pub mod session_processes;
pub mod sharing;
pub mod signal;
pub mod skill;
pub mod sync;
pub mod test_report;
pub mod transfer;
pub mod update;
pub mod vectors;
pub mod voice;
pub mod voice_credential;
pub mod voice_host;
pub mod wire;
pub mod worker;
pub mod worker_surface;
