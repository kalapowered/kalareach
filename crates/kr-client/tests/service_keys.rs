//! The keys the recorded scripts sign with.
//!
//! Each actor of a script has keys of its own, made from a public string of the script, the actor's
//! label and the key's purpose, so a script signs with the same keys at every run and no two actors
//! of any script share a key. These cases hold the helper in `recording` to that.

mod recording;

use std::collections::HashSet;

use kr_crypto::store::{SecretName, SecretStore};
use kr_protocol::pairing::KeyPurpose;
use kr_protocol::service::ServiceRequestSigner;
use recording::{
    Declared, KEYS, PURPOSES, derivation, keyed, load_keys, scope, script_store, seed,
    try_device_keys,
};

/// The five scripts, as the table names them.
const SCRIPTS: [&str; 5] = ["authority", "bundle", "bundle-write", "settings", "storage"];

/// The authorisation public key of the `bundle` script's `owner`, as 64 hex digits.
///
/// It is the public key of the Ed25519 seed that is the SHA-256 of
/// `kr-service-script/bundle/owner/authorisation`, worked out with Python's `hashlib` and Node's
/// PKCS#8 import of that seed, neither of which is this crate's code. It checks the signing form of
/// one key only: the stored-envelope and notification-preview pairs are X25519 pairs that libsodium
/// makes from the SHA-512 of their seeds, which an import of the raw seed does not give.
const OWNER_OF_BUNDLE: &str = "a66d659b09e788bf1ecb5576c7cd5517d4343a248bf32c2c50e76a12dd76ae8e";

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").expect("text takes a write");
        text
    })
}

/// The public keys of one declared key, as its script holds them.
fn public_keys_of(declared: &Declared) -> kr_protocol::pairing::DevicePublicKeys {
    recording::device_keys(declared.script, declared.label, declared.signer).public_keys()
}

fn other_kind(signer: ServiceRequestSigner) -> ServiceRequestSigner {
    match signer {
        ServiceRequestSigner::Installation => ServiceRequestSigner::Host,
        ServiceRequestSigner::Host => ServiceRequestSigner::Installation,
    }
}

/// A key is the same at every call that names it.
#[test]
fn one_script_label_and_signer_kind_give_the_same_key_at_every_call() {
    for declared in KEYS {
        let first = keyed(declared.script, declared.label, declared.signer);
        let again = keyed(declared.script, declared.label, declared.signer);
        assert_eq!(
            first.key.public(),
            again.key.public(),
            "{}/{} is a different key at its second call",
            declared.script,
            declared.label
        );
    }
}

/// Two actors of one script do not share a key.
#[test]
fn two_labels_of_one_script_give_two_keys() {
    let mut pairs = 0;
    for (index, left) in KEYS.iter().enumerate() {
        for right in &KEYS[index + 1..] {
            if left.script != right.script {
                continue;
            }
            pairs += 1;
            assert_ne!(
                public_keys_of(left),
                public_keys_of(right),
                "{}/{} and {}/{} share a key",
                left.script,
                left.label,
                right.script,
                right.label
            );
        }
    }
    assert!(pairs > 0, "no script holds two labels");
}

/// Two scripts that name an actor alike do not share its key.
#[test]
fn one_label_in_two_scripts_gives_two_keys() {
    let mut pairs = 0;
    for (index, left) in KEYS.iter().enumerate() {
        for right in &KEYS[index + 1..] {
            if left.label != right.label || left.script == right.script {
                continue;
            }
            pairs += 1;
            assert_ne!(
                public_keys_of(left),
                public_keys_of(right),
                "{}/{} and {}/{} share a key",
                left.script,
                left.label,
                right.script,
                right.label
            );
        }
    }
    assert!(pairs > 0, "no label is used by two scripts");
}

/// Every string a key item is made from, and every seed made from one, is held once.
#[test]
fn no_string_and_no_seed_of_the_five_scripts_is_derived_twice() {
    let mut declared = HashSet::new();
    let mut strings = HashSet::new();
    let mut seeds = HashSet::new();
    for key in KEYS {
        assert!(
            SCRIPTS.contains(&key.script),
            "{} is not one of the five scripts",
            key.script
        );
        assert!(
            !key.label.contains('/'),
            "the label {} holds a slash",
            key.label
        );
        assert!(
            declared.insert((key.script, key.label)),
            "{}/{} is declared twice",
            key.script,
            key.label
        );
        for purpose in PURPOSES {
            let string = derivation(key.script, key.label, purpose);
            assert!(
                SecretName::device_key(&scope(key.script, key.label), purpose).is_ok(),
                "{string} is not a secret name"
            );
            assert!(
                seeds.insert(seed(key.script, key.label, purpose)),
                "{string} derives a seed that another string derived"
            );
            assert!(strings.insert(string.clone()), "{string} is derived twice");
        }
    }
    assert_eq!(strings.len(), KEYS.len() * PURPOSES.len());
}

