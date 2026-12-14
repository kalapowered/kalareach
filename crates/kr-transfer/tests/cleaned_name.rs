//! The name a phone is shown for an offered file ([`kr_protocol::offer::cleaned_name`]) must pass
//! the destination's own name test ([`kr_transfer::RelativeName`]) for every input, so that a file
//! saved under it is one file in one place on every platform.

use kr_protocol::offer::{
    OFFER_NAME_FALLBACK, OFFER_NAME_MAX_BYTES, check_offered_name, cleaned_name,
};
use kr_transfer::RelativeName;

/// The inputs of the cleaned name's golden cases, and the ones that broke an earlier rule while it
/// was written: each is cleaned, and the result must be accepted as a name of one component.
fn corpus() -> Vec<Vec<u8>> {
    let mut inputs: Vec<Vec<u8>> = [
        "",
        ".",
        "..",
        "...",
        "   ",
        "..\u{200B}",
        "report\u{202E}fdp.exe",
        "\u{200E}a\u{200F}.txt",
        "..\u{1160}",
        "a\u{17B4}\u{17B5}b",
        "CO\u{180B}\u{180C}\u{180D}\u{180F}N.txt",
        "a\u{2065}\u{FFF0}\u{FFF8}b",
        "\u{E0000}\u{E0100}\u{E01EF}\u{E0FFF}",
        "report\u{E0100}.pdf",
        "\u{1161}e\u{0301}.txt",
        "aux.c",
        "AUX",
        "nul .txt",
        "com\u{00B9}.txt",
        "COM1.",
        "con",
        "lpt9.log",
        "report. ",
        "name.txt. .",
        "a/b\\c:d.txt",
        "a<b>c\"d|e?f*g",
        "../../etc/passwd",
        "C:",
        "C:name",
        ".hidden",
        "my report.pdf",
        "caf\u{00E9}.txt",
        "\u{FEFF}bom.txt",
        "tab\tname",
        "line\nbreak",
    ]
    .iter()
    .map(|text| text.as_bytes().to_vec())
    .collect();
    // A cut followed by a trim can leave a device name.
    inputs.push(format!("con{}abc.txt", " ".repeat(118)).into_bytes());
    inputs.push(format!("aux{}x", " ".repeat(117)).into_bytes());
    inputs.push(b"a\0b.txt".to_vec());
    inputs.push(b"caf\xE9.txt".to_vec());
    inputs.push(vec![0xFF; 300]);
    for stem in [OFFER_NAME_MAX_BYTES - 1, OFFER_NAME_MAX_BYTES, 200, 4_000] {
        inputs.push("a".repeat(stem).into_bytes());
        inputs.push(format!("{}.{}", "a".repeat(stem), "e".repeat(15)).into_bytes());
        inputs.push(format!("{}.{}", "a".repeat(stem), "e".repeat(16)).into_bytes());
        inputs.push(format!("{}\u{00E9}.txt", "a".repeat(stem)).into_bytes());
        inputs.push(format!("{} {}", "a".repeat(stem), "b".repeat(5)).into_bytes());
        inputs.push(format!("{}.", "a".repeat(stem)).into_bytes());
    }
    inputs
}

#[test]
fn a_cleaned_name_passes_the_destinations_own_name_test_for_every_input() {
    let mut refused = Vec::new();
    let mut too_long = Vec::new();
    for input in corpus() {
        let cleaned = cleaned_name(&input);
        if RelativeName::parse(&cleaned).is_err() {
            refused.push(cleaned.chars().take(40).collect::<String>());
        }
        if cleaned.len() > OFFER_NAME_MAX_BYTES {
            too_long.push(cleaned.len());
        }
        if cleaned != OFFER_NAME_FALLBACK {
            // A name that is not the fallback is one component.
            assert!(
                !cleaned.contains('/') && !cleaned.contains('\\'),
                "a separator survived in {cleaned:?}"
            );
        }
    }
    assert!(
        refused.is_empty(),
        "cleaned names the destination refuses: {refused:?}"
    );
    assert!(
        too_long.is_empty(),
        "cleaned names past the bound: {too_long:?}"
    );
}

#[test]
fn every_cleaned_name_in_the_corpus_passes_the_offer_decoder_check() {
    for (index, input) in corpus().iter().enumerate() {
        let cleaned = cleaned_name(input);
        assert_eq!(
            cleaned_name(cleaned.as_bytes()),
            cleaned,
            "corpus entry {index}"
        );
        assert_eq!(check_offered_name(&cleaned), Ok(()), "corpus entry {index}");
    }
}
