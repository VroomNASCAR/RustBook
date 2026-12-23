//! Embeds the RustBook logo and version metadata as a Windows executable
//! resource so RustBook.exe shows the app logo instead of the default icon.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/rustbook.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    embed_windows_icon();
}

fn embed_windows_icon() {
    use std::env;
    use std::path::Path;

    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/rustbook.ico");
    let version = env!("CARGO_PKG_VERSION");
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon(&icon.to_string_lossy());
    resource.set("ProductName", "RustBook");
    resource.set("FileDescription", "RustBook");
    resource.set("OriginalFilename", "RustBook.exe");
    resource.set("InternalName", "RustBook");
    resource.set("FileVersion", version);
    resource.set("ProductVersion", version);
    if let Err(error) = resource.compile() {
        panic!("Could not embed the RustBook Windows icon: {error}");
    }
}
