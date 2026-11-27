//! The OpenSSH security-key readers and the verifier, against signatures that OpenSSH's own key
//! tool wrote and against the software stand-in for a key.
//!
//! # The outside vector
//!
//! The constants below are OpenSSH's, not ours. They were made with OpenSSH portable 10.6p2 (git
//! tag `V_10_6_P2`, tarball SHA-256
//! `9ae44872090cf2f06b3cf9ff147e7f16f309671340763ed2f99248398ae29d5b`, built `--without-openssl`)
//! and its own software test provider `regress/misc/sk-dummy/sk-dummy.so`, so that no hardware is
//! involved: the provider echoes the flags a key was made with and the counter `0x12345678`, and
//! the key handle is the secret key, so every signature is deterministic. On 2026-11-27:
//!
//! ```text
//! ssh-keygen -t ed25519-sk -w sk-dummy.so -O application=ssh:kalareach -C sk_default -N '' -f sk_default
//! ssh-keygen -t ed25519-sk -w sk-dummy.so -O application=ssh:kalareach -O verify-required -C sk_verify -N '' -f sk_verify
//! ssh-keygen -t ed25519-sk -w sk-dummy.so -O application=ssh:kalareach -O no-touch-required -C sk_notouch -N '' -f sk_notouch
//! SSH_SK_PROVIDER=sk-dummy.so ssh-keygen -Y sign -f <key> -n kalareach-owner-confirm@kala.to <message>
//! SSH_SK_PROVIDER=sk-dummy.so ssh-keygen -Y check-novalidate -n kalareach-owner-confirm@kala.to \
//!     -s <message>.sig < <message>          # "Good ... signature" for every signature below
//! ```
//!
//! The three keys carry the flags `0x01`, `0x05` and `0x00`. `PLAIN_*` is OpenSSH's signature over
//! the 49 bytes `KalaReach presence signer vector: plain message.` and a newline; a plain message is
//! not a signing transcript, so those signatures are read here and never verified. `CONFIRM_*` and
//! `ENROL_*` are OpenSSH's signatures over the two canonical-CBOR transcripts in
//! `TRANSCRIPT_*_HEX`, which verify. The expected fields (public key, flags, counter, signature)
//! are the hex that the vector's own listing gives, read from the armour by a program that shares
//! no code with the reader under test. A real authenticator's presence flag after a touch, real
//! counters, PIN behaviour and a forwarded agent are not covered: the provider echoes a flag.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use kr_cbor::CanonicalValue;
use kr_crypto::CryptoError;
use kr_crypto::security_key::{
    FLAG_USER_PRESENCE, FLAG_USER_VERIFICATION, FormFault, KEY_TYPE, NAMESPACE, SecurityKey,
    SecurityKeySignature, SoftwareSecurityKey, presence_flags_accepted, verify, verify_under,
};
use kr_crypto::sign::SigningTranscript;
use kr_protocol::scalars::{AuthorisationKey, Signature64};

const APPLICATION: &str = "ssh:kalareach";
const CONFIRM_DOMAIN: &str = "kr-pair/owner-confirm/1";
const ENROL_DOMAIN: &str = "kr-signer-enrol/1";

const SK_DEFAULT_LINE: &str = "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAIKd14nJmSLKni2aeTr96Q6vVuzy4Xwmvp+AQzmqoPB1NAAAADXNzaDprYWxhcmVhY2g= sk_default";
const SK_DEFAULT_PUBLIC: &str = "a775e2726648b2a78b669e4ebf7a43abd5bb3cb85f09afa7e010ce6aa83c1d4d";
const SK_DEFAULT_FINGERPRINT: &str = "SHA256:tPa1m5i2N0zDKN47ACQTkRjkIsNUda2Rnz9kLc9EZnA";

const SK_VERIFY_LINE: &str = "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAIHKiNKggE8F0++O80Mxz3/IzlpRLtCxnURcXKjhQR5KSAAAADXNzaDprYWxhcmVhY2g= sk_verify";
const SK_VERIFY_PUBLIC: &str = "72a234a82013c174fbe3bcd0cc73dff23396944bb42c675117172a3850479292";
const SK_VERIFY_FINGERPRINT: &str = "SHA256:wpHc5BXoDfZLzfYFG/TiJY7RgZkAjxB2gaQb+6hvFWw";

const SK_NOTOUCH_LINE: &str = "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAIGICtIKwWB6rz6kWJz5ulI104of4+Xn8KIGUmpwaftoLAAAADXNzaDprYWxhcmVhY2g= sk_notouch";
const SK_NOTOUCH_PUBLIC: &str = "6202b482b0581eabcfa916273e6e948d74e287f8f979fc2881949a9c1a7eda0b";
const SK_NOTOUCH_FINGERPRINT: &str = "SHA256:HCycNoPJgWJh7xiwskAPzG69g75OsVSlxxtq6STq5mU";

const PLAIN_SK_DEFAULT_ARMOUR: &str = "\
-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAFMAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgp3Xicm\n\
ZIsqeLZp5Ov3pDq9W7PLhfCa+n4BDOaqg8HU0AAAANc3NoOmthbGFyZWFjaAAAAB9rYWxh\n\
cmVhY2gtb3duZXItY29uZmlybUBrYWxhLnRvAAAAAAAAAAZzaGE1MTIAAABnAAAAGnNrLX\n\
NzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAQKwRJ/3z5UkVXzUpqJhxW9FJnRCwb7Fj3PVi\n\
NZ0YVmdG1fErxYIW6aKSO4eztb6ZO0gLagVGLEqjjXrhdhyiMA8BEjRWeA==\n\
-----END SSH SIGNATURE-----\n\
";
const PLAIN_SK_DEFAULT_SIGNATURE: &str = "ac1127fdf3e549155f3529a898715bd1499d10b06fb163dcf562359d18566746d5f12bc58216e9a2923b87b3b5be993b480b6a05462c4aa38d7ae1761ca2300f";
const PLAIN_SK_DEFAULT_FLAGS: u8 = 0x01;
const PLAIN_SK_DEFAULT_COUNTER: u32 = 0x12345678;

const PLAIN_SK_VERIFY_ARMOUR: &str = "\
-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAFMAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgcqI0qC\n\
ATwXT747zQzHPf8jOWlEu0LGdRFxcqOFBHkpIAAAANc3NoOmthbGFyZWFjaAAAAB9rYWxh\n\
cmVhY2gtb3duZXItY29uZmlybUBrYWxhLnRvAAAAAAAAAAZzaGE1MTIAAABnAAAAGnNrLX\n\
NzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAQJmYqk+8ynoceYoCmxl0XNqpmpvcKXDJvSAJ\n\
HjzwxIRTCW3mJXA7c6S/cYxWgNtasEF0mRFldKnUARA7cLNMAAMFEjRWeA==\n\
-----END SSH SIGNATURE-----\n\
";
const PLAIN_SK_VERIFY_SIGNATURE: &str = "9998aa4fbcca7a1c798a029b19745cdaa99a9bdc2970c9bd20091e3cf0c48453096de625703b73a4bf718c5680db5ab0417499116574a9d401103b70b34c0003";
const PLAIN_SK_VERIFY_FLAGS: u8 = 0x05;
const PLAIN_SK_VERIFY_COUNTER: u32 = 0x12345678;

