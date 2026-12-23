//! Server configuration and the platform notebook data directory.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_MAX_SPACES: usize = 500;
pub const DEFAULT_MAX_STREAM_SUBSCRIBERS: usize = 200;
pub const DEFAULT_TUNNEL_API: &str = "http://127.0.0.1:4040/api/tunnels";

/// Environment variable that points RustBook at a specific notes folder.
pub const DATA_DIR_ENV: &str = "RUSTBOOK_DATA_DIR";

#[derive(Clone, Debug)]
pub struct ServerOptions {
    /// Where `data/<space>.json` files live.
    pub data_dir: PathBuf,
    /// The browser app's static files (`public/`).
    pub public_dir: PathBuf,
    /// Icons and brand assets served under `/assets/`.
    pub assets_dir: PathBuf,
    pub max_spaces: usize,
    pub max_stream_subscribers: usize,
    pub tunnel_api: String,
    /// The port the server advertises in LAN URLs (set when listening).
    pub port: u16,
}

impl ServerOptions {
    /// Options for a project rooted at `root`, with defaults from the
    /// environment (`MAX_SPACES`, `MAX_STREAM_SUBSCRIBERS`, `TUNNEL_API`).
    pub fn for_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        let env_usize = |name: &str, default: usize| {
            std::env::var(name).ok().and_then(|value| value.trim().parse::<usize>().ok()).unwrap_or(default)
        };
        ServerOptions {
            data_dir: root.join("data"),
            public_dir: root.join("public"),
            assets_dir: root.join("assets"),
            max_spaces: env_usize("MAX_SPACES", DEFAULT_MAX_SPACES),
            max_stream_subscribers: env_usize("MAX_STREAM_SUBSCRIBERS", DEFAULT_MAX_STREAM_SUBSCRIBERS),
            tunnel_api: std::env::var("TUNNEL_API").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| DEFAULT_TUNNEL_API.to_string()),
            port: 3000,
        }
    }

    /// Options for a normal RustBook launch (`cargo run`, `rustbook-server`,
    /// `rustbook-share`, or the desktop executable). Notebooks live in the
    /// stable per-user data folder, and any notebooks from an older
    /// `<project>/data/` folder are copied in first (the old files are left
    /// where they are, so nothing is deleted or lost).
    pub fn for_app_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        let data_dir = resolve_data_dir(root);
        if let Err(error) = fs::create_dir_all(&data_dir) {
            eprintln!("Could not create the RustBook notes folder {}: {error}", data_dir.display());
        }
        let legacy = legacy_data_dirs(root);
        if let Err(error) = migrate_legacy_data(&data_dir, &legacy) {
            eprintln!("Could not import older RustBook notebooks: {error}");
        }
        let mut options = ServerOptions::for_root(root);
        options.data_dir = data_dir;
        options
    }

    /// A project root: `RUSTBOOK_ROOT`, the current directory if it holds the
    /// app, or the directory two levels above this crate.
    pub fn default_root() -> PathBuf {
        if let Some(root) = std::env::var_os("RUSTBOOK_ROOT").filter(|value| !value.is_empty()) {
            return PathBuf::from(root);
        }
        if let Ok(cwd) = std::env::current_dir() {
            if cwd.join("public").is_dir() {
                return cwd;
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if dir.join("public").is_dir() {
                    return dir.to_path_buf();
                }
            }
        }
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }
}

impl Default for ServerOptions {
    fn default() -> Self {
        ServerOptions::for_app_root(ServerOptions::default_root())
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The stable per-user folder where RustBook keeps notebooks, regardless of
/// where the executable lives or which directory `cargo run` was started from.
pub fn persistent_data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        env_path("APPDATA")
            .map(|dir| dir.join("RustBook").join("data"))
            .or_else(|| env_path("USERPROFILE").map(|dir| dir.join(".rustbook").join("data")))
    }
    #[cfg(target_os = "macos")]
    {
        env_path("HOME").map(|dir| dir.join("Library").join("Application Support").join("RustBook").join("data"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        env_path("XDG_DATA_HOME")
            .map(|dir| dir.join("rustbook").join("data"))
            .or_else(|| env_path("HOME").map(|dir| dir.join(".local").join("share").join("rustbook").join("data")))
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        None
    }
}

/// Resolve the notebook folder for this launch:
/// 1. `RUSTBOOK_DATA_DIR` when set (explicit override),
/// 2. `<RUSTBOOK_ROOT>/data` when `RUSTBOOK_ROOT` is set (isolated checkouts/tests),
/// 3. the stable per-user folder above,
/// 4. `<root>/data` as a last resort.
pub fn resolve_data_dir(root: &Path) -> PathBuf {
    if let Some(dir) = env_path(DATA_DIR_ENV) {
        return dir;
    }
    if env_path("RUSTBOOK_ROOT").is_some() {
        return root.join("data");
    }
    if let Some(dir) = persistent_data_dir() {
        return dir;
    }
    root.join("data")
}

/// Load `KEY=VALUE` lines from `<dir>/.env`, without overriding variables that
/// are already set in the environment.
pub fn load_env_file(dir: &Path) {
    let file = dir.join(".env");
    let Ok(text) = fs::read_to_string(file) else {
        return;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, raw)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
            continue;
        }
        if std::env::var_os(key).is_some() {
            continue;
        }
        let value = raw.trim().trim_matches(|ch| ch == '\'' || ch == '"');
        std::env::set_var(key, value);
    }
}

