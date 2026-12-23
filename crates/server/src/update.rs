//! Startup update check and self-updater.
//!
//! `rustbook-share` asks GitHub whether a newer version is available and
//! prompts `[Y/N]` on every start. A prebuilt install downloads the matching
//! release archive, stages it, and hands off to a small helper script that
//! waits for this process to exit, copies the new files over the install
//! (leaving `data/` and `.env` untouched), and restarts RustBook. A git
//! checkout runs `git pull --ff-only`, rebuilds, and restarts.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

const RELEASES_API: &str = "https://api.github.com/repos/VroomNASCAR/RustBook/releases/latest";
const SKIP_ENV: &str = "RUSTBOOK_SKIP_UPDATE_CHECK";
const USER_AGENT: &str = concat!("rustbook/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version(u64, u64, u64);

pub enum UpdateOutcome {
    /// No update was applied; start RustBook normally.
    Continue,
    /// An update has been staged and a helper is restarting RustBook.
    Restarting,
}

/// Check for an update before RustBook starts. A `Y` answer stages the
/// update and returns [`UpdateOutcome::Restarting`]; `N` or no update
/// returns [`UpdateOutcome::Continue`].
pub async fn maybe_update(root: &Path) -> Result<UpdateOutcome, String> {
    if skip_update_check() {
        return Ok(UpdateOutcome::Continue);
    }
    if is_source_checkout(root) {
        check_source_update(root).await
    } else {
        check_release_update(root).await
    }
}

fn skip_update_check() -> bool {
    std::env::var(SKIP_ENV)
        .map(|value| {
            let value = value.trim().to_ascii_lowercase();
            matches!(value.as_str(), "1" | "true" | "yes" | "on")
        })
        .unwrap_or(false)
}

pub fn is_source_checkout(root: &Path) -> bool {
    root.join("Cargo.toml").is_file() && root.join(".git").exists()
}

fn parse_version(text: &str) -> Option<Version> {
    let trimmed = text.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Version(major, minor, patch))
}

fn platform_asset_name() -> Option<&'static str> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        return Some("rustbook-windows-x64.zip");
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        return Some("rustbook-macos-arm64.tar.gz");
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        return Some("rustbook-macos-x64.tar.gz");
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        return Some("rustbook-linux-x64.tar.gz");
    }
    #[allow(unreachable_code)]
    None
}

/// Asset name of the single-file desktop executable for this platform.
pub fn standalone_asset_name() -> Option<&'static str> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        return Some("RustBook.exe");
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        return Some("rustbook-macos-arm64");
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        return Some("rustbook-macos-x64");
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        return Some("rustbook-linux-x64");
    }
    #[allow(unreachable_code)]
    None
}

fn read_yes_no<R: BufRead, W: Write>(mut input: R, mut output: W, question: &str) -> io::Result<bool> {
    loop {
        write!(output, "{question} [Y/N]: ")?;
        output.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(false);
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => writeln!(output, "Please type Y or N.")?,
        }
    }
}

fn prompt_yes_no(question: &str) -> bool {
    let stdin = io::stdin();
    let stdout = io::stdout();
    read_yes_no(stdin.lock(), stdout.lock(), question).unwrap_or(false)
}

#[cfg(windows)]
fn windows_confirm(question: &str) -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(hwnd: *mut std::ffi::c_void, text: *const u16, caption: *const u16, flags: u32) -> i32;
    }

    const MB_YESNO: u32 = 0x0000_0004;
    const MB_ICONQUESTION: u32 = 0x0000_0020;
    const MB_SETFOREGROUND: u32 = 0x0001_0000;
    const MB_TOPMOST: u32 = 0x0004_0000;
    const IDYES: i32 = 6;
    let wide = |text: &str| -> Vec<u16> {
        OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect()
    };
    let text = wide(question);
    let caption = wide("RustBook");
    // The windowless Windows build has no terminal to type into, so ask with
    // a native message box instead.
    let answer = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND | MB_TOPMOST,
        )
    };
    answer == IDYES
}