const PLAIN_SK_NOTOUCH_ARMOUR: &str = "\
-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAFMAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgYgK0gr\n\
BYHqvPqRYnPm6UjXTih/j5efwogZSanBp+2gsAAAANc3NoOmthbGFyZWFjaAAAAB9rYWxh\n\
cmVhY2gtb3duZXItY29uZmlybUBrYWxhLnRvAAAAAAAAAAZzaGE1MTIAAABnAAAAGnNrLX\n\
NzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAQKHzcG/xDkiU3ikSt1rITLYK5Zf/36yfq3tO\n\
zyA8ar10/GXys5ExU85mf2toMOHN0d6Kkp0XfDDQtJMErXLyDgUAEjRWeA==\n\
-----END SSH SIGNATURE-----\n\
";
const PLAIN_SK_NOTOUCH_SIGNATURE: &str = "a1f3706ff10e4894de2912b75ac84cb60ae597ffdfac9fab7b4ecf203c6abd74fc65f2b3913153ce667f6b6830e1cdd1de8a929d177c30d0b49304ad72f20e05";
const PLAIN_SK_NOTOUCH_FLAGS: u8 = 0x00;
const PLAIN_SK_NOTOUCH_COUNTER: u32 = 0x12345678;

const TRANSCRIPT_CONFIRM_HEX: &str = "83776b722d706169722f6f776e65722d636f6e6669726d2f31590100000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9fa0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeeff0f1f2f3f4f5f6f7f8f9fafbfcfdfeff7818656e726f6c6c65645f70726573656e63655f7369676e6572";
const TRANSCRIPT_ENROL_HEX: &str = "83716b722d7369676e65722d656e726f6c2f3178196120666978656420656e726f6c6d656e7420726571756573747361206669786564206465636c61726174696f6e";

const CONFIRM_SK_DEFAULT_ARMOUR: &str = "\
-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAFMAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgp3Xicm\n\
ZIsqeLZp5Ov3pDq9W7PLhfCa+n4BDOaqg8HU0AAAANc3NoOmthbGFyZWFjaAAAAB9rYWxh\n\
cmVhY2gtb3duZXItY29uZmlybUBrYWxhLnRvAAAAAAAAAAZzaGE1MTIAAABnAAAAGnNrLX\n\
NzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAQGkhHGp3ofoZ/4ZNJ50ES2Fx71az90ViQjno\n\
aA00mCcrgz85y3Bef1JTt34fulX8v2xPKFnZIed21qDXbFMapgYBEjRWeA==\n\
-----END SSH SIGNATURE-----\n\
";
const CONFIRM_SK_DEFAULT_SIGNATURE: &str = "69211c6a77a1fa19ff864d279d044b6171ef56b3f745624239e8680d3498272b833f39cb705e7f5253b77e1fba55fcbf6c4f2859d921e776d6a0d76c531aa606";
const CONFIRM_SK_DEFAULT_FLAGS: u8 = 0x01;
const CONFIRM_SK_DEFAULT_COUNTER: u32 = 0x12345678;

const CONFIRM_SK_VERIFY_ARMOUR: &str = "\
-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAFMAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgcqI0qC\n\
ATwXT747zQzHPf8jOWlEu0LGdRFxcqOFBHkpIAAAANc3NoOmthbGFyZWFjaAAAAB9rYWxh\n\
cmVhY2gtb3duZXItY29uZmlybUBrYWxhLnRvAAAAAAAAAAZzaGE1MTIAAABnAAAAGnNrLX\n\
NzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAQEp2J+cDbL5oIRh9Maldnv3wD6G3w2wEdyIo\n\
xaw6rYz+E/hVpCjYJuYIqhMTxzTwKkKCt2dGJkH47IOevh6oZw8FEjRWeA==\n\
-----END SSH SIGNATURE-----\n\
";
const CONFIRM_SK_VERIFY_SIGNATURE: &str = "4a7627e7036cbe6821187d31a95d9efdf00fa1b7c36c04772228c5ac3aad8cfe13f855a428d826e608aa1313c734f02a4282b767462641f8ec839ebe1ea8670f";
const CONFIRM_SK_VERIFY_FLAGS: u8 = 0x05;
const CONFIRM_SK_VERIFY_COUNTER: u32 = 0x12345678;

const CONFIRM_SK_NOTOUCH_ARMOUR: &str = "\
-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAFMAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgYgK0gr\n\
BYHqvPqRYnPm6UjXTih/j5efwogZSanBp+2gsAAAANc3NoOmthbGFyZWFjaAAAAB9rYWxh\n\
cmVhY2gtb3duZXItY29uZmlybUBrYWxhLnRvAAAAAAAAAAZzaGE1MTIAAABnAAAAGnNrLX\n\
NzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAQOZI1+Dyw1ReOWhPFhS+XduD3fboKXBphy+J\n\
bjvCCo/xyS0xc14fxymFbMNt+JpcgtWaVWVMcc+9Ix/spxSadAcAEjRWeA==\n\
-----END SSH SIGNATURE-----\n\
";
const CONFIRM_SK_NOTOUCH_SIGNATURE: &str = "e648d7e0f2c3545e39684f1614be5ddb83ddf6e8297069872f896e3bc20a8ff1c92d31735e1fc729856cc36df89a5c82d59a55654c71cfbd231feca7149a7407";
const CONFIRM_SK_NOTOUCH_FLAGS: u8 = 0x00;
const CONFIRM_SK_NOTOUCH_COUNTER: u32 = 0x12345678;

const ENROL_SK_DEFAULT_ARMOUR: &str = "\
-----BEGIN SSH SIGNATURE-----\n\
U1NIU0lHAAAAAQAAAFMAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAgp3Xicm\n\
ZIsqeLZp5Ov3pDq9W7PLhfCa+n4BDOaqg8HU0AAAANc3NoOmthbGFyZWFjaAAAAB9rYWxh\n\
cmVhY2gtb3duZXItY29uZmlybUBrYWxhLnRvAAAAAAAAAAZzaGE1MTIAAABnAAAAGnNrLX\n\
NzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAQEnpwpynVRWPaZpeCSeZTKMiMdqRaaKr24jE\n\
VE7BcT0KzlDBvCcKfUD543JxygBm4h3IK58r7UFEWoz4I0/YqAoBEjRWeA==\n\
-----END SSH SIGNATURE-----\n\
";
const ENROL_SK_DEFAULT_SIGNATURE: &str = "49e9c29ca755158f699a5e0927994ca32231da9169a2abdb88c4544ec1713d0ace50c1bc270a7d40f9e37271ca0066e21dc82b9f2bed41445a8cf8234fd8a80a";

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