fn valid_space_id(id: &str) -> bool {
    (10..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn looks_like_rustbook_root(dir: &Path) -> bool {
    if let Ok(cargo) = fs::read_to_string(dir.join("Cargo.toml")) {
        if cargo.to_ascii_lowercase().contains("rustbook") {
            return true;
        }
    }
    if dir.join("public").join("index.html").is_file() {
        return [
            "rustbook-share",
            "rustbook-share.exe",
            "rustbook-server",
            "rustbook-server.exe",
            "RustBook",
            "RustBook.exe",
            "rustbook",
            "rustbook.exe",
        ]
        .iter()
            .any(|name| dir.join(name).is_file());
    }
    false
}

fn push_unique(out: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, path: PathBuf) {
    let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if seen.insert(key) {
        out.push(path);
    }
}

/// Old places notebooks may live, before RustBook moved them to the stable
/// per-user folder. Used only as import sources; they are never modified.
pub fn legacy_data_dirs(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut add_root = |dir: &Path| push_unique(&mut out, &mut seen, dir.join("data"));
    if looks_like_rustbook_root(root) || root.join("public").is_dir() || root.join("Cargo.toml").is_file() {
        add_root(root);
    }

    let cwd = std::env::current_dir().ok();
    if let Some(cwd) = &cwd {
        if cwd != root && (looks_like_rustbook_root(cwd) || cwd.join("public").is_dir()) {
            add_root(cwd);
        }
    }

    let exe_dir = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
    if let Some(exe_dir) = &exe_dir {
        if exe_dir != root && (looks_like_rustbook_root(exe_dir) || exe_dir.join("public").is_dir()) {
            add_root(exe_dir);
        }
    }

    let home = env_path("HOME").or_else(|| env_path("USERPROFILE"));
    let mut bases: Vec<PathBuf> = Vec::new();
    if let Some(dir) = &exe_dir {
        bases.push(dir.clone());
    }
    if let Some(dir) = &cwd {
        bases.push(dir.clone());
    }
    if let Some(home) = &home {
        for name in ["Desktop", "Downloads", "Documents", ""] {
            let dir = if name.is_empty() { home.clone() } else { home.join(name) };
            if dir.is_dir() {
                bases.push(dir);
            }
        }
    }
    let names = ["RustBook", "rustbook", "RustBook-main", "rustbook-windows-x64", "rustbook-macos-arm64", "rustbook-macos-x64", "rustbook-linux-x64"];
    for base in &bases {
        for name in names {
            let candidate = base.join(name);
            if candidate.is_dir() && looks_like_rustbook_root(&candidate) {
                add_root(&candidate);
            }
        }
        // Look one level under the launcher's folder / current folder for an
        // extracted RustBook checkout or release folder (e.g. Desktop/RustBook).
        if Some(base) == exe_dir.as_ref() || Some(base) == cwd.as_ref() {
            if let Ok(entries) = fs::read_dir(base) {
                for entry in entries.flatten().take(200) {
                    let candidate = entry.path();
                    if candidate.is_dir() && looks_like_rustbook_root(&candidate) {
                        add_root(&candidate);
                    }
                }
            }
        }
    }
    out
}

fn read_revision(raw: &str) -> Option<u64> {
    rustbook_core::migrate::parse_space(raw).ok().map(|space| space.revision)
}

/// Copy notebooks from older `data/` folders into `target` without ever
/// deleting the source files. A notebook already in `target` is only replaced
/// when the old copy has a strictly higher revision (for example, the old
/// `cargo run` install kept editing it after the new app first ran).
pub fn migrate_legacy_data(target: &Path, sources: &[PathBuf]) -> Result<usize, String> {
    let target_key = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let mut imported = 0usize;
    for source in sources {
        let source_key = fs::canonicalize(source).unwrap_or_else(|_| source.clone());
        if source_key == target_key {
            continue;
        }
        let Ok(entries) = fs::read_dir(source) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_type().map(|kind| kind.is_file()).unwrap_or(false) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            if !valid_space_id(id) {
                continue;
            }
            let Ok(raw) = fs::read(&path) else {
                continue;
            };
            let Ok(raw_text) = std::str::from_utf8(&raw) else {
                continue;
            };
            let Some(source_revision) = read_revision(raw_text) else {
                continue;
            };
            let destination = target.join(name);
            if destination.exists() {
                let Ok(existing) = fs::read_to_string(&destination) else {
                    continue;
                };
                match read_revision(&existing) {
                    Some(existing_revision) if source_revision <= existing_revision => continue,
                    _ => {}
                }
            }
            fs::create_dir_all(target).map_err(|error| format!("Could not create {}: {error}", target.display()))?;
            let temp = target.join(format!(
                ".{name}.{}.{:x}.import.tmp",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
            ));
            fs::write(&temp, &raw).map_err(|error| format!("Could not write {}: {error}", temp.display()))?;
            fs::rename(&temp, &destination).map_err(|error| format!("Could not save {}: {error}", destination.display()))?;
            imported += 1;
        }
    }
    Ok(imported)
}

/// The most recently updated notebook file in `data_dir`, used by the desktop
/// launcher so it opens the saved notebook instead of creating a blank one.
pub fn latest_space_id(data_dir: &Path) -> Option<String> {
    let entries = fs::read_dir(data_dir).ok()?;
    let mut best: Option<(i128, u64, i128, String)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_type().map(|kind| kind.is_file()).unwrap_or(false) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".json") else {
            continue;
        };
        if !valid_space_id(stem) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(space) = rustbook_core::migrate::parse_space(&raw) else {
            continue;
        };
        let updated = rustbook_core::time::parse_iso(&space.updated_at).map(|at| at.unix_timestamp_nanos()).unwrap_or(0);
        let modified = entry
            .metadata()
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as i128)
            .unwrap_or(0);
        let id = if valid_space_id(&space.id) { space.id } else { stem.to_string() };
        let score = (updated, space.revision, modified, id.clone());
        if best.as_ref().map(|current| score > *current).unwrap_or(true) {
            best = Some(score);
        }
    }
    best.map(|(_, _, _, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn notebook(id: &str, revision: u64, body: &str) -> String {
        serde_json::json!({
            "id": id,
            "revision": revision,
            "notes": [{ "id": "n_1234567890abcdef", "title": "Saved", "body": body }],
            "createdAt": "2025-01-01T00:00:00.000Z",
            "updatedAt": "2025-01-01T00:00:00.000Z"
        })
        .to_string()
    }

    #[test]
    fn imports_old_notebooks_without_losing_newer_copies() {
        let temp = TempDir::new().unwrap();
        let old = temp.path().join("old/data");
        let new = temp.path().join("new-data");
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();

        let a = "aaaaaaaaaaaaaaaaaaaaaaaa";
        let b = "bbbbbbbbbbbbbbbbbbbbbbbb";
        let c = "cccccccccccccccccccccccc";
        fs::write(old.join(format!("{a}.json")), notebook(a, 2, "old only")).unwrap();
        fs::write(old.join(format!("{b}.json")), notebook(b, 3, "older copy")).unwrap();
        fs::write(old.join(format!("{c}.json")), notebook(c, 4, "newer old copy")).unwrap();
        fs::write(old.join("notes.txt"), "ignore me").unwrap();
        fs::write(old.join("short.json"), "{}").unwrap();

        fs::write(new.join(format!("{b}.json")), notebook(b, 5, "current copy")).unwrap();
        fs::write(new.join(format!("{c}.json")), notebook(c, 1, "stale current copy")).unwrap();

        let imported = migrate_legacy_data(&new, &[old.clone()]).unwrap();
        assert_eq!(imported, 2);

        // Missing notebook was copied; older legacy copy did not overwrite the
        // newer current one; newer legacy copy replaced the stale one.
        let read = |id: &str| fs::read_to_string(new.join(format!("{id}.json"))).unwrap();
        assert!(read(a).contains("old only"));
        assert!(read(b).contains("current copy"));
        assert!(read(c).contains("newer old copy"));

        // Old files remain untouched as a safety copy.
        assert!(old.join(format!("{a}.json")).is_file());
        assert!(old.join(format!("{b}.json")).is_file());
        assert!(old.join(format!("{c}.json")).is_file());
    }

    #[test]
    fn latest_space_prefers_the_most_recent_notebook() {
        let temp = TempDir::new().unwrap();
        let older = "aaaaaaaaaaaaaaaaaaaaaaaa";
        let newer = "bbbbbbbbbbbbbbbbbbbbbbbb";
        let json = |id: &str, updated: &str| {
            serde_json::json!({
                "id": id,
                "revision": 1,
                "notes": [],
                "createdAt": "2025-01-01T00:00:00.000Z",
                "updatedAt": updated
            })
            .to_string()
        };
        fs::write(temp.path().join(format!("{older}.json")), json(older, "2025-01-01T00:00:00.000Z")).unwrap();
        fs::write(temp.path().join(format!("{newer}.json")), json(newer, "2025-02-01T00:00:00.000Z")).unwrap();
        fs::write(temp.path().join("not-a-notebook.txt"), "x").unwrap();
        assert_eq!(latest_space_id(temp.path()).as_deref(), Some(newer));
    }

    #[test]
    fn latest_space_none_when_folder_is_empty_or_missing() {
        let temp = TempDir::new().unwrap();
        assert_eq!(latest_space_id(temp.path()), None);
        assert_eq!(latest_space_id(&temp.path().join("missing")), None);
    }
}
