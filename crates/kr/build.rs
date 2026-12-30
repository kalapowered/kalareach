// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Packs the licences that `kr licences` prints. On Windows, `kr.exe` also says who it is: the company,
//! the product, the version and the icon that Windows shows for it, as programs do. Built elsewhere
//! for Windows, it has none of them.

use flate2::{Compression, write::GzEncoder};
use std::io::Write;

fn main() {
    licences();
    windows_resource();
}

fn licences() {
    let start = "KalaReach is free software. This is its licence, with an exception for plugins.\n\
                 Below it are the notices of the work by others that is in kr and its plugins.\n";
    let mut text = start.to_owned();
    // Our own first. scripts/kr-licences.py writes the last one.
    for file in ["../../PLUGIN-EXCEPTION", "../../LICENSE", "licences.txt"] {
        println!("cargo::rerun-if-changed={file}");
        text.push('\n');
        text.push_str(&std::fs::read_to_string(file).expect(file));
    }
    let out = std::env::var("OUT_DIR").expect("cargo says where") + "/licences.gz";
    let out = std::fs::File::create(out).expect("it can be written there");
    let mut packed = GzEncoder::new(out, Compression::best());
    packed.write_all(text.as_bytes()).and_then(|()| packed.finish()).expect("the disk has room");
}

fn windows_resource() {
    println!("cargo::rerun-if-env-changed=KR_VERSION");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // The resource compiler comes with the Windows SDK.
    if !cfg!(windows) {
        println!("cargo::warning=built without its version and icon, which only Windows can add");
        return;
    }
    let version = std::env::var("KR_VERSION")
        .or_else(|_| std::env::var("CARGO_PKG_VERSION"))
        .expect("cargo says the version");
    // Windows counts in four parts of 16 bits.
    let mut parts = version.split('.').map(|part| part.parse::<u64>().unwrap_or(0));
    let [major, minor, patch] = std::array::from_fn(|_| parts.next().unwrap_or(0));
    let number = major << 48 | minor << 32 | (patch & 0xffff) << 16 | patch >> 16;
    let icon = "../../brand/windows/kalareach.ico";
    println!("cargo::rerun-if-changed={icon}");
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon(icon)
        .set("CompanyName", kr_brand::COMPANY)
        .set("ProductName", kr_brand::NAME)
        .set("FileDescription", kr_brand::NAME)
        .set("Comments", "Your terminals and coding agents on your phone")
        .set("LegalCopyright", &format!("Copyright {}, GPL-3.0-or-later", kr_brand::COMPANY))
        .set("InternalName", "kr")
        .set("OriginalFilename", "kr.exe")
        .set("FileVersion", &version)
        .set("ProductVersion", &version)
        .set_version_info(winresource::VersionInfo::FILEVERSION, number)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, number);
    resource.compile().expect("the resource compiler of the Windows SDK runs");
}
