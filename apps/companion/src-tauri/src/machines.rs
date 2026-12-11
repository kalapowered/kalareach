//! The computers the account lists, as this application reads them.
//!
//! The account service is not trusted to say which computers a person may reach. A listed row is
//! information for the person and never a way to a computer: it adds no invitation, code, key,
//! address or approval, and no row reaches pairing, a grant, a connection or an owner action. This
//! module is the native side's guard over a list that the client library has read: what it keeps,
//! what it drops, and which kept rows are the ones this device is already paired with. What the
//! page is told of a row holds no key and nothing it could build a request from.

use std::collections::HashSet;
use std::fmt;

use kr_client::pairing::paired::PairedHost;
use kr_client::services::machines::{ListingId, MAX_MACHINES, MachineList};
use kr_protocol::scalars::{AuthorisationKey, EndpointKey};

use crate::device::hosts::mark_of;

/// The longest word a listed row may give for its platform.
const MAX_PLATFORM_WORD: usize = 16;

/// What the page is told of a platform no word of the closed map names.
pub const UNKNOWN_PLATFORM: &str = "Computer";

/// What a pairing this device holds is compared with a listed row by: the host's authorisation key
/// and the host's endpoint. Nothing else of a pairing is read here.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Pairing {
    host_key: AuthorisationKey,
    endpoint: EndpointKey,
}

impl Pairing {
    /// The pairing whose host has the key `host_key` and the endpoint `endpoint`.
    #[must_use]
    pub const fn new(host_key: AuthorisationKey, endpoint: EndpointKey) -> Self {
        Self { host_key, endpoint }
    }

    /// The two names of the pairing `host`.
    #[must_use]
    pub const fn of(host: &PairedHost) -> Self {
        Self::new(host.host_keys.authorisation, host.host_endpoint_id)
    }
}

impl fmt::Debug for Pairing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Pairing").finish_non_exhaustive()
    }
}

/// A row of a list that passed the guard. The key and the listing identifier stay on the native
/// side: the page is never given them.
#[derive(Clone, PartialEq, Eq)]
pub struct Kept {
    /// What a remove names at the service.
    pub listing: ListingId,
    /// The computer's authorisation key, as the service lists it.
    pub host_key: AuthorisationKey,
    /// The platform, in the application's own word for it.
    pub platform: &'static str,
    /// What tells this computer from another, from its endpoint; a display aid and nothing else.
    pub mark: String,
    /// True only when one pairing of this device has both the row's key and the row's endpoint.
    pub here: bool,
    /// When the service made the entry, in UTC milliseconds by its clock.
    pub listed_at_ms: u64,
}

impl fmt::Debug for Kept {
    /// What the service did not write: whether the row is paired here, and its time.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Kept")
            .field("here", &self.here)
            .field("listed_at_ms", &self.listed_at_ms)
            .finish_non_exhaustive()
    }
}

/// The word the page is told for a platform word of a listed row: a closed map, never the
/// service's own text. A word that is not one of the three is a computer.
#[must_use]
pub fn platform_of(word: &str) -> &'static str {
    match word {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        _ => UNKNOWN_PLATFORM,
    }
}

/// Whether `word` is a platform word the guard reads: 1 to 16 characters of `a-z`, `0-9`, `_`, `-`.
#[must_use]
pub fn is_platform_word(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= MAX_PLATFORM_WORD
        && word
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// Whether `text` is a listing identifier in its one form: a lower-case UUID of 36 characters.
#[must_use]
pub fn is_listing_text(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(place, byte)| {
            if matches!(place, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                matches!(byte, b'0'..=b'9' | b'a'..=b'f')
            }
        })
}

