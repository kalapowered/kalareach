// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A Windows release carries Microsoft's newer ConPTY inside the program: set `KR_CONPTY_DIR` to a
//! folder with its `conpty.dll` and `OpenConsole.exe`. Without it, the one in Windows is used.

use std::path::PathBuf;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(bundled_conpty)");
    println!("cargo::rerun-if-env-changed=KR_CONPTY_DIR");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let (Some(from), Some(out)) = (std::env::var_os("KR_CONPTY_DIR"), std::env::var_os("OUT_DIR"))
    else {
        return;
    };
    let (from, out) = (PathBuf::from(from), PathBuf::from(out));
    // Names the folder that the files are unpacked to, so that two versions never share one.
    let mut id = 0xcbf2_9ce4_8422_2325_u64;
    for name in ["conpty.dll", "OpenConsole.exe"] {
        let file = from.join(name);
        println!("cargo::rerun-if-changed={}", file.display());
        let bytes = std::fs::read(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        for byte in &bytes {
            id = (id ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
        }
        std::fs::write(out.join(name), bytes).expect("the build folder can be written");
    }
    println!("cargo::rustc-env=KR_CONPTY_ID={id:016x}");
    println!("cargo::rustc-cfg=bundled_conpty");
}