fn standalone_prompt(question: &str) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        // Double-clicked GUI builds have no stdout handle; use a message box.
        // A redirected/piped handle (tests, scripts) keeps the terminal prompt.
        let handle = std::io::stdout().as_raw_handle();
        if handle.is_null() || handle as isize == -1 {
            return windows_confirm(question);
        }
    }
    prompt_yes_no(question)
}

async fn check_source_update(root: &Path) -> Result<UpdateOutcome, String> {
    let local = git_output(root, &["rev-parse", "HEAD"])?;
    let remote_line = git_output(root, &["ls-remote", "origin", "refs/heads/main"])?;
    let remote = remote_line
        .split_whitespace()
        .next()
        .ok_or_else(|| "GitHub did not return a main branch commit.".to_string())?
        .to_string();
    if local.trim() == remote {
        return Ok(UpdateOutcome::Continue);
    }
    let short = |sha: &str| sha.trim().chars().take(7).collect::<String>();
    let question = format!(
        "A newer RustBook update is available on main ({} -> {}). Update now?",
        short(&local),
        short(&remote)
    );
    if !prompt_yes_no(&question) {
        return Ok(UpdateOutcome::Continue);
    }

    let script = std::env::temp_dir().join(format!("rustbook-update-{}.{}", std::process::id(), helper_extension()));
    fs::write(&script, source_update_script(root)).map_err(|error| format!("Could not write update script: {error}"))?;
    spawn_helper(&script)?;
    println!("Updating RustBook from GitHub. It will restart when the build finishes.");
    Ok(UpdateOutcome::Restarting)
}