fn key(line: &str) -> SecurityKey {
    SecurityKey::from_public_key_line(line).expect("a vector key line reads")
}

fn transcript(domain: &str, hex_bytes: &str) -> SigningTranscript {
    SigningTranscript::from_canonical_bytes(domain, hex::decode(hex_bytes).expect("hex"))
        .expect("a vector transcript is a domain-separated array")
}

fn confirm() -> SigningTranscript {
    transcript(CONFIRM_DOMAIN, TRANSCRIPT_CONFIRM_HEX)
}

fn enrol() -> SigningTranscript {
    transcript(ENROL_DOMAIN, TRANSCRIPT_ENROL_HEX)
}

fn public_of(hex_text: &str) -> AuthorisationKey {
    AuthorisationKey::from_bytes(
        hex::decode(hex_text)
            .expect("hex")
            .try_into()
            .expect("32 bytes"),
    )
}

fn signature_of(hex_text: &str) -> Signature64 {
    Signature64::from_bytes(
        hex::decode(hex_text)
            .expect("hex")
            .try_into()
            .expect("64 bytes"),
    )
}

/// What the reader must return for a vector signature: the key's own members and the hex that the
/// vector lists, with no reader in between.
fn vector_signature(line: &str, signature: &str, flags: u8, counter: u32) -> SecurityKeySignature {
    SecurityKeySignature {
        key: key(line),
        flags,
        counter,
        signature: signature_of(signature),
    }
}

/// The form fault of a refusal, or `None` for any other outcome, so that the case's own assertion
/// is the one that fails.
fn form<T>(result: Result<T, CryptoError>) -> Option<FormFault> {
    match result {
        Err(CryptoError::SecurityKeyForm { fault }) => Some(fault),
        _ => None,
    }
}

fn is_authentication_failure(result: &Result<(), CryptoError>) -> bool {
    matches!(result, Err(CryptoError::Authentication { .. }))
}

/// Verifies a vector signature through the product's verifier, with every member from the hex.
fn verify_vector(
    public: &str,
    application: &str,
    message: &SigningTranscript,
    flags: u8,
    counter: u32,
    signature: &str,
) -> Result<(), CryptoError> {
    verify(
        &public_of(public),
        application,
        message,
        flags,
        counter,
        &signature_of(signature),
    )
}

fn string(bytes: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(bytes.len())
        .expect("a test field fits")
        .to_be_bytes()
        .to_vec();
    out.extend_from_slice(bytes);
    out
}

/// The armour as OpenSSH writes it: 70-character lines between the two framing lines.
fn armour(blob: &[u8]) -> String {
    let encoded = STANDARD.encode(blob);
    let mut text = String::from("-----BEGIN SSH SIGNATURE-----\n");
    for chunk in encoded.as_bytes().chunks(70) {
        text.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        text.push('\n');
    }
    text.push_str("-----END SSH SIGNATURE-----\n");
    text
}

/// Every member of the signature blob, so that a case can break exactly one.
#[derive(Clone)]
struct Parts {
    magic: Vec<u8>,
    version: u32,
    key_type: Vec<u8>,
    key: Vec<u8>,
    application: Vec<u8>,
    key_trailing: Vec<u8>,
    namespace: Vec<u8>,
    reserved: Vec<u8>,
    hash: Vec<u8>,
    signature_type: Vec<u8>,
    signature: Vec<u8>,
    flags: u8,
    counter: u32,
    inner_trailing: Vec<u8>,
    trailing: Vec<u8>,
}

impl Parts {
    /// The members of OpenSSH's signature by `sk_default` over the confirmation transcript.
    fn vector() -> Self {
        Self {
            magic: b"SSHSIG".to_vec(),
            version: 1,
            key_type: KEY_TYPE.as_bytes().to_vec(),
            key: hex::decode(SK_DEFAULT_PUBLIC).expect("hex"),
            application: APPLICATION.as_bytes().to_vec(),
            key_trailing: Vec::new(),
            namespace: NAMESPACE.as_bytes().to_vec(),
            reserved: Vec::new(),
            hash: b"sha512".to_vec(),
            signature_type: KEY_TYPE.as_bytes().to_vec(),
            signature: hex::decode(CONFIRM_SK_DEFAULT_SIGNATURE).expect("hex"),
            flags: CONFIRM_SK_DEFAULT_FLAGS,
            counter: CONFIRM_SK_DEFAULT_COUNTER,
            inner_trailing: Vec::new(),
            trailing: Vec::new(),
        }
    }

    fn key_blob(&self) -> Vec<u8> {
        let mut blob = string(&self.key_type);
        blob.extend(string(&self.key));
        blob.extend(string(&self.application));
        blob.extend_from_slice(&self.key_trailing);
        blob
    }

    fn blob(&self) -> Vec<u8> {
        let mut inner = string(&self.signature_type);
        inner.extend(string(&self.signature));
        inner.push(self.flags);
        inner.extend_from_slice(&self.counter.to_be_bytes());
        inner.extend_from_slice(&self.inner_trailing);
        let mut blob = self.magic.clone();
        blob.extend_from_slice(&self.version.to_be_bytes());
        blob.extend(string(&self.key_blob()));
        blob.extend(string(&self.namespace));
        blob.extend(string(&self.reserved));
        blob.extend(string(&self.hash));
        blob.extend(string(&inner));
        blob.extend_from_slice(&self.trailing);
        blob
    }

    fn read(&self) -> Result<SecurityKeySignature, CryptoError> {
        SecurityKeySignature::from_blob(&self.blob(), &key(SK_DEFAULT_LINE))
    }
}

fn enrolled_default() -> SecurityKey {
    key(SK_DEFAULT_LINE)
}

// ---------------------------------------------------------------------------------------------
// The outside vector
// ---------------------------------------------------------------------------------------------

