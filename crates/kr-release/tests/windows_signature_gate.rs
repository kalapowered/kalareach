//! The Windows signature gate, `scripts/verify-windows-signatures.ps1`, tried by the script that
//! tests it, `scripts/check-windows-signature-gate.ps1`, on a Windows machine.
//!
//! The script drives the gate with real files, one condition at a time: an empty directory, a file
//! with no signature, a signature that nothing trusts, the same without a timestamp, a trusted
//! signature of another publisher, a file altered after it was signed and a signed PowerShell
//! module, and it holds the gate to accepting an executable and a PowerShell file that Microsoft
//! signed and timestamped, since a gate proved only against failures has not been shown to accept
//! anything. The untrusted fixtures are signed by a certificate the script makes in the current
//! user's store and removes, with its key, before it returns.
//!
//! What this shows is the gate's refusals on stand-ins. It checks no file of a release: no signed
//! Windows archive, the release's own signing identity and the signature on a release manifest are
//! not here. The script asks one of two public timestamping services for the timestamped fixtures
//! (`timestamp.acs.microsoft.com`, then `timestamp.digicert.com`) and stops with an error when
//! neither answers, so a run with no route to either fails for that reason and not the gate's.

#![cfg(windows)]

use std::path::Path;
use std::process::Command;

/// What the script prints, by name, when a condition holds: each of these is one line `PASS <name>`.
const PASSES: [&str; 11] = [
    "an empty directory is refused",
    "a file with no signature is refused as unsigned",
    "a signature that does not chain to a trusted root is refused as untrusted",
    "a signature made by another publisher is refused as wrong-publisher",
    "a signature with no timestamp is refused as untimestamped",
    "a signed PowerShell module is read as signed, and refused on its signer",
    "a signed and timestamped executable is accepted and recorded",
    "a trusted executable signed by somebody else is refused as wrong-publisher",
    "a signed and timestamped PowerShell file is accepted and recorded",
    "a trusted PowerShell file signed by somebody else is refused as wrong-publisher",
    "a file altered after it was signed is refused",
];

/// KR-REQ-07.86, the part about checking every signed executable and module of a Windows release:
/// the gate refuses each condition the script plants, and accepts the two files that are signed
/// and timestamped as the gate requires.
///
/// The case runs the script from the checkout and reads what it prints: the exit status is zero,
/// every one of the eleven conditions is reported as passing by its name, none is reported as
/// failing and the script's own count ends at no failure. The two controls are among the eleven,
/// so a machine that has no signed and timestamped file to accept fails the case.
#[test]
fn the_windows_signature_gate_refuses_what_it_is_there_to_refuse() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("scripts/check-windows-signature-gate.ps1");
    let output = Command::new("pwsh")
        .args(["-NoProfile", "-File"])
        .arg(&script)
        .output()
        .expect("pwsh starts");
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    let errors = String::from_utf8_lossy(&output.stderr).into_owned();

    assert!(
        output.status.success(),
        "the script did not pass: {:?}\n{printed}\n{errors}",
        output.status
    );
    for name in PASSES {
        assert!(
            printed
                .lines()
                .any(|line| line.trim_end() == format!("PASS {name}")),
            "the script does not report `{name}` as passing:\n{printed}"
        );
    }
    assert!(
        !printed.lines().any(|line| line.starts_with("FAIL ")),
        "the script reports a failing condition:\n{printed}"
    );
    assert!(
        printed.contains(&format!("{} passed, 0 failed.", PASSES.len())),
        "the script's own count is not every condition and no failure:\n{printed}"
    );
}