fn git_output(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|error| format!("Could not run git: {error}"))?;
    if !output.status.success() {
        return Err(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn check_release_update(root: &Path) -> Result<UpdateOutcome, String> {
    let Some(latest) = fetch_latest_release().await? else {
        return Ok(UpdateOutcome::Continue);
    };
    let Some(current) = parse_version(env!("CARGO_PKG_VERSION")) else {
        return Err("This RustBook build has an invalid version.".to_string());
    };
    if latest.version <= current {
        return Ok(UpdateOutcome::Continue);
    }
    let Some(asset_name) = platform_asset_name() else {
        return Err(format!(
            "RustBook {} is available, but there is no download for this platform.",
            latest.tag
        ));
    };
    let Some(asset_url) = latest.asset_url(asset_name) else {
        return Err(format!(
            "RustBook {} is available, but its release is missing {asset_name}.",
            latest.tag
        ));
    };
    let question = format!(
        "RustBook {} is available (you have v{}). Update now?",
        latest.tag,
        env!("CARGO_PKG_VERSION")
    );
    if !standalone_prompt(&question) {
        return Ok(UpdateOutcome::Continue);
    }

    println!("Downloading RustBook {}...", latest.tag);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| format!("Could not prepare the download: {error}"))?;
    let response = client
        .get(asset_url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
        .map_err(|error| format!("Could not download the update: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Could not download the update (HTTP {}).", response.status()));
    }
    let bytes = response.bytes().await.map_err(|error| format!("Could not read the update download: {error}"))?;

    let temp = std::env::temp_dir().join(format!("rustbook-update-{}", std::process::id()));
    if temp.exists() {
        let _ = fs::remove_dir_all(&temp);
    }
    fs::create_dir_all(&temp).map_err(|error| format!("Could not create a temporary folder: {error}"))?;
    let archive = temp.join(asset_name);
    fs::write(&archive, &bytes).map_err(|error| format!("Could not save the update download: {error}"))?;

    let extract = temp.join("extract");
    fs::create_dir_all(&extract).map_err(|error| format!("Could not create an extraction folder: {error}"))?;
    println!("Unpacking update...");
    let result = extract_archive(&archive, &extract)
        .and_then(|_| find_package_dir(&extract))
        .and_then(|package| stage_release(root, &package));
    let _ = fs::remove_dir_all(&temp);
    result?;

    let script = std::env::temp_dir().join(format!("rustbook-update-{}.{}", std::process::id(), helper_extension()));
    fs::write(&script, release_update_script(root)).map_err(|error| format!("Could not write update script: {error}"))?;
    spawn_helper(&script)?;
    println!("Update ready. RustBook is restarting...");
    Ok(UpdateOutcome::Restarting)
}

/// Update a single-file desktop executable in place from the matching release
/// asset, then restart it. Used when the app runs on its own (for example
/// `RustBook.exe` on the Desktop) instead of inside an extracted release folder.
pub async fn maybe_update_standalone() -> Result<UpdateOutcome, String> {
    maybe_update_standalone_with(None).await
}

/// Like [`maybe_update_standalone`], but also stops an already-running
/// background server listening on `stop_port` before replacing the executable.
pub async fn maybe_update_standalone_with(stop_port: Option<u16>) -> Result<UpdateOutcome, String> {
    if skip_update_check() {
        return Ok(UpdateOutcome::Continue);
    }
    let Some(latest) = fetch_latest_release().await? else {
        return Ok(UpdateOutcome::Continue);
    };
    let Some(current) = parse_version(env!("CARGO_PKG_VERSION")) else {
        return Err("This RustBook build has an invalid version.".to_string());
    };
    if latest.version <= current {
        return Ok(UpdateOutcome::Continue);
    }
    let Some(asset_name) = standalone_asset_name() else {
        return Err(format!(
            "RustBook {} is available, but there is no desktop download for this platform.",
            latest.tag
        ));
    };
    let Some(asset_url) = latest.asset_url(asset_name) else {
        return Err(format!(
            "RustBook {} is available, but its release is missing {asset_name}.",
            latest.tag
        ));
    };
    let question = format!(
        "RustBook {} is available (you have v{}). Update now?",
        latest.tag,
        env!("CARGO_PKG_VERSION")
    );
    if !prompt_yes_no(&question) {
        return Ok(UpdateOutcome::Continue);
    }

    println!("Downloading RustBook {}...", latest.tag);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| format!("Could not prepare the download: {error}"))?;
    let response = client
        .get(asset_url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
        .map_err(|error| format!("Could not download the update: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Could not download the update (HTTP {}).", response.status()));
    }
    let bytes = response.bytes().await.map_err(|error| format!("Could not read the update download: {error}"))?;

    install_standalone_update(&bytes, stop_port)?;
    println!("Update ready. RustBook is restarting...");
    Ok(UpdateOutcome::Restarting)
}

#[cfg(not(windows))]
fn stop_listener_on_port(port: u16) {
    let output = Command::new("lsof")
        .args(["-ti", &format!("tcp:{port}"), "-sTCP:LISTEN"])
        .output();
    let Ok(output) = output else {
        return;
    };
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Ok(pid) = line.trim().parse::<i32>() {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn install_standalone_update(bytes: &[u8], stop_port: Option<u16>) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| format!("Could not find this RustBook executable: {error}"))?;

    #[cfg(windows)]
    {
        let temp = std::env::temp_dir().join(format!("rustbook-update-{}.exe", std::process::id()));
        fs::write(&temp, bytes).map_err(|error| format!("Could not save the update: {error}"))?;
        let script = std::env::temp_dir().join(format!("rustbook-update-{}.ps1", std::process::id()));
        let body = format!(
            r#"$ErrorActionPreference = 'Stop'
$old = @()
if (__PORT__ -gt 0) {{
  $old = @(Get-NetTCPConnection -LocalPort __PORT__ -State Listen -ErrorAction SilentlyContinue |
    Select-Object -ExpandProperty OwningProcess -Unique)
  foreach ($owner in $old) {{ Stop-Process -Id $owner -Force -ErrorAction SilentlyContinue }}
}}
while (Get-Process -Id __PID__ -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 200 }}
foreach ($owner in $old) {{
  while (Get-Process -Id $owner -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 100 }}
}}
Move-Item -LiteralPath {new} -Destination {exe} -Force
Start-Process -FilePath {exe}
Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
"#,
            new = ps_quote(&temp.to_string_lossy()),
            exe = ps_quote(&exe.to_string_lossy()),
        )
        .replace("__PID__", &std::process::id().to_string())
        .replace("__PORT__", &stop_port.unwrap_or(0).to_string());
        fs::write(&script, body).map_err(|error| format!("Could not write update script: {error}"))?;
        spawn_helper(&script)?;
        return Ok(());
    }

    #[cfg(not(windows))]
    {
        if let Some(port) = stop_port {
            stop_listener_on_port(port);
        }
        let file_name = exe
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "Could not find this RustBook executable.".to_string())?;
        let temp = exe.with_file_name(format!(".{file_name}.update-{}", std::process::id()));
        fs::write(&temp, bytes).map_err(|error| format!("Could not save the update: {error}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&temp).map_err(|error| format!("Could not inspect the update: {error}"))?.permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&temp, permissions).map_err(|error| format!("Could not make the update executable: {error}"))?;
        }
        fs::rename(&temp, &exe).map_err(|error| format!("Could not replace the RustBook executable: {error}"))?;
        Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| format!("Could not restart RustBook: {error}"))?;
        Ok(())
    }
}