/// What a list comes to once the guard has read it, or none where the list is refused whole.
///
/// A list of more than [`MAX_MACHINES`] rows is refused whole: no service that keeps to its
/// contract writes one, so nothing of it is shown. Of the rows of a list that is read:
///
/// - a row whose listing identifier or platform word is not in its form is dropped;
/// - a row that repeats the host key or the listing identifier of an earlier row of the list is
///   dropped, so the first of them is the one that stays;
/// - a row is "paired here" only when one pairing has BOTH the row's host key and its endpoint;
/// - a row with the endpoint of a pairing and another key is dropped: it claims a computer this
///   device is paired with, under a key that is not that computer's.
///
/// The rows keep the order the service gave them. The keys of a row are canonical by their type.
#[must_use]
pub fn guard(list: &MachineList, pairings: &[Pairing]) -> Option<Vec<Kept>> {
    if list.machines.len() > MAX_MACHINES {
        return None;
    }
    let mut keys = HashSet::new();
    let mut listings = HashSet::new();
    let mut kept = Vec::with_capacity(list.machines.len());
    for machine in &list.machines {
        // A dropped row still holds its key and its identifier: a later row never takes them.
        let new_key = keys.insert(machine.host_key);
        let new_listing = listings.insert(machine.listing_id.clone());
        if !new_key || !new_listing {
            continue;
        }
        if !is_listing_text(machine.listing_id.as_str()) || !is_platform_word(&machine.os) {
            continue;
        }
        let here = pairings.contains(&Pairing::new(machine.host_key, machine.endpoint_id));
        if !here
            && pairings
                .iter()
                .any(|pairing| pairing.endpoint == machine.endpoint_id)
        {
            continue;
        }
        kept.push(Kept {
            listing: machine.listing_id.clone(),
            host_key: machine.host_key,
            platform: platform_of(&machine.os),
            mark: mark_of(&machine.endpoint_id),
            here,
            listed_at_ms: machine.listed_at_ms,
        });
    }
    Some(kept)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use kr_client::error::Result;
    use kr_client::services::account::AccountToken;
    use kr_client::services::machines::{MachineService, ManagedMachineService};
    use kr_client::services::{
        ManagedRelayLeaseService, ServiceFuture, ServiceHeader, ServiceHttp, ServiceHttpAnswer,
        ServiceSigner,
    };
    use kr_crypto::keys::AuthorisationKeyPair;
    use kr_crypto::sign::{SigningTranscript, sign};
    use kr_protocol::scalars::{Signature64, to_base64url};
    use kr_protocol::service::{GatewayOrigin, ServiceRequestSigner};

    use super::*;

    /// A service that answers every request with one body and counts the requests it was sent.
    #[derive(Debug)]
    struct Standin {
        body: String,
        sent: Mutex<usize>,
    }

    impl Standin {
        fn answering(body: String) -> Arc<Self> {
            Arc::new(Self {
                body,
                sent: Mutex::new(0),
            })
        }

        fn answer(&self) -> ServiceHttpAnswer {
            *self.sent.lock().expect("the count") += 1;
            ServiceHttpAnswer {
                status: 200,
                body: self.body.clone().into_bytes(),
            }
        }
    }

    impl ServiceHttp for Standin {
        fn post_json<'a>(
            &'a self,
            _url: &'a str,
            _body: &'a [u8],
            _headers: &'a [ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            let answer = self.answer();
            Box::pin(async move { Ok(answer) })
        }

        fn get_json<'a>(
            &'a self,
            _url: &'a str,
            _headers: &'a [ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            let answer = self.answer();
            Box::pin(async move { Ok(answer) })
        }
    }

    /// A host's key, held the way a host holds it: no list request is signed with it.
    #[derive(Debug)]
    struct Signer {
        pair: AuthorisationKeyPair,
    }

    impl ServiceSigner for Signer {
        fn signer(&self) -> ServiceRequestSigner {
            ServiceRequestSigner::Host
        }

        fn public_key(&self) -> AuthorisationKey {
            *self.pair.public()
        }

        fn sign(&self, message: &[u8]) -> Result<Signature64> {
            let transcript = SigningTranscript::from_canonical_bytes(
                ServiceRequestSigner::Host.domain(),
                message.to_vec(),
            )
            .expect("a domain-tagged transcript");
            Ok(sign(&self.pair, &transcript).expect("a signature"))
        }
    }

    fn key(byte: u8) -> AuthorisationKey {
        AuthorisationKey::from_bytes([byte; 32])
    }

    fn endpoint(byte: u8) -> EndpointKey {
        EndpointKey::from_bytes([byte; 32])
    }

    /// One row of the service's answer: the host key and the endpoint are `[n; 32]` and
    /// `[m; 32]`, and the listing identifier is made from `n`.
    fn row(n: u8, m: u8, os: &str) -> String {
        format!(
            r#"{{"listing_id":"{n:08x}-0000-4000-8000-{n:012x}","host_key":"{}","endpoint_id":"{}","os":"{os}","listed_at_ms":{}}}"#,
            to_base64url(&[n; 32]),
            to_base64url(&[m; 32]),
            1_790_000_000_000_u64 + u64::from(n),
        )
    }

    /// The list that the client library reads from an answer made of `rows`: the guard is given
    /// what the reader gives, as it is in the application.
    async fn read(rows: &[String]) -> MachineList {
        let body = format!(
            r#"{{"ok":true,"data":{{"machines":[{}],"read_at_ms":1790251200000}}}}"#,
            rows.join(",")
        );
        let standin = Standin::answering(body);
        let signer = Arc::new(Signer {
            pair: AuthorisationKeyPair::generate().expect("a key pair"),
        });
        let relay = ManagedRelayLeaseService::new(
            GatewayOrigin::new("https://reach.kala.to").expect("an origin"),
            Arc::clone(&standin) as Arc<dyn ServiceHttp>,
            signer as Arc<dyn ServiceSigner>,
        );
        let token = AccountToken::new("the-access-token").expect("a token");
        ManagedMachineService::new(Arc::new(relay))
            .list(&token)
            .await
            .expect("the list is one the reader reads")
    }

    /// The host keys of the rows that stayed, as the first byte of each.
    fn first_bytes(kept: &[Kept]) -> Vec<u8> {
        kept.iter().map(|row| row.host_key.as_bytes()[0]).collect()
    }

    #[tokio::test]
    async fn a_row_is_paired_here_only_when_both_its_key_and_its_endpoint_are_a_pairings() {
        let list = read(&[
            row(1, 11, "macos"),
            row(2, 12, "linux"),
            row(3, 13, "linux"),
        ])
        .await;
        let pairings = [
            Pairing::new(key(1), endpoint(11)),
            Pairing::new(key(3), endpoint(99)),
        ];
        let kept = guard(&list, &pairings).expect("a list within the bound");
        assert_eq!(first_bytes(&kept), [1, 2, 3]);
        // Both of the first row are a pairing's; the second is a computer this device does not
        // hold; the third has a pairing's key at another endpoint, which is no pairing.
        assert_eq!(
            kept.iter().map(|row| row.here).collect::<Vec<_>>(),
            [true, false, false]
        );
    }

    #[tokio::test]
    async fn a_row_with_a_pairings_endpoint_and_another_key_is_dropped() {
        let list = read(&[
            row(1, 11, "macos"),
            row(2, 11, "macos"),
            row(3, 13, "linux"),
        ])
        .await;
        let pairings = [Pairing::new(key(1), endpoint(11))];
        let kept = guard(&list, &pairings).expect("a list within the bound");
        assert_eq!(first_bytes(&kept), [1, 3]);
        assert!(kept[0].here);
        assert!(!kept[1].here);
        // With no pairing the same list is whole: the drop is the pairing's endpoint named under
        // another key and nothing else.
        let whole = guard(&list, &[]).expect("a list within the bound");
        assert_eq!(first_bytes(&whole), [1, 2, 3]);
        assert!(whole.iter().all(|row| !row.here));
    }

    #[tokio::test]
    async fn a_list_of_the_most_rows_is_kept_and_one_more_is_refused_whole() {
        let rows: Vec<String> = (1..=32).map(|n| row(n, n + 100, "linux")).collect();
        let mut list = read(&rows).await;
        assert_eq!(guard(&list, &[]).expect("32 rows").len(), 32);
        let mut extra = list.machines[0].clone();
        extra.host_key = key(200);
        list.machines.push(extra);
        assert_eq!(list.machines.len(), MAX_MACHINES + 1);
        assert!(guard(&list, &[]).is_none());
    }

    #[tokio::test]
    async fn a_repeated_host_key_or_listing_keeps_its_first_row() {
        let mut list = read(&[row(1, 11, "macos"), row(2, 12, "linux")]).await;
        // A third row with the first row's key and the second's listing, a fourth with a new key
        // and the first's listing, a fifth with the second row's key and a new listing.
        let mut same_key = list.machines[0].clone();
        same_key.listing_id = list.machines[1].listing_id.clone();
        let mut same_listing = list.machines[0].clone();
        same_listing.host_key = key(7);
        let mut same_key_again = list.machines[1].clone();
        same_key_again.endpoint_id = endpoint(55);
        list.machines
            .extend([same_key, same_listing, same_key_again]);
        let kept = guard(&list, &[]).expect("a list within the bound");
        assert_eq!(first_bytes(&kept), [1, 2]);
        assert_eq!(kept[0].mark, mark_of(&endpoint(11)));
        assert_eq!(kept[1].mark, mark_of(&endpoint(12)));
    }

    #[tokio::test]
    async fn a_row_with_a_platform_word_out_of_its_form_is_dropped() {
        for word in ["", "Linux", "mac os", "abcdefghijklmnopq", "a.b", "é"] {
            assert!(!is_platform_word(word), "{word:?}");
            // The reader refuses such a word, so the row is made as the reader would give a good
            // one and the word is put in after: the guard is the second check.
            let mut one = read(&[row(5, 15, "linux")]).await;
            one.machines[0].os = word.to_owned();
            assert!(
                guard(&one, &[])
                    .expect("a list within the bound")
                    .is_empty(),
                "{word:?}"
            );
        }
        for word in ["a", "a-z_0-9-abcdefgh", "freebsd"] {
            assert!(is_platform_word(word), "{word:?}");
            let mut one = read(&[row(5, 15, "linux")]).await;
            one.machines[0].os = word.to_owned();
            assert_eq!(
                guard(&one, &[]).expect("a list within the bound").len(),
                1,
                "{word:?}"
            );
        }
    }

    #[test]
    fn a_listing_identifier_is_a_lower_case_uuid_and_nothing_else() {
        assert!(is_listing_text("0a1b2c3d-0000-4000-8000-0123456789ab"));
        for text in [
            "",
            "0A1B2C3D-0000-4000-8000-0123456789AB",
            "0a1b2c3d00004000800001234567890abcde",
            "0a1b2c3-d000-4000-8000-0123456789ab",
            "0a1b2c3d-0000-4000-8000-0123456789a",
            "0a1b2c3d-0000-4000-8000-0123456789abc",
            "0a1b2c3d_0000_4000_8000_0123456789ab",
            "0a1b2c3d-0000-4000-8000-0123456789ag",
        ] {
            assert!(!is_listing_text(text), "{text:?}");
        }
    }

    #[tokio::test]
    async fn the_platform_is_told_by_a_closed_map_and_never_by_the_services_word() {
        let list = read(&[
            row(1, 11, "macos"),
            row(2, 12, "linux"),
            row(3, 13, "windows"),
            row(4, 14, "freebsd"),
            row(5, 15, "ios"),
            row(6, 16, "a-z_0-9-abcdefgh"),
        ])
        .await;
        let kept = guard(&list, &[]).expect("a list within the bound");
        assert_eq!(
            kept.iter().map(|row| row.platform).collect::<Vec<_>>(),
            [
                "macOS",
                "Linux",
                "Windows",
                UNKNOWN_PLATFORM,
                UNKNOWN_PLATFORM,
                UNKNOWN_PLATFORM
            ]
        );
        assert_eq!(platform_of("MACOS"), UNKNOWN_PLATFORM);
        assert_eq!(platform_of(""), UNKNOWN_PLATFORM);
    }

    #[tokio::test]
    async fn a_kept_row_prints_neither_a_key_nor_an_identifier() {
        let list = read(&[row(1, 11, "macos")]).await;
        let kept = guard(&list, &[]).expect("a list within the bound");
        let printed = format!("{:?} {:?}", kept[0], Pairing::new(key(1), endpoint(11)));
        assert!(!printed.contains(&to_base64url(&[1; 32])), "{printed}");
        assert!(!printed.contains("00000001-0000"), "{printed}");
    }
}
