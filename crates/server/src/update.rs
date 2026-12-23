//! Startup update check and self-updater.
//!
//! Updates are applied directly in Rust: downloaded files are verified against
//! GitHub's SHA-256 asset digest, swapped into place via atomic rename (which
//! also works for a running executable on Windows and Unix), and the new
//! binary is started directly. No shell, PowerShell, temp-folder helper copy,
//! or cross-process handle wait is involved.

use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

const RELEASES_API: &str = "https://api.github.com/repos/VroomNASCAR/RustBook/releases/latest";
const SKIP_ENV: &str = "RUSTBOOK_SKIP_UPDATE_CHECK";
const UPDATE_TEMP_PREFIX: &str = "rustbook-update-";
const USER_AGENT: &str = concat!("rustbook/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version(u64, u64, u64);

pub enum UpdateOutcome {
    /// No update was applied; start RustBook normally.
    Continue,
    /// An update has been applied and the new RustBook process is starting.
    Restarting,
}

/// Check for an update before RustBook starts. A `Y` answer applies the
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

fn info(message: impl AsRef<str>) {
    // GUI-subsystem Windows builds may not have a valid stdout handle; never
    // panic when there is nobody to print to.
    let _ = writeln!(io::stdout(), "{}", message.as_ref());
}

pub fn is_source_checkout(root: &Path) -> bool {
    root.join("Cargo.toml").is_file() && root.join(".git").exists()
}

fn is_update_leftover_name(name: &str) -> bool {
    if !name.starts_with('.') {
        return false;
    }
    for marker in [".old-", ".new-"] {
        if let Some((_, suffix)) = name.rsplit_once(marker) {
            if !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

/// Remove leftover temporary update folders and backup files from older runs.
/// Best effort: locked files are cleaned up on a later start.
pub fn cleanup_update_leftovers() {
    let temp = std::env::temp_dir();
    if let Ok(entries) = fs::read_dir(&temp) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().starts_with(UPDATE_TEMP_PREFIX) {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                let _ = fs::remove_dir_all(&path);
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if is_update_leftover_name(&name.to_string_lossy()) {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
}

fn update_temp_dir() -> PathBuf {
    std::env::temp_dir().join(format!("{UPDATE_TEMP_PREFIX}{}", std::process::id()))
}

fn backup_path_for(target: &Path) -> Result<PathBuf, String> {
    let parent = target.parent().ok_or_else(|| "Could not find this RustBook executable.".to_string())?;
    let name = target.file_name().ok_or_else(|| "Could not find this RustBook executable.".to_string())?;
    Ok(parent.join(format!(".{}.old-{}", name.to_string_lossy(), std::process::id())))
}

fn staged_path_for(target: &Path) -> Result<PathBuf, String> {
    let parent = target.parent().ok_or_else(|| "Could not find this RustBook executable.".to_string())?;
    let name = target.file_name().ok_or_else(|| "Could not find this RustBook executable.".to_string())?;
    Ok(parent.join(format!(".{}.new-{}", name.to_string_lossy(), std::process::id())))
}

fn launch(exe: &Path, args: &[OsString]) -> Result<(), String> {
    let mut command = Command::new(exe);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        // Make sure a restarted GUI app opens its window even if started
        // without inherited console handles.
        .env("RUSTBOOK_OPEN_WINDOW", "1");
    command.spawn().map_err(|error| format!("Could not restart RustBook ({}): {error}", exe.display()))?;
    Ok(())
}

/// Write a new executable alongside `target`, rename the currently running
/// executable out of the way, and rename the new one into place. On Windows,
/// a running image can be renamed within its folder even though it cannot be
/// overwritten or deleted until the process exits.
fn replace_executable_with_bytes(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let staged = staged_path_for(target)?;
    fs::write(&staged, bytes).map_err(|error| format!("Could not write the update: {error}"))?;
    #[cfg(unix)]
    if let Err(error) = set_executable(&staged) {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }

    let backup = backup_path_for(target)?;
    let had_target = target.exists();
    if had_target {
        if backup.exists() {
            let _ = fs::remove_file(&backup);
        }
        if let Err(error) = fs::rename(target, &backup) {
            let _ = fs::remove_file(&staged);
            return Err(format!("Could not replace the RustBook executable: {error}"));
        }
    }
    if let Err(error) = fs::rename(&staged, target) {
        let _ = fs::remove_file(&staged);
        if had_target {
            let _ = fs::rename(&backup, target);
        }
        return Err(format!("Could not replace the RustBook executable: {error}"));
    }
    if had_target {
        // Best-effort cleanup: succeeds immediately on Unix; on Windows the
        // renamed old image is locked until exit and deleted on next launch.
        let _ = fs::remove_file(&backup);
    }
    Ok(())
}

#[cfg(test)]
fn replace_file(target: &Path, new_file: &Path) -> Result<(), String> {
    let bytes = fs::read(new_file).map_err(|error| format!("Could not read the update: {error}"))?;
    replace_executable_with_bytes(target, &bytes)
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions =
        fs::metadata(path).map_err(|error| format!("Could not inspect the update: {error}"))?.permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).map_err(|error| format!("Could not make the update executable: {error}"))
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

fn restart_args() -> Vec<OsString> {
    std::env::args_os().skip(1).collect()
}

#[cfg(windows)]
fn hide_child_windows() -> bool {
    use std::os::windows::io::AsRawHandle;
    let handle = std::io::stdout().as_raw_handle();
    handle.is_null() || handle as isize == -1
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

    info("Updating RustBook from GitHub...");
    run_tool(root, "git", &["pull", "--ff-only"])?;
    let extra = PathBuf::from(restart_binary_name());
    let target_exe = root.join("target").join("release").join(&extra);
    // On Windows, rename the running binary aside before rebuilding so Cargo
    // can write the updated executable without hitting a sharing violation.
    let mut moved_backup: Option<PathBuf> = None;
    if let Ok(current) = std::env::current_exe() {
        if current == target_exe && target_exe.exists() {
            let backup = backup_path_for(&target_exe)?;
            if backup.exists() {
                let _ = fs::remove_file(&backup);
            }
            fs::rename(&target_exe, &backup)
                .map_err(|error| format!("Could not move the running binary aside: {error}"))?;
            moved_backup = Some(backup);
        }
    }
    if let Err(error) = build_source_update(root) {
        if let Some(backup) = moved_backup {
            let _ = fs::rename(&backup, &target_exe);
        }
        return Err(error);
    }
    if let Some(backup) = moved_backup {
        let _ = fs::remove_file(&backup);
    }
    launch(&target_exe, &restart_args())?;
    info("Update ready. RustBook is restarting...");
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

fn build_source_update(root: &Path) -> Result<(), String> {
    run_tool(
        root,
        "cargo",
        &["build", "--release", "-p", "rustbook-web", "--target", "wasm32-unknown-unknown"],
    )?;
    run_tool(
        root,
        "wasm-bindgen",
        &[
            "--target",
            "web",
            "--out-dir",
            "public/pkg",
            "--out-name",
            "rustbook_web",
            "target/wasm32-unknown-unknown/release/rustbook_web.wasm",
        ],
    )?;
    run_tool(root, "cargo", &["build", "--release", "-p", "rustbook-server", "-p", "rustbook-share", "-p", "rustbook"])
}

fn run_tool(root: &Path, program: &str, args: &[&str]) -> Result<(), String> {
    let mut command = Command::new(program);
    command.current_dir(root).args(args);
    #[cfg(windows)]
    if hide_child_windows() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let status = command.status().map_err(|error| format!("Could not run {program}: {error}"))?;
    if !status.success() {
        return Err(format!("{program} failed with status {status}"));
    }
    Ok(())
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
    let Some(asset) = latest.asset(asset_name) else {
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

    info(format!("Downloading RustBook {}...", latest.tag));
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| format!("Could not prepare the download: {error}"))?;
    let bytes = download_asset(&client, asset).await?;

    let temp = update_temp_dir();
    if temp.exists() {
        let _ = fs::remove_dir_all(&temp);
    }
    let download_dir = temp.join("download");
    let extract = temp.join("extract");
    fs::create_dir_all(&download_dir).map_err(|error| format!("Could not create a temporary folder: {error}"))?;
    fs::create_dir_all(&extract).map_err(|error| format!("Could not create an extraction folder: {error}"))?;
    let archive = download_dir.join(&asset.name);
    fs::write(&archive, &bytes).map_err(|error| format!("Could not save the update download: {error}"))?;

    info("Unpacking update...");
    let staged = extract_archive(&archive, &extract)
        .and_then(|_| find_package_dir(&extract))
        .and_then(|package| stage_release(root, &package));
    let _ = fs::remove_dir_all(&download_dir);
    let _ = fs::remove_dir_all(&extract);
    if let Err(error) = staged {
        let _ = fs::remove_dir_all(&temp);
        return Err(error);
    }

    let staging = root.join(".rustbook-update-staging");
    let apply_result = copy_dir_all_replacing(&staging, root);
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_dir_all(&temp);
    apply_result?;

    let extra = PathBuf::from(restart_binary_name());
    launch(&root.join(&extra), &restart_args())?;
    info("Update ready. RustBook is restarting...");
    Ok(UpdateOutcome::Restarting)
}

/// Update a single-file desktop executable in place from the matching release
/// asset, then restart it. Used when the app runs on its own (for example
/// `RustBook.exe` on the Desktop) instead of inside an extracted release folder.
pub async fn maybe_update_standalone() -> Result<UpdateOutcome, String> {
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
    let Some(asset) = latest.asset(asset_name) else {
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

    info(format!("Downloading RustBook {}...", latest.tag));
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| format!("Could not prepare the download: {error}"))?;
    let bytes = download_asset(&client, asset).await?;

    let exe = std::env::current_exe().map_err(|error| format!("Could not find this RustBook executable: {error}"))?;
    replace_executable_with_bytes(&exe, &bytes)?;
    launch(&exe, &restart_args())?;
    info("Update ready. RustBook is restarting...");
    Ok(UpdateOutcome::Restarting)
}

struct Asset {
    name: String,
    url: String,
    digest: Option<String>,
}

struct ReleaseInfo {
    tag: String,
    version: Version,
    assets: Vec<Asset>,
}

impl ReleaseInfo {
    fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

fn parse_release(data: &Value) -> Option<ReleaseInfo> {
    let tag = data.get("tag_name").and_then(Value::as_str)?.to_string();
    let version = parse_version(&tag)?;
    let assets = data
        .get("assets")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item.get("name").and_then(Value::as_str)?.to_string();
                    let url = item.get("browser_download_url").and_then(Value::as_str)?.to_string();
                    let digest = item.get("digest").and_then(Value::as_str).map(str::to_string);
                    Some(Asset { name, url, digest })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(ReleaseInfo { tag, version, assets })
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
    Ok(parse_release(&data))
}

async fn download_asset(client: &reqwest::Client, asset: &Asset) -> Result<Vec<u8>, String> {
    let response = client
        .get(&asset.url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
        .map_err(|error| format!("Could not download the update: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Could not download the update (HTTP {}).", response.status()));
    }
    let bytes = response.bytes().await.map_err(|error| format!("Could not read the update download: {error}"))?;
    verify_digest(&bytes, asset.digest.as_deref())?;
    Ok(bytes.to_vec())
}

fn verify_digest(bytes: &[u8], digest: Option<&str>) -> Result<(), String> {
    let Some(digest) = digest else {
        return Ok(());
    };
    let Some((algorithm, expected)) = digest.trim().split_once(':') else {
        return Ok(());
    };
    if !algorithm.eq_ignore_ascii_case("sha256") {
        return Ok(());
    }
    let actual = ring::digest::digest(&ring::digest::SHA256, bytes);
    let actual: String = actual.as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
    if actual.eq_ignore_ascii_case(expected.trim()) {
        Ok(())
    } else {
        Err("The downloaded update failed its integrity check.".to_string())
    }
}

fn extract_archive(archive: &Path, dest: &Path) -> Result<(), String> {
    let is_zip = archive
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("zip"))
        .unwrap_or(false);
    if is_zip {
        return extract_zip(archive, dest);
    }

    #[cfg(not(windows))]
    {
        let output = Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(dest)
            .output()
            .map_err(|error| format!("Could not run the unpacker: {error}"))?;
        if !output.status.success() {
            return Err(format!("Could not unpack the update: {}", String::from_utf8_lossy(&output.stderr).trim()));
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        let _ = dest;
        Err("Unsupported update archive format.".to_string())
    }
}

fn extract_zip(archive: &Path, dest: &Path) -> Result<(), String> {
    let file = fs::File::open(archive).map_err(|error| format!("Could not open the update archive: {error}"))?;
    let mut zip =
        zip::ZipArchive::new(file).map_err(|error| format!("Could not read the update archive: {error}"))?;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|error| format!("Could not read the update archive: {error}"))?;
        let Some(relative) = entry.enclosed_name().map(Path::to_path_buf) else {
            continue;
        };
        let out_path = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|error| format!("Could not create {}: {error}", out_path.display()))?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
        }
        let mut out = fs::File::create(&out_path)
            .map_err(|error| format!("Could not create {}: {error}", out_path.display()))?;
        io::copy(&mut entry, &mut out)
            .map_err(|error| format!("Could not unpack {}: {error}", out_path.display()))?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode));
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

fn copy_file_replacing(from: &Path, to: &Path) -> Result<(), String> {
    if fs::copy(from, to).is_ok() {
        return Ok(());
    }
    // If overwriting failed (for example, a running Windows executable),
    // rename the existing file out of the way and copy the new file into place.
    let backup = backup_path_for(to)?;
    if backup.exists() {
        let _ = fs::remove_file(&backup);
    }
    fs::rename(to, &backup).map_err(|error| format!("Could not replace {}: {error}", to.display()))?;
    if let Err(error) = fs::copy(from, to) {
        let _ = fs::rename(&backup, to);
        return Err(format!("Could not copy {}: {error}", from.display()));
    }
    let _ = fs::remove_file(&backup);
    Ok(())
}

fn copy_dir_all_replacing(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|error| format!("Could not create {}: {error}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|error| format!("Could not read {}: {error}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("Could not read {}: {error}", src.display()))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let kind = entry.file_type().map_err(|error| format!("Could not inspect {}: {error}", from.display()))?;
        if kind.is_dir() {
            copy_dir_all_replacing(&from, &to)?;
        } else if kind.is_file() {
            copy_file_replacing(&from, &to)?;
        }
    }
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
    fn parses_release_assets_and_digests() {
        let data = serde_json::json!({
            "tag_name": "v2.2.4",
            "assets": [
                {
                    "name": "RustBook.exe",
                    "browser_download_url": "https://example.com/RustBook.exe",
                    "digest": "sha256:abc"
                }
            ]
        });
        let release = parse_release(&data).unwrap();
        assert_eq!(release.version, Version(2, 2, 4));
        let asset = release.asset("RustBook.exe").unwrap();
        assert_eq!(asset.url, "https://example.com/RustBook.exe");
        assert_eq!(asset.digest.as_deref(), Some("sha256:abc"));
        assert!(release.asset("missing").is_none());
    }

    #[test]
    fn verifies_download_digests() {
        let data = b"hello";
        let digest = "sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(verify_digest(data, Some(digest)).is_ok());
        assert!(verify_digest(data, None).is_ok());
        assert!(verify_digest(data, Some("sha256:deadbeef")).is_err());
        assert!(verify_digest(data, Some("md5:whatever")).is_ok());
    }

    #[test]
    fn replaces_an_executable_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("RustBook");
        let new_file = dir.path().join("RustBook.new");
        fs::write(&target, b"old").unwrap();
        fs::write(&new_file, b"new").unwrap();
        replace_file(&target, &new_file).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|entry| is_update_leftover_name(&entry.file_name().to_string_lossy()))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn recognizes_update_leftover_names() {
        assert!(is_update_leftover_name(".RustBook.exe.old-1234"));
        assert!(is_update_leftover_name(".RustBook.exe.new-5678"));
        assert!(!is_update_leftover_name("RustBook.exe"));
        assert!(!is_update_leftover_name(".RustBook.exe.old-abc"));
        assert!(!is_update_leftover_name(".env"));
    }

    #[test]
    fn extracts_zip_archives_in_process() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("update.zip");
        {
            let file = fs::File::create(&archive).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            writer.start_file("package/hello.txt", options).unwrap();
            writer.write_all(b"hello world").unwrap();
            writer.finish().unwrap();
        }
        let dest = dir.path().join("out");
        fs::create_dir_all(&dest).unwrap();
        extract_archive(&archive, &dest).unwrap();
        assert_eq!(fs::read_to_string(dest.join("package").join("hello.txt")).unwrap(), "hello world");
    }
}