#[test]
fn the_vector_transcripts_are_the_bytes_the_product_builds() {
    // The signed bytes are what the signing-transcript type builds from a domain and two elements,
    // so the vector tests that framing. The elements are stand-ins, not a real request or a real
    // declaration: the vector does not show the bytes of a real confirmation.
    let built = SigningTranscript::from_elements(
        CONFIRM_DOMAIN,
        vec![
            CanonicalValue::bytes((0..=255u8).collect::<Vec<u8>>()),
            CanonicalValue::text("enrolled_presence_signer"),
        ],
    );
    assert_eq!(hex::encode(built.as_bytes()), TRANSCRIPT_CONFIRM_HEX);
    let built = SigningTranscript::from_elements(
        ENROL_DOMAIN,
        vec![
            CanonicalValue::text("a fixed enrolment request"),
            CanonicalValue::text("a fixed declaration"),
        ],
    );
    assert_eq!(hex::encode(built.as_bytes()), TRANSCRIPT_ENROL_HEX);
    // The blob builder of these cases writes what OpenSSH wrote.
    let blob = STANDARD
        .decode(
            CONFIRM_SK_DEFAULT_ARMOUR
                .lines()
                .filter(|line| !line.starts_with("-----"))
                .collect::<String>(),
        )
        .expect("the vector armour is base64");
    assert_eq!(Parts::vector().blob(), blob);
    assert_eq!(armour(&blob), CONFIRM_SK_DEFAULT_ARMOUR);
}

#[test]
fn openssh_signature_verifies() {
    for (line, public, armour_text, signature, flags, counter) in [
        (
            SK_DEFAULT_LINE,
            SK_DEFAULT_PUBLIC,
            CONFIRM_SK_DEFAULT_ARMOUR,
            CONFIRM_SK_DEFAULT_SIGNATURE,
            CONFIRM_SK_DEFAULT_FLAGS,
            CONFIRM_SK_DEFAULT_COUNTER,
        ),
        (
            SK_VERIFY_LINE,
            SK_VERIFY_PUBLIC,
            CONFIRM_SK_VERIFY_ARMOUR,
            CONFIRM_SK_VERIFY_SIGNATURE,
            CONFIRM_SK_VERIFY_FLAGS,
            CONFIRM_SK_VERIFY_COUNTER,
        ),
    ] {
        // Through the members the vector lists in hex, with no reader in between.
        assert_eq!(
            verify_vector(public, APPLICATION, &confirm(), flags, counter, signature),
            Ok(()),
            "OpenSSH's signature verifies over the transcript it signed: {line}"
        );
        // And through the reader: what it takes from the armour verifies as well.
        let read = SecurityKeySignature::from_armour(armour_text, &key(line));
        assert_eq!(read, Ok(vector_signature(line, signature, flags, counter)));
        let read = read.expect("checked equal to the vector's members just above");
        assert_eq!(
            verify(
                read.key.public(),
                read.key.application(),
                &confirm(),
                read.flags,
                read.counter,
                &read.signature,
            ),
            Ok(()),
            "the reader's members verify"
        );
    }
    // The enrolment transcript has its own domain and verifies under it, for the same key.
    assert_eq!(
        SecurityKeySignature::from_armour(ENROL_SK_DEFAULT_ARMOUR, &key(SK_DEFAULT_LINE)),
        Ok(vector_signature(
            SK_DEFAULT_LINE,
            ENROL_SK_DEFAULT_SIGNATURE,
            CONFIRM_SK_DEFAULT_FLAGS,
            CONFIRM_SK_DEFAULT_COUNTER,
        )),
        "the enrolment signature's members are the vector's"
    );
    assert_eq!(
        verify_vector(
            SK_DEFAULT_PUBLIC,
            APPLICATION,
            &enrol(),
            CONFIRM_SK_DEFAULT_FLAGS,
            CONFIRM_SK_DEFAULT_COUNTER,
            ENROL_SK_DEFAULT_SIGNATURE,
        ),
        Ok(()),
        "an enrolment signature verifies over the enrolment transcript"
    );
}

#[test]
fn openssh_pubkey_line_and_fingerprint_match_ssh_keygen() {
    for (line, public, fingerprint) in [
        (SK_DEFAULT_LINE, SK_DEFAULT_PUBLIC, SK_DEFAULT_FINGERPRINT),
        (SK_VERIFY_LINE, SK_VERIFY_PUBLIC, SK_VERIFY_FINGERPRINT),
        (SK_NOTOUCH_LINE, SK_NOTOUCH_PUBLIC, SK_NOTOUCH_FINGERPRINT),
    ] {
        let parsed = key(line);
        assert_eq!(hex::encode(parsed.public().as_bytes()), public);
        assert_eq!(parsed.application(), APPLICATION);
        assert_eq!(parsed.fingerprint(), fingerprint);
        // A key named by its parts has the same fingerprint as the one read from the line.
        let named = SecurityKey::new(public_of(public), APPLICATION).expect("a named key");
        assert_eq!(named, parsed);
        assert_eq!(named.fingerprint(), fingerprint);
    }
}

#[test]
fn the_reader_returns_the_fields_openssh_wrote() {
    for (line, armour_text, signature, flags, counter) in [
        (
            SK_DEFAULT_LINE,
            PLAIN_SK_DEFAULT_ARMOUR,
            PLAIN_SK_DEFAULT_SIGNATURE,
            PLAIN_SK_DEFAULT_FLAGS,
            PLAIN_SK_DEFAULT_COUNTER,
        ),
        (
            SK_VERIFY_LINE,
            PLAIN_SK_VERIFY_ARMOUR,
            PLAIN_SK_VERIFY_SIGNATURE,
            PLAIN_SK_VERIFY_FLAGS,
            PLAIN_SK_VERIFY_COUNTER,
        ),
        (
            SK_NOTOUCH_LINE,
            PLAIN_SK_NOTOUCH_ARMOUR,
            PLAIN_SK_NOTOUCH_SIGNATURE,
            PLAIN_SK_NOTOUCH_FLAGS,
            PLAIN_SK_NOTOUCH_COUNTER,
        ),
        (
            SK_DEFAULT_LINE,
            CONFIRM_SK_DEFAULT_ARMOUR,
            CONFIRM_SK_DEFAULT_SIGNATURE,
            CONFIRM_SK_DEFAULT_FLAGS,
            CONFIRM_SK_DEFAULT_COUNTER,
        ),
        (
            SK_VERIFY_LINE,
            CONFIRM_SK_VERIFY_ARMOUR,
            CONFIRM_SK_VERIFY_SIGNATURE,
            CONFIRM_SK_VERIFY_FLAGS,
            CONFIRM_SK_VERIFY_COUNTER,
        ),
        (
            SK_NOTOUCH_LINE,
            CONFIRM_SK_NOTOUCH_ARMOUR,
            CONFIRM_SK_NOTOUCH_SIGNATURE,
            CONFIRM_SK_NOTOUCH_FLAGS,
            CONFIRM_SK_NOTOUCH_COUNTER,
        ),
    ] {
        // Every member the reader returns is the hex that the vector lists for that armour.
        assert_eq!(
            SecurityKeySignature::from_armour(armour_text, &key(line)),
            Ok(vector_signature(line, signature, flags, counter)),
            "{line}"
        );
    }
}

