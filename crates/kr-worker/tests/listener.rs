//! The local listener and bridge registration.

use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::{ApplicationInstanceId, LaunchProfileId};
use kr_protocol::scalars::Uuid;
use kr_worker::broker::{BridgeHello, ListenerAddress, Registration, listener::BROWSER_HEADERS};

const CREDENTIAL: [u8; 32] = [9; 32];

fn instance() -> ApplicationInstanceId {
    ApplicationInstanceId::new(Uuid::from_bytes([2; 16]))
}

fn process(pid: u64, start: u64) -> ProcessStartIdentity {
    ProcessStartIdentity::new(pid, ProcessStartSource::MacosProcBsdInfo, start)
}

fn registration(address: ListenerAddress) -> Registration {
    Registration::new(
        address,
        LaunchProfileId::new("lp-1").expect("valid"),
        instance(),
        process(41, 900),
        std::path::PathBuf::from("/run/kr/a/credential"),
    )
}

fn hello() -> BridgeHello {
    BridgeHello {
        credential: kr_crypto::secret::SecretVec::new(CREDENTIAL.to_vec()),
        process: process(41, 900),
        environment_session_id: Some("KR_SESSION=abc".to_owned()),
    }
}

/// KR-REQ-12.14: the listener is private, refuses a browser, is never an address a relay could
/// carry, and keeps credentials out of what anybody reads.
#[test]
fn kr_req_12_14_the_address_is_private_browsers_are_refused_and_nothing_printed_carries_a_credential()
 {
    let name: String = kr_ipc::new_uuid()
        .to_string()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(8)
        .collect();
    let directory = std::env::temp_dir().join(format!("kr-l-{name}"));
    kr_ipc::paths::create_private_directory(&directory).expect("a private directory is made");

    // A private socket on Unix and a named pipe on Windows. Either way the address is local, and
    // it is refused before it is published if it is not.
    let address = ListenerAddress::for_launch(&directory).expect("an address is chosen");
    assert!(address.is_local());
    address.require_local().expect("it is local");
    assert!(
        ListenerAddress::NamedPipe(r"\\host\pipe\x".to_owned())
            .require_local()
            .is_err(),
        "an address something else could reach is never published"
    );
    if cfg!(unix) {
        assert!(matches!(address, ListenerAddress::PrivateSocket(_)));
    } else {
        assert!(matches!(address, ListenerAddress::NamedPipe(_)));
    }

    // Nothing a browser sends gets in.
    for header in BROWSER_HEADERS {
        assert!(
            kr_worker::broker::reject_browser_origin([(*header, "https://example.test")]).is_err(),
            "{header} disqualifies a connection"
        );
    }
    kr_worker::broker::reject_browser_origin([("content-type", "application/json")])
        .expect("a native client's own headers are fine");

    // What a failure logs carries no credential.
    let registration = registration(address.clone());
    let rendered = format!("{:?}", hello());
    assert!(rendered.contains("credential: \"<redacted>\""));
    assert!(
        !rendered.contains("09, 09"),
        "{rendered} carries the credential it received"
    );

    // And nothing a person or a diagnostic reads carries the credential.
    let diagnostic = address.for_diagnostics();
    let file = registration.to_file();
    // The credential is judged by its whole text: the address carries a random name and the file
    // carries numbers, so any short run of digits can turn up in them by chance.
    let secret = CREDENTIAL
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    for rendering in [&diagnostic, &file] {
        assert!(!rendering.contains(&secret), "{rendering} carries a secret");
        assert!(
            !rendering.contains('@'),
            "a credential never travels in a URL"
        );
    }
    assert!(!diagnostic.to_ascii_lowercase().contains("credential"));
    assert!(
        file.lines()
            .filter(|line| line.to_ascii_lowercase().contains("credential"))
            .all(|line| line == "credential=/run/kr/a/credential"),
        "the registration names the file the exchange is in, and nothing else about it: {file}"
    );
    let _ = std::fs::remove_dir_all(&directory);
}
