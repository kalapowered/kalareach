//! Cases of the limits input.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::limits::limits_at;
use crate::releases::git_in;

const RECORD: &str = "crates/kr-protocol/retained/0.78/limits.json";
const RELEASE: &str = "crates/kr-protocol/retained/0.78/RELEASE";

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn the_text_of_the_head_equals_the_retained_record_for_every_limit() {
    let checkout = checkout();
    let record = git_in(&checkout, &["show", &format!("HEAD:{RECORD}")]).expect("the record");
    let record: BTreeMap<String, String> = serde_json::from_str(&record).expect("name and text");
    let release = git_in(&checkout, &["show", &format!("HEAD:{RELEASE}")]).expect("the release");
    let commit = release
        .lines()
        .find_map(|line| line.strip_prefix("commit="))
        .expect("a commit");
    let read = limits_at(&checkout, commit).expect("the limits");
    let missing: Vec<&String> = record
        .keys()
        .filter(|name| !read.contains_key(*name))
        .collect();
    let extra: Vec<&String> = read
        .keys()
        .filter(|name| !record.contains_key(*name))
        .collect();
    // The record keeps the last definition of a name that is defined twice.
    let different: Vec<(&String, &String, &String)> = record
        .iter()
        .filter_map(|(name, text)| {
            let got = read.get(name).and_then(|texts| texts.last());
            got.filter(|got| *got != text).map(|got| (name, text, got))
        })
        .collect();
    assert!(missing.is_empty(), "missing {missing:?}");
    assert!(extra.is_empty(), "extra {extra:?}");
    assert!(different.is_empty(), "different {different:?}");
    assert!(record.len() > 100, "{}", record.len());
}