struct ReleaseInfo {
    tag: String,
    version: Version,
    assets: Vec<(String, String)>,
}

impl ReleaseInfo {
    fn asset_url(&self, name: &str) -> Option<&str> {
        self.assets.iter().find(|(asset, _)| asset == name).map(|(_, url)| url.as_str())
    }
}

async fn fetch_latest_release() -> Result<Option<ReleaseInfo>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| format!("Could not prepare the update check: {error}"))?;
    let response = client
        .get(RELEASES_API)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|error| format!("Could not reach GitHub: {error}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("GitHub returned HTTP {}.", response.status()));
    }
    let data: Value = response.json().await.map_err(|error| format!("Could not read the GitHub response: {error}"))?;
    let Some(tag) = data.get("tag_name").and_then(Value::as_str).map(str::to_string) else {
        return Ok(None);
    };
    let Some(version) = parse_version(&tag) else {
        return Ok(None);
    };
    let assets = data
        .get("assets")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item.get("name").and_then(Value::as_str)?;
                    let url = item.get("browser_download_url").and_then(Value::as_str)?;
                    Some((name.to_string(), url.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(ReleaseInfo { tag, version, assets }))
}

fn extract_archive(archive: &Path, dest: &Path) -> Result<(), String> {
    let is_zip = archive
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("zip"))
        .unwrap_or(false);

    #[cfg(windows)]
    {
        let command = if is_zip {
            format!(
                "Expand-Archive -LiteralPath {} -DestinationPath {} -Force",
                ps_quote(&archive.to_string_lossy()),
                ps_quote(&dest.to_string_lossy())
            )
        } else {
            format!(
                "tar -xzf {} -C {}",
                ps_quote(&archive.to_string_lossy()),
                ps_quote(&dest.to_string_lossy())
            )
        };
        let output = Command::new("powershell")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &command])
            .output()
            .map_err(|error| format!("Could not run PowerShell to unpack the update: {error}"))?;
        if !output.status.success() {
            return Err(format!("Could not unpack the update: {}", String::from_utf8_lossy(&output.stderr).trim()));
        }
    }
    #[cfg(not(windows))]
    {
        let output = if is_zip {
            Command::new("unzip").args(["-q", "-o"]).arg(archive).arg("-d").arg(dest).output()
        } else {
            Command::new("tar").arg("-xzf").arg(archive).arg("-C").arg(dest).output()
        }
        .map_err(|error| format!("Could not run the unpacker: {error}"))?;
        if !output.status.success() {
            return Err(format!("Could not unpack the update: {}", String::from_utf8_lossy(&output.stderr).trim()));
        }
    }
    Ok(())
}

