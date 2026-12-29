// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Puts the files of `plugins/`, the copy of the plugins repository, into the program. On Windows,
//! `kr.exe` also says who it is: the company, the product, the version and the icon that Windows
//! shows for it, as programs do. Built elsewhere for Windows, it has none of them.

use std::fmt::Write;
use std::path::PathBuf;

fn main() {
    plugins();
    windows_resource();
}

fn plugins() {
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