#[test]
fn openssh_signature_without_presence_is_refused() {
    // The no-touch key's signature is genuine and verifies in OpenSSH's own check; it carries no
    // presence flag, so this product refuses it before any cryptography.
    let read = SecurityKeySignature::from_armour(CONFIRM_SK_NOTOUCH_ARMOUR, &key(SK_NOTOUCH_LINE))
        .expect("armour reads");
    assert_eq!(read.flags, 0x00);
    let refused = verify(
        read.key.public(),
        APPLICATION,
        &confirm(),
        read.flags,
        read.counter,
        &read.signature,
    );
    assert!(matches!(
        refused,
        Err(CryptoError::SecurityKeyFlags { flags: 0 })
    ));
}

#[test]
fn a_changed_flag_byte_fails() {
    // The same signature with the other accepted flag byte: the flags are inside the signed blob.
    assert!(is_authentication_failure(&verify_vector(
        SK_DEFAULT_PUBLIC,
        APPLICATION,
        &confirm(),
        FLAG_USER_PRESENCE | FLAG_USER_VERIFICATION,
        CONFIRM_SK_DEFAULT_COUNTER,
        CONFIRM_SK_DEFAULT_SIGNATURE,
    )));
    assert!(is_authentication_failure(&verify_vector(
        SK_VERIFY_PUBLIC,
        APPLICATION,
        &confirm(),
        FLAG_USER_PRESENCE,
        CONFIRM_SK_VERIFY_COUNTER,
        CONFIRM_SK_VERIFY_SIGNATURE,
    )));
}

#[test]
fn a_changed_counter_fails() {
    for counter in [
        0,
        CONFIRM_SK_DEFAULT_COUNTER - 1,
        CONFIRM_SK_DEFAULT_COUNTER + 1,
        u32::MAX,
    ] {
        assert!(
            is_authentication_failure(&verify_vector(
                SK_DEFAULT_PUBLIC,
                APPLICATION,
                &confirm(),
                CONFIRM_SK_DEFAULT_FLAGS,
                counter,
                CONFIRM_SK_DEFAULT_SIGNATURE,
            )),
            "counter {counter:#x}"
        );
    }
}

#[test]
fn a_changed_application_fails() {
    for application in ["ssh:other", "ssh:kalareach ", "ssh:", "kalareach"] {
        assert!(
            is_authentication_failure(&verify_vector(
                SK_DEFAULT_PUBLIC,
                application,
                &confirm(),
                CONFIRM_SK_DEFAULT_FLAGS,
                CONFIRM_SK_DEFAULT_COUNTER,
                CONFIRM_SK_DEFAULT_SIGNATURE,
            )),
            "application {application:?}"
        );
    }
}

#[test]
fn a_changed_namespace_fails() {
    let verify_in = |namespace: &str| {
        verify_under(
            namespace,
            "sha512",
            &public_of(SK_DEFAULT_PUBLIC),
            APPLICATION,
            &confirm(),
            CONFIRM_SK_DEFAULT_FLAGS,
            CONFIRM_SK_DEFAULT_COUNTER,
            &signature_of(CONFIRM_SK_DEFAULT_SIGNATURE),
        )
    };
    // The control: the test-only verifier is the product's verifier when it is given the product's
    // namespace, so its refusals below are the namespace's.
    assert_eq!(
        verify_in(NAMESPACE),
        Ok(()),
        "the product's namespace verifies"
    );
    for namespace in [
        "other@kala.to",
        "git",
        "file",
        "",
        "kalareach-owner-confirm@kala.to ",
    ] {
        assert!(
            is_authentication_failure(&verify_in(namespace)),
            "namespace {namespace:?}"
        );
    }
}

#[test]
fn a_changed_hash_name_fails() {
    let verify_in = |hash_name: &str| {
        verify_under(
            NAMESPACE,
            hash_name,
            &public_of(SK_DEFAULT_PUBLIC),
            APPLICATION,
            &confirm(),
            CONFIRM_SK_DEFAULT_FLAGS,
            CONFIRM_SK_DEFAULT_COUNTER,
            &signature_of(CONFIRM_SK_DEFAULT_SIGNATURE),
        )
    };
    assert_eq!(
        verify_in("sha512"),
        Ok(()),
        "the tool's default hash verifies"
    );
    for hash_name in ["sha256", "SHA512", ""] {
        assert!(
            is_authentication_failure(&verify_in(hash_name)),
            "hash name {hash_name:?}"
        );
    }
}

#[test]
fn a_changed_message_fails() {
    // A confirmation signature is not an enrolment assertion and the reverse: the transcript's own
    // domain is inside the hashed message.
    assert!(is_authentication_failure(&verify_vector(
        SK_DEFAULT_PUBLIC,
        APPLICATION,
        &enrol(),
        CONFIRM_SK_DEFAULT_FLAGS,
        CONFIRM_SK_DEFAULT_COUNTER,
        CONFIRM_SK_DEFAULT_SIGNATURE,
    )));
    assert!(is_authentication_failure(&verify_vector(
        SK_DEFAULT_PUBLIC,
        APPLICATION,
        &confirm(),
        CONFIRM_SK_DEFAULT_FLAGS,
        CONFIRM_SK_DEFAULT_COUNTER,
        ENROL_SK_DEFAULT_SIGNATURE,
    )));
    // One bit of the transcript.
    let mut bytes = hex::decode(TRANSCRIPT_CONFIRM_HEX).expect("hex");
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    let changed = SigningTranscript::from_canonical_bytes(CONFIRM_DOMAIN, bytes);
    // The altered text is still a transcript of the same domain; it simply is not what was signed.
    let changed = changed.expect("the changed text is still a domain-separated array");
    assert!(is_authentication_failure(&verify_vector(
        SK_DEFAULT_PUBLIC,
        APPLICATION,
        &changed,
        CONFIRM_SK_DEFAULT_FLAGS,
        CONFIRM_SK_DEFAULT_COUNTER,
        CONFIRM_SK_DEFAULT_SIGNATURE,
    )));
}

#[test]
fn a_flipped_signature_bit_or_another_key_fails() {
    let signature = hex::decode(CONFIRM_SK_DEFAULT_SIGNATURE).expect("hex");
    for index in 0..signature.len() {
        let mut changed = signature.clone();
        changed[index] ^= 0x01;
        assert!(
            is_authentication_failure(&verify_vector(
                SK_DEFAULT_PUBLIC,
                APPLICATION,
                &confirm(),
                CONFIRM_SK_DEFAULT_FLAGS,
                CONFIRM_SK_DEFAULT_COUNTER,
                &hex::encode(changed),
            )),
            "signature byte {index}"
        );
    }
    // The other enrolled key's public key does not verify this key's signature.
    assert!(is_authentication_failure(&verify_vector(
        SK_VERIFY_PUBLIC,
        APPLICATION,
        &confirm(),
        CONFIRM_SK_DEFAULT_FLAGS,
        CONFIRM_SK_DEFAULT_COUNTER,
        CONFIRM_SK_DEFAULT_SIGNATURE,
    )));
}

