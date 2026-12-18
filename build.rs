//! Embed Windows PE resources (icon, manifest, and VERSIONINFO) when building
//! for Windows targets. Native non-Windows builds skip resource compilation.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/mopper.ico");
    println!("cargo:rerun-if-changed=packaging/mopper.manifest");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_icon("packaging/mopper.ico")
        .set_manifest_file("packaging/mopper.manifest")
        .set("ProductName", "Mopper")
        .set("FileDescription", env!("CARGO_PKG_DESCRIPTION"))
        .set("ProductVersion", env!("CARGO_PKG_VERSION"))
        .set("FileVersion", env!("CARGO_PKG_VERSION"))
        .set("OriginalFilename", "mopper.exe")
        .set("InternalName", env!("CARGO_PKG_NAME"));

    if let Err(err) = res.compile() {
        eprintln!("Failed to compile Windows resources: {err}");
        std::process::exit(1);
    }
}