/// The store a label's items are kept in loads as that label's device keys, and a store that does
/// not hold them is a failure of the helper, not an absence of keys.
#[test]
fn the_store_of_each_label_loads_and_a_store_that_does_not_hold_the_keys_fails() {
    for key in KEYS {
        let scope = scope(key.script, key.label);
        let store = script_store(key.script, key.label);
        let loaded = load_keys(&store, &scope);
        assert!(
            loaded.is_ok(),
            "{scope} does not load: {:?}",
            loaded.err().unwrap_or_default()
        );
        for purpose in PURPOSES {
            let item = store
                .get(&SecretName::device_key(&scope, purpose).expect("a secret name"))
                .expect("the store answers");
            assert_eq!(
                item.as_ref().map(|item| item.expose().to_vec()),
                Some(seed(key.script, key.label, purpose).to_vec()),
                "{scope} holds no item, or another seed, for {}",
                purpose.as_str()
            );
        }
    }

    let store = script_store("bundle", "owner");
    assert!(
        load_keys(&store, &scope("bundle", "nobody")).is_err(),
        "a scope that holds no keys is read as keys"
    );

    let short = script_store("bundle", "owner");
    let name = SecretName::device_key(&scope("bundle", "owner"), KeyPurpose::Authorisation)
        .expect("a secret name");
    short.set(&name, &[7; 31]).expect("a short item is written");
    assert!(
        load_keys(&short, &scope("bundle", "owner")).is_err(),
        "a short item is read as a key"
    );

    let partial = script_store("bundle", "owner");
    partial.delete(&name).expect("an item is deleted");
    assert!(
        load_keys(&partial, &scope("bundle", "owner")).is_err(),
        "a store that holds three of the four items is read as keys"
    );
}

/// One label's authorisation public key, as another implementation of Ed25519 makes it from the
/// same 32 bytes.
#[test]
fn the_owner_of_the_bundle_script_has_the_known_public_key() {
    let key = keyed("bundle", "owner", ServiceRequestSigner::Installation);
    assert_eq!(hex(key.key.public().as_bytes()), OWNER_OF_BUNDLE);
}

/// A label that no script declares has no key.
#[test]
fn a_label_or_a_script_that_the_table_lacks_has_no_key() {
    assert!(try_device_keys("bundle", "nobody", ServiceRequestSigner::Installation).is_err());
    assert!(try_device_keys("nobody", "owner", ServiceRequestSigner::Installation).is_err());
}

/// What a call said when it panicked, or `None` when it returned.
fn panic_message<T>(call: impl FnOnce() -> T) -> Option<String> {
    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)).err()?;
    Some(
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_owned())
            })
            .unwrap_or_default(),
    )
}

fn ask_keyed(script: &str, label: &str, signer: ServiceRequestSigner) {
    let _ = keyed(script, label, signer);
}

fn ask_device_keys(script: &str, label: &str, signer: ServiceRequestSigner) {
    let _ = recording::device_keys(script, label, signer);
}

type Ask = fn(&str, &str, ServiceRequestSigner);

/// The two calls the scripts make for a key: `keyed` for the signing key and `device_keys` for all
/// four keys of a device.
const ENTRIES: [(&str, Ask); 2] = [("keyed", ask_keyed), ("device_keys", ask_device_keys)];

/// The calls the scripts make refuse a label or a script that the table lacks, and make no key for
/// it.
#[test]
fn the_calls_the_scripts_make_refuse_a_label_or_a_script_the_table_lacks() {
    for (entry, ask) in ENTRIES {
        for (script, label) in [("bundle", "nobody"), ("nobody", "owner")] {
            let refused = panic_message(|| ask(script, label, ServiceRequestSigner::Installation));
            assert!(
                refused
                    .as_deref()
                    .is_some_and(|why| why.contains("is not a key of the scripts")),
                "{entry} answered for {script}/{label}, which the table lacks: {refused:?}"
            );
        }
    }
}

/// The calls the scripts make refuse a label's other signer kind, and make no key for it.
#[test]
fn the_calls_the_scripts_make_refuse_the_other_signer_kind() {
    for (entry, ask) in ENTRIES {
        for key in KEYS {
            let own = panic_message(|| ask(key.script, key.label, key.signer));
            assert!(
                own.is_none(),
                "{entry} refused {}/{} as its own kind: {own:?}",
                key.script,
                key.label
            );
            let refused = panic_message(|| ask(key.script, key.label, other_kind(key.signer)));
            assert!(
                refused
                    .as_deref()
                    .is_some_and(|why| why.contains("signs as")),
                "{entry} answered for {}/{} as the other signer kind: {refused:?}",
                key.script,
                key.label
            );
        }
    }
}

/// A label signs as the one signer kind the table gives it.
#[test]
fn a_label_has_keys_for_its_own_signer_kind_only() {
    for key in KEYS {
        assert!(
            try_device_keys(key.script, key.label, key.signer).is_ok(),
            "{}/{} has no key as its own kind",
            key.script,
            key.label
        );
        assert!(
            try_device_keys(key.script, key.label, other_kind(key.signer)).is_err(),
            "{}/{} has a key as the other signer kind",
            key.script,
            key.label
        );
    }
}