// ---------------------------------------------------------------------------------------------
// The readers refuse what is not exactly OpenSSH's form
// ---------------------------------------------------------------------------------------------

/// The vector's base64 re-wrapped as a terminal might hand it over.
fn rewrapped(armour_text: &str, width: usize, line_end: &str) -> String {
    let encoded: String = armour_text
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let mut text = format!("-----BEGIN SSH SIGNATURE-----{line_end}");
    for chunk in encoded.as_bytes().chunks(width) {
        text.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        text.push_str(line_end);
    }
    text.push_str("-----END SSH SIGNATURE-----");
    text.push_str(line_end);
    text
}

#[test]
fn the_reader_takes_the_armour_in_the_forms_a_paste_arrives_in() {
    let enrolled = enrolled_default();
    let wanted = vector_signature(
        SK_DEFAULT_LINE,
        CONFIRM_SK_DEFAULT_SIGNATURE,
        CONFIRM_SK_DEFAULT_FLAGS,
        CONFIRM_SK_DEFAULT_COUNTER,
    );
    // The tool's own width is 70; a terminal or a mail client re-wraps at other widths and ends
    // its lines with a carriage return.
    for width in [1, 20, 64, 70, 76, 200, 1000] {
        for line_end in ["\n", "\r\n", "\r", " ", "\t", "\n\n", " \r\n "] {
            let text = rewrapped(CONFIRM_SK_DEFAULT_ARMOUR, width, line_end);
            assert_eq!(
                SecurityKeySignature::from_armour(&text, &enrolled),
                Ok(wanted.clone()),
                "width {width}, line end {line_end:?}"
            );
        }
    }
    // A paste that lost its last newline or gained blank lines and spaces around the end line.
    let bare = CONFIRM_SK_DEFAULT_ARMOUR.trim_end_matches('\n');
    assert_eq!(
        SecurityKeySignature::from_armour(bare, &enrolled),
        Ok(wanted.clone())
    );
    let padded = format!("{CONFIRM_SK_DEFAULT_ARMOUR}\n \t\r\n");
    assert_eq!(
        SecurityKeySignature::from_armour(&padded, &enrolled),
        Ok(wanted.clone())
    );
    // White space inside the base64, between its characters.
    let spaced = CONFIRM_SK_DEFAULT_ARMOUR
        .replacen("U1NIU0lH", "U1NI U0lH", 1)
        .replacen("AAAA", "A\tA AA", 1);
    assert_eq!(
        SecurityKeySignature::from_armour(&spaced, &enrolled),
        Ok(wanted)
    );
    // A public key line takes a comment, or none, and a line end.
    let without_comment = SK_DEFAULT_LINE
        .split(' ')
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        SecurityKey::from_public_key_line(&without_comment),
        Ok(enrolled.clone())
    );
    assert_eq!(
        SecurityKey::from_public_key_line(&format!("{SK_DEFAULT_LINE}\r\n")),
        Ok(enrolled.clone())
    );
    assert_eq!(
        SecurityKey::from_public_key_line(&format!("{SK_DEFAULT_LINE}\n")),
        Ok(enrolled)
    );
}