fn looks_like_package(path: &Path) -> bool {
    let has_binary = |name: &str| path.join(format!("{name}.exe")).is_file() || path.join(name).is_file();
    path.join("public").join("index.html").is_file() && has_binary("rustbook-share") && has_binary("rustbook-server")
}

fn find_package_dir(extract: &Path) -> Result<PathBuf, String> {
    if looks_like_package(extract) {
        return Ok(extract.to_path_buf());
    }
    let entries = fs::read_dir(extract).map_err(|error| format!("Could not read the unpacked update: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("Could not read the unpacked update: {error}"))?;
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) && looks_like_package(&entry.path()) {
            return Ok(entry.path());
        }
    }
    Err("The downloaded update did not contain a RustBook install.".to_string())
}

fn stage_release(root: &Path, package: &Path) -> Result<(), String> {
    let staging = root.join(".rustbook-update-staging");
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|error| format!("Could not clear the staging folder: {error}"))?;
    }
    copy_dir_all(package, &staging)?;
    if !looks_like_package(&staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err("The downloaded update is incomplete.".to_string());
    }
    Ok(())
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|error| format!("Could not create {}: {error}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|error| format!("Could not read {}: {error}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("Could not read {}: {error}", src.display()))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let kind = entry.file_type().map_err(|error| format!("Could not inspect {}: {error}", from.display()))?;
        if kind.is_dir() {
            copy_dir_all(&from, &to)?;
        } else if kind.is_file() {
            fs::copy(&from, &to).map_err(|error| format!("Could not copy {}: {error}", from.display()))?;
        }
    }
    Ok(())
}

fn helper_extension() -> &'static str {
    if cfg!(windows) {
        "ps1"
    } else {
        "sh"
    }
}

fn spawn_helper(script: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new("powershell");
        command
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"])
            .arg(script)
            .creation_flags(CREATE_NO_WINDOW);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = Command::new("sh");
        command.arg(script);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not start the update helper: {error}"))?;
    Ok(())
}

fn restart_binary_name() -> String {
    let name = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_name().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let base = name.strip_suffix(".exe").unwrap_or(&name);
    if matches!(base, "RustBook" | "rustbook" | "rustbook-share" | "rustbook-server") {
        name
    } else if cfg!(windows) {
        "rustbook-share.exe".to_string()
    } else {
        "rustbook-share".to_string()
    }
}

fn release_update_script(root: &Path) -> String {
    let template = if cfg!(windows) {
        r#"$ErrorActionPreference = 'Stop'
$root = '__ROOT__'
$staging = Join-Path $root '.rustbook-update-staging'
while (Get-Process -Id __PID__ -ErrorAction SilentlyContinue) { Start-Sleep -Milliseconds 200 }
function Copy-Tree([string]$src, [string]$dst) {
    if (-not (Test-Path -LiteralPath $dst)) { New-Item -ItemType Directory -Path $dst | Out-Null }
    Get-ChildItem -LiteralPath $src -Force | ForEach-Object {
        $target = Join-Path $dst $_.Name
        if ($_.PSIsContainer) { Copy-Tree $_.FullName $target }
        else { Copy-Item -LiteralPath $_.FullName -Destination $target -Force }
    }
}
Write-Host 'Applying RustBook update...'
Copy-Tree $staging $root
Remove-Item -LiteralPath $staging -Recurse -Force
Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
& (Join-Path $root '__BIN__')
"#
    } else {
        r#"#!/bin/sh
set -eu
root='__ROOT__'
while kill -0 __PID__ 2>/dev/null; do sleep 0.2; done
cd "$root"
echo "Applying RustBook update..."
cp -R '.rustbook-update-staging/.' .
rm -rf '.rustbook-update-staging'
rm -f "$0"
exec './__BIN__'
"#
    };
    template
        .replace("__ROOT__", &shell_quote(root))
        .replace("__PID__", &std::process::id().to_string())
        .replace("__BIN__", &restart_binary_name())
}

