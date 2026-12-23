//! Embeds the RustBook logo, application manifest, and version metadata as
//! Windows executable resources so RustBook.exe looks and behaves like a
//! standard desktop application.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/rustbook.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    embed_windows_resources();
}

fn embed_windows_resources() {
    use std::env;
    use std::path::Path;

    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/rustbook.ico");
    let version = env!("CARGO_PKG_VERSION");
    let manifest_version = format!("{version}.0");
    let architecture = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "amd64",
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "*",
    };
    let manifest = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="RustBook.Desktop" version="{manifest_version}" processorArchitecture="{architecture}"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
      <supportedOS Id="{{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}}"/>
      <supportedOS Id="{{1f676c76-80e1-4239-95bb-83d0f6d0da78}}"/>
      <supportedOS Id="{{35138b9a-5d96-4fbd-8e2d-a2440225f93a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#
    );

    let mut resource = winresource::WindowsResource::new();
    resource.set_icon(&icon.to_string_lossy());
    resource.set_manifest(&manifest);
    resource.set("ProductName", "RustBook");
    resource.set("FileDescription", "RustBook");
    resource.set("OriginalFilename", "RustBook.exe");
    resource.set("InternalName", "RustBook");
    resource.set("CompanyName", "RustBook");
    resource.set("LegalCopyright", "Copyright (c) RustBook contributors");
    resource.set("FileVersion", &manifest_version);
    resource.set("ProductVersion", &manifest_version);
    if let Err(error) = resource.compile() {
        panic!("Could not embed the RustBook Windows resources: {error}");
    }
}
