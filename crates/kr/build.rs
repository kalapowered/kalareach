// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Puts the modules of the plugins that are code into the program. On Windows, `kr.exe` also says
//! who it is: the company, the product, the version and the icon that Windows shows for it, as
//! programs do. Built elsewhere for Windows, it has none of them.

use flate2::{Compression, write::ZlibEncoder};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    modules();
    windows_resource();
}

/// The plugins that are code: the modules in the folder that `KR_PLUGINS` names, compressed. A build
/// without it needs no second compiler, and has them linked in.
fn modules() {
    println!("cargo::rustc-check-cfg=cfg(modules)");
    println!("cargo::rerun-if-env-changed=KR_PLUGINS");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let mut code = String::from("const MODULES: &[(&str, &[u8])] = &[\n");
    if let Some(folder) = std::env::var_os("KR_PLUGINS") {
        println!("cargo::rustc-cfg=modules");
        for (id, bytes) in modules_in(Path::new(&folder)) {
            let small = out.join(format!("{id}.wasm.z"));
            let mut to = ZlibEncoder::new(File::create(&small).unwrap(), Compression::best());
            to.write_all(&bytes).unwrap();
            to.finish().unwrap();
            writeln!(code, "    ({id:?}, include_bytes!({:?})),", small.to_str().unwrap()).unwrap();
        }
    }
    code.push_str("];\n");
    std::fs::write(out.join("modules.rs"), code).unwrap();
}

/// By their names, so that the same modules always make the same program.
fn modules_in(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    println!("cargo::rerun-if-changed={}", folder.display());
    let files = std::fs::read_dir(folder).expect("KR_PLUGINS names a folder");
    let paths = files.map(|entry| entry.unwrap().path());
    let modules = paths.filter(|path| path.extension().is_some_and(|end| end == "wasm"));
    let found: BTreeMap<_, _> = modules
        .map(|path| {
            println!("cargo::rerun-if-changed={}", path.display());
            let id = path.file_stem().unwrap().to_str().expect("an id is plain text").to_owned();
            (id, std::fs::read(&path).unwrap())
        })
        .collect();
    assert!(!found.is_empty(), "there is no module in {}", folder.display());
    found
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