fn source_update_script(root: &Path) -> String {
    let template = if cfg!(windows) {
        r#"$ErrorActionPreference = 'Stop'
$root = '__ROOT__'
while (Get-Process -Id __PID__ -ErrorAction SilentlyContinue) { Start-Sleep -Milliseconds 200 }
Set-Location -LiteralPath $root
Write-Host 'Updating RustBook from GitHub...'
git pull --ff-only
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo build --release -p rustbook-web --target wasm32-unknown-unknown
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
wasm-bindgen --target web --out-dir public\pkg --out-name rustbook_web target\wasm32-unknown-unknown\release\rustbook_web.wasm
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo build --release -p rustbook-server -p rustbook-share -p rustbook
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
& .\target\release\__BIN__
"#
    } else {
        r#"#!/bin/sh
set -eu
root='__ROOT__'
while kill -0 __PID__ 2>/dev/null; do sleep 0.2; done
cd "$root"
echo "Updating RustBook from GitHub..."
git pull --ff-only
cargo build --release -p rustbook-web --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir public/pkg --out-name rustbook_web target/wasm32-unknown-unknown/release/rustbook_web.wasm
cargo build --release -p rustbook-server -p rustbook-share -p rustbook
exec ./target/release/__BIN__
"#
    };
    template
        .replace("__ROOT__", &shell_quote(root))
        .replace("__PID__", &std::process::id().to_string())
        .replace("__BIN__", &restart_binary_name())
}

#[cfg(windows)]
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(windows)]
fn shell_quote(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "''")
}

#[cfg(not(windows))]
fn shell_quote(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "'\\''")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_and_compares_versions() {
        assert_eq!(parse_version("v2.1.0"), Some(Version(2, 1, 0)));
        assert_eq!(parse_version("2.1.0"), Some(Version(2, 1, 0)));
        assert_eq!(parse_version("v2.1.0-beta"), Some(Version(2, 1, 0)));
        assert!(parse_version("nope").is_none());
        assert!(parse_version("v2").is_none());
        assert!(Version(2, 10, 0) > Version(2, 9, 9));
        assert!(Version(2, 1, 0) > Version(2, 0, 9));
        assert!(Version(2, 0, 0) == Version(2, 0, 0));
    }

    #[test]
    fn prompt_requires_y_or_n() {
        let mut output = Vec::new();
        let answer = read_yes_no(Cursor::new(b"maybe\ny\n"), &mut output, "Update now?").unwrap();
        assert!(answer);
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("Update now? [Y/N]: "));
        assert!(text.contains("Please type Y or N."));
    }

    #[test]
    fn prompt_accepts_no_and_eof() {
        let mut output = Vec::new();
        assert!(!read_yes_no(Cursor::new(b"N\n"), &mut output, "Update now?").unwrap());
        let mut output = Vec::new();
        assert!(!read_yes_no(Cursor::new(b"no\n"), &mut output, "Update now?").unwrap());
        let mut output = Vec::new();
        assert!(!read_yes_no(Cursor::new(b""), &mut output, "Update now?").unwrap());
    }

    #[test]
    fn chooses_a_platform_standalone_asset() {
        if let Some(name) = standalone_asset_name() {
            assert!(name == "RustBook.exe" || name.starts_with("rustbook-"));
        }
    }

    #[test]
    fn chooses_a_platform_asset() {
        if let Some(name) = platform_asset_name() {
            assert!(name.starts_with("rustbook-"));
        }
    }

    #[test]
    fn scripts_replace_placeholders() {
        let root = Path::new("/tmp/RustBook's Folder");
        let script = release_update_script(root);
        assert!(!script.contains("__ROOT__"));
        assert!(!script.contains("__PID__"));
        assert!(!script.contains("__BIN__"));
        assert!(script.contains("RustBook"));
        let source = source_update_script(root);
        assert!(!source.contains("__ROOT__"));
        assert!(!source.contains("__PID__"));
        assert!(!source.contains("__BIN__"));
    }
}