#[test]
fn the_reader_refuses_every_malformed_form() {
    let enrolled = enrolled_default();
    let valid = Parts::vector();
    let valid_blob = valid.blob();
    let read_armour = |text: &str| SecurityKeySignature::from_armour(text, &enrolled);
    let with = |change: &dyn Fn(&mut Parts)| {
        let mut parts = valid.clone();
        change(&mut parts);
        parts
    };

    // The armour's framing: the exact begin line, the exact end line, nothing but white space after
    // it, and something between.
    let good = CONFIRM_SK_DEFAULT_ARMOUR;
    assert!(good.contains("A==\n"), "the vector armour ends in padding");
    for (label, text) in [
        (
            "no begin line",
            good.replacen("-----BEGIN SSH SIGNATURE-----\n", "", 1),
        ),
        (
            "another begin line",
            good.replace("BEGIN SSH SIGNATURE", "BEGIN SSH SIGNATURES"),
        ),
        (
            "a begin line with a dash fewer",
            good.replacen("-----BEGIN", "----BEGIN", 1),
        ),
        ("begin line indented", format!(" {good}")),
        ("a blank line before the begin line", format!("\n{good}")),
        (
            "base64 on the begin line",
            good.replacen(
                "-----BEGIN SSH SIGNATURE-----\n",
                "-----BEGIN SSH SIGNATURE-----U1NI",
                1,
            ),
        ),
        (
            "no end line",
            good.replace("-----END SSH SIGNATURE-----\n", ""),
        ),
        (
            "another end line",
            good.replace("END SSH SIGNATURE", "END SSH SIGNATUR"),
        ),
        (
            "an end line cut short",
            good.replace("-----END SSH SIGNATURE-----", "-----END SSH SIGNATURE"),
        ),
        ("text after the end line", format!("{good}more\n")),
        (
            "a second signature after the end line",
            format!("{good}{good}"),
        ),
        (
            "a character after the end line",
            format!("{}x", good.trim_end()),
        ),
        (
            "an empty body",
            "-----BEGIN SSH SIGNATURE-----\n-----END SSH SIGNATURE-----\n".to_owned(),
        ),
        (
            "a white space only body",
            "-----BEGIN SSH SIGNATURE-----\n \r\n\t\n-----END SSH SIGNATURE-----\n".to_owned(),
        ),
        ("nothing", String::new()),
    ] {
        assert_eq!(form(read_armour(&text)), Some(FormFault::Armour), "{label}");
    }
    // The body: base64 and white space and no other character, and canonical base64.
    for (label, text) in [
        (
            "a character outside base64",
            good.replacen("U1NIU0lH", "U1NIU0l!", 1),
        ),
        (
            "a dash in the body",
            good.replacen("U1NIU0lH", "U1NIU0l-", 1),
        ),
        (
            "a non-breaking space",
            good.replacen("U1NIU0lH", "U1NI\u{a0}U0lH", 1),
        ),
        (
            "a wide space",
            good.replacen("U1NIU0lH", "U1NI\u{2003}U0lH", 1),
        ),
        (
            "a vertical tab",
            good.replacen("U1NIU0lH", "U1NI\u{b}U0lH", 1),
        ),
        ("a NUL", good.replacen("U1NIU0lH", "U1NI\0U0lH", 1)),
        ("no padding", good.replace("==\n", "\n")),
        ("too much padding", good.replace("==\n", "===\n")),
        (
            "padding in the middle",
            good.replacen("U1NIU0lH", "U1NI=0lH", 1),
        ),
        ("non-zero trailing bits", good.replace("A==\n", "B==\n")),
        (
            "a base64url character",
            good.replacen("U1NIU0lH", "U1NIU0l_", 1),
        ),
    ] {
        assert_eq!(form(read_armour(&text)), Some(FormFault::Base64), "{label}");
    }
    assert_eq!(
        form(read_armour(&"A".repeat(3000))),
        Some(FormFault::TooLong),
        "text over the limit"
    );

    // The magic, the version and the key.
    assert_eq!(
        form(with(&|p| p.magic = b"SSHSIX".to_vec()).read()),
        Some(FormFault::Magic)
    );
    assert_eq!(
        form(with(&|p| p.magic = b"sshsig".to_vec()).read()),
        Some(FormFault::Magic)
    );
    assert_eq!(
        form(with(&|p| p.version = 2).read()),
        Some(FormFault::Version)
    );
    assert_eq!(
        form(with(&|p| p.version = 0).read()),
        Some(FormFault::Version)
    );
    for (label, kind) in [
        ("another algorithm", "ssh-ed25519"),
        ("a certificate", "sk-ssh-ed25519-cert-v01@openssh.com"),
        (
            "a security-key ECDSA key",
            "sk-ecdsa-sha2-nistp256@openssh.com",
        ),
        (
            "the right type with a suffix",
            "sk-ssh-ed25519@openssh.comx",
        ),
        ("an empty type", ""),
    ] {
        let found = form(with(&|p| p.key_type = kind.as_bytes().to_vec()).read());
        assert_eq!(found, Some(FormFault::KeyType), "{label}");
    }
    for length in [0, 16, 31, 33, 64] {
        let found = form(with(&|p| p.key = vec![7; length]).read());
        assert_eq!(found, Some(FormFault::KeyLength), "a {length}-byte key");
    }
    for (label, application) in [
        ("an application without the prefix", b"kalareach".to_vec()),
        ("an empty application", Vec::new()),
        (
            "an application that is not text",
            vec![0x73, 0x73, 0x68, 0x3a, 0xff],
        ),
    ] {
        let found = form(with(&|p| p.application = application.clone()).read());
        assert_eq!(found, Some(FormFault::Application), "{label}");
    }
    assert_eq!(
        form(with(&|p| p.key_trailing = vec![0]).read()),
        Some(FormFault::Trailing),
        "a byte after the key's last field"
    );

    // The namespace, the reserved field, the hash name, the signature's own type and size.
    for namespace in [
        "git",
        "file",
        "",
        "KALAREACH-OWNER-CONFIRM@KALA.TO",
        "kalareach-owner-confirm@kala.to\0",
    ] {
        let found = form(with(&|p| p.namespace = namespace.as_bytes().to_vec()).read());
        assert_eq!(found, Some(FormFault::Namespace), "namespace {namespace:?}");
    }
    assert_eq!(
        form(with(&|p| p.reserved = vec![0]).read()),
        Some(FormFault::Reserved)
    );
    assert_eq!(
        form(with(&|p| p.reserved = b"x".to_vec()).read()),
        Some(FormFault::Reserved)
    );
    for hash in ["sha256", "SHA512", "sha512 ", ""] {
        let found = form(with(&|p| p.hash = hash.as_bytes().to_vec()).read());
        assert_eq!(found, Some(FormFault::Hash), "hash {hash:?}");
    }
    for kind in ["ssh-ed25519", "sk-ssh-ed25519-cert-v01@openssh.com", ""] {
        let found = form(with(&|p| p.signature_type = kind.as_bytes().to_vec()).read());
        assert_eq!(
            found,
            Some(FormFault::SignatureType),
            "signature type {kind:?}"
        );
    }
    for length in [0, 32, 63, 65, 96] {
        let found = form(with(&|p| p.signature = vec![9; length]).read());
        assert_eq!(
            found,
            Some(FormFault::SignatureLength),
            "a {length}-byte signature"
        );
    }

    // Trailing bytes, after the signature's counter and after the whole blob.
    assert_eq!(
        form(with(&|p| p.inner_trailing = vec![0]).read()),
        Some(FormFault::Trailing)
    );
    assert_eq!(
        form(with(&|p| p.inner_trailing = vec![0; 4]).read()),
        Some(FormFault::Trailing)
    );
    assert_eq!(
        form(with(&|p| p.trailing = vec![0]).read()),
        Some(FormFault::Trailing)
    );
    assert_eq!(
        form(with(&|p| p.trailing = b"SSHSIG".to_vec()).read()),
        Some(FormFault::Trailing)
    );

    // A signature by another key than the enrolled one.
    let other = key(SK_VERIFY_LINE);
    assert_eq!(
        form(SecurityKeySignature::from_blob(&valid_blob, &other)),
        Some(FormFault::OtherKey)
    );
    let other_application = SecurityKey::new(public_of(SK_DEFAULT_PUBLIC), "ssh:another").unwrap();
    assert_eq!(
        form(SecurityKeySignature::from_blob(
            &valid_blob,
            &other_application
        )),
        Some(FormFault::OtherKey)
    );

    // Lengths. One over a field's limit is refused as too long, with no data to read; one inside
    // the limit but past the end is refused as truncated; at the limit the field is read.
    let prefix_to_namespace = |namespace_length: &[u8]| {
        let mut blob = b"SSHSIG".to_vec();
        blob.extend_from_slice(&1u32.to_be_bytes());
        blob.extend(string(&valid.key_blob()));
        blob.extend_from_slice(namespace_length);
        blob
    };
    assert_eq!(
        form(SecurityKeySignature::from_blob(
            &prefix_to_namespace(&u32::MAX.to_be_bytes()),
            &enrolled
        )),
        Some(FormFault::TooLong),
        "a four-gigabyte namespace"
    );
    assert_eq!(
        form(SecurityKeySignature::from_blob(
            &prefix_to_namespace(&129u32.to_be_bytes()),
            &enrolled
        )),
        Some(FormFault::TooLong),
        "a namespace one over the field limit"
    );
    let mut short = prefix_to_namespace(&100u32.to_be_bytes());
    short.extend_from_slice(b"short");
    assert_eq!(
        form(SecurityKeySignature::from_blob(&short, &enrolled)),
        Some(FormFault::Truncated),
        "a length past the end of the data"
    );
    assert_eq!(
        form(with(&|p| p.namespace = vec![b'a'; 128]).read()),
        Some(FormFault::Namespace),
        "a namespace at the field limit is read, and is the wrong one"
    );
    assert_eq!(
        form(with(&|p| p.namespace = vec![b'a'; 129]).read()),
        Some(FormFault::TooLong),
        "a namespace one over the limit"
    );
    let mut huge_key = b"SSHSIG".to_vec();
    huge_key.extend_from_slice(&1u32.to_be_bytes());
    huge_key.extend_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(
        form(SecurityKeySignature::from_blob(&huge_key, &enrolled)),
        Some(FormFault::TooLong),
        "a four-gigabyte key blob"
    );
    // Every proper prefix of a valid blob is refused as truncated, and the whole blob reads.
    for length in 0..valid_blob.len() {
        assert_eq!(
            form(SecurityKeySignature::from_blob(
                &valid_blob[..length],
                &enrolled
            )),
            Some(FormFault::Truncated),
            "a blob cut at {length} bytes"
        );
    }
    assert!(SecurityKeySignature::from_blob(&valid_blob, &enrolled).is_ok());
    // One changed byte anywhere never panics: it is refused, or it is a different signature.
    for index in 0..valid_blob.len() {
        let mut changed = valid_blob.clone();
        changed[index] ^= 0xff;
        let _ = SecurityKeySignature::from_blob(&changed, &enrolled);
    }

    // The public key line.
    let blob_text = SK_DEFAULT_LINE.split(' ').nth(1).expect("a blob");
    let line_with = |kind: &str, blob: &str| format!("{kind} {blob} comment");
    assert_eq!(
        form(SecurityKey::from_public_key_line(&line_with(
            "ssh-ed25519",
            blob_text
        ))),
        Some(FormFault::KeyType),
        "another algorithm in the line"
    );
    assert_eq!(
        form(SecurityKey::from_public_key_line(&line_with(
            "sk-ssh-ed25519-cert-v01@openssh.com",
            blob_text
        ))),
        Some(FormFault::KeyType),
        "a certificate in the line"
    );
    assert_eq!(
        form(SecurityKey::from_public_key_line(&format!(
            "no-touch-required {SK_DEFAULT_LINE}"
        ))),
        Some(FormFault::KeyType),
        "an options prefix"
    );
    let inner_other = {
        let mut parts = valid.clone();
        parts.key_type = b"ssh-ed25519".to_vec();
        STANDARD.encode(parts.key_blob())
    };
    assert_eq!(
        form(SecurityKey::from_public_key_line(&line_with(
            KEY_TYPE,
            &inner_other
        ))),
        Some(FormFault::KeyType),
        "the line's type differing from the blob's"
    );
    let trailing = {
        let mut parts = valid.clone();
        parts.key_trailing = vec![1];
        STANDARD.encode(parts.key_blob())
    };
    assert_eq!(
        form(SecurityKey::from_public_key_line(&line_with(
            KEY_TYPE, &trailing
        ))),
        Some(FormFault::Trailing)
    );
    assert_eq!(
        form(SecurityKey::from_public_key_line(KEY_TYPE)),
        Some(FormFault::KeyLine),
        "no blob"
    );
    assert_eq!(
        form(SecurityKey::from_public_key_line("")),
        Some(FormFault::KeyLine),
        "nothing"
    );
    assert_eq!(
        form(SecurityKey::from_public_key_line(&format!(
            "{SK_DEFAULT_LINE}\n{SK_VERIFY_LINE}\n"
        ))),
        Some(FormFault::KeyLine),
        "two lines"
    );
    assert_eq!(
        form(SecurityKey::from_public_key_line(&line_with(
            KEY_TYPE, "!!!!"
        ))),
        Some(FormFault::Base64)
    );
    assert_eq!(
        form(SecurityKey::from_public_key_line(&line_with(
            KEY_TYPE,
            &"A".repeat(4000)
        ))),
        Some(FormFault::TooLong)
    );
    assert_eq!(
        form(SecurityKey::from_public_key_line(&line_with(
            KEY_TYPE,
            &STANDARD.encode(&valid.key_blob()[..20])
        ))),
        Some(FormFault::Truncated),
        "a blob cut inside a field"
    );
    // A key named by its parts refuses an application without the prefix too.
    assert_eq!(
        form(SecurityKey::new(public_of(SK_DEFAULT_PUBLIC), "kalareach")),
        Some(FormFault::Application)
    );
    assert_eq!(
        form(SecurityKey::new(
            public_of(SK_DEFAULT_PUBLIC),
            &format!("ssh:{}", "a".repeat(200))
        )),
        Some(FormFault::Application)
    );
}

