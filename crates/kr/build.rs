// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! On Windows, `kr.exe` says who it is: the company, the product, the version and the icon that
//! Windows shows for it, as programs do. Built elsewhere for Windows, it has none of them.

fn main() {
    windows_resource();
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
