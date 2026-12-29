// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Puts the files of `plugins/`, the copy of the plugins repository, into the program.

use std::fmt::Write;
use std::path::PathBuf;

fn main() {
    println!("cargo::rerun-if-changed=plugins");
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("plugins");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".toml"))
        .collect();
    names.sort();
    let mut code = String::from("const EMBEDDED: &[(&str, &str)] = &[\n");
    for name in names {
        let path = dir.join(&name);
        writeln!(code, "    ({name:?}, include_str!({:?})),", path.to_str().unwrap()).unwrap();
    }
    // The number of the set: the signed list replaces it only with a higher one.
    let serial: u64 = std::fs::read_to_string(dir.join("SERIAL")).unwrap().trim().parse().unwrap();
    write!(code, "];\n\npub const SERIAL: u64 = {serial};\n").unwrap();
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("plugins.rs");
    std::fs::write(out, code).unwrap();
}