// ---------------------------------------------------------------------------------------------
// The software stand-in and the reader agree
// ---------------------------------------------------------------------------------------------

#[test]
fn the_software_signer_and_the_reader_agree_on_the_flag_matrix() {
    for flags in 0..=255u8 {
        let signer = SoftwareSecurityKey::generate(APPLICATION, flags, 7).expect("a stand-in key");
        let enrolled = SecurityKey::from_public_key_line(&signer.public_key_line())
            .expect("the stand-in's public key line reads");
        assert_eq!(enrolled, signer.key());
        let text = signer.armour(&confirm()).expect("the stand-in signs");
        let read = SecurityKeySignature::from_armour(&text, &enrolled)
            .expect("the reader reads the stand-in's armour");
        assert_eq!(
            read,
            signer.sign(&confirm()).expect("signs"),
            "flags {flags:#04x}"
        );
        assert_eq!((read.flags, read.counter), (flags, 7));
        let verified = verify(
            read.key.public(),
            read.key.application(),
            &confirm(),
            read.flags,
            read.counter,
            &read.signature,
        );
        if flags == 0x01 || flags == 0x05 {
            assert!(presence_flags_accepted(flags));
            assert_eq!(verified, Ok(()), "flags {flags:#04x}");
        } else {
            assert!(!presence_flags_accepted(flags), "flags {flags:#04x}");
            assert!(
                matches!(verified, Err(CryptoError::SecurityKeyFlags { flags: refused }) if refused == flags),
                "flags {flags:#04x}: {verified:?}"
            );
        }
    }
}

#[test]
fn the_counter_is_bound_and_never_ordered() {
    // A lower counter after a higher one verifies: the host carries the counter and does not order
    // it. A counter other than the one signed does not.
    for counter in [0, 1, 5, 0x1234_5678, u32::MAX, 3, 0] {
        let signer = SoftwareSecurityKey::generate(APPLICATION, 0x01, counter).expect("a key");
        let signed = signer.sign(&confirm()).expect("signs");
        assert_eq!(
            verify(
                signed.key.public(),
                APPLICATION,
                &confirm(),
                signed.flags,
                signed.counter,
                &signed.signature,
            ),
            Ok(()),
            "a signature verifies whatever its counter"
        );
        let other = counter.wrapping_add(1);
        assert!(is_authentication_failure(&verify(
            signed.key.public(),
            APPLICATION,
            &confirm(),
            signed.flags,
            other,
            &signed.signature,
        )));
    }
}
