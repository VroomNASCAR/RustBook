//! Server configuration.

use std::path::{Path, PathBuf};

pub const DEFAULT_MAX_SPACES: usize = 500;
pub const DEFAULT_MAX_STREAM_SUBSCRIBERS: usize = 200;
pub const DEFAULT_TUNNEL_API: &str = "http://127.0.0.1:4040/api/tunnels";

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

    /// A project root: `RUSTBOOK_ROOT`, the current directory if it holds the
    /// app, or the directory two levels above this crate.
    pub fn default_root() -> PathBuf {
        if let Some(root) = std::env::var_os("RUSTBOOK_ROOT") {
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
        ServerOptions::for_root(ServerOptions::default_root())
    }
}
