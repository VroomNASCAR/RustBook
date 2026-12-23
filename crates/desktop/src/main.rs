//! RustBook desktop app: a single executable that starts RustBook locally and
//! opens your saved notebook in the default browser.
//!
//! The browser app and assets are embedded in the binary, and notebooks live
//! in a stable per-user data folder so launching this executable and running
//! `cargo run --release -p rustbook-share` always share the same notes.

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustbook_server::update::{self, UpdateOutcome};
use rustbook_server::{
    latest_space_id, load_env_file, use_embedded_assets, RustBookServer, ServerOptions,
};
use tokio::net::lookup_host;

const USAGE: &str = "RustBook desktop app

Usage: rustbook [--no-open] [--data-dir <folder>]

Starts the local RustBook server, opens your saved notebook in the browser and
shares notes with `cargo run --release -p rustbook-share`.

Options:
  --no-open            Do not open the browser automatically
  --data-dir <folder>  Store notebooks in this folder (also RUSTBOOK_DATA_DIR)
  -h, --help           Show this help
  -V, --version        Show the version

Environment: PORT, HOST, NGROK_DOMAIN, NGROK_API_PORT, RUSTBOOK_DATA_DIR,
RUSTBOOK_ROOT, RUSTBOOK_NO_OPEN=1, RUSTBOOK_NO_TUNNEL=1,
RUSTBOOK_SKIP_UPDATE_CHECK=1";

struct Args {
    no_open: bool,
    data_dir: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut parsed = Args { no_open: false, data_dir: None };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("RustBook v{}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--no-open" => parsed.no_open = true,
            "--data-dir" => {
                let value = args.next().ok_or_else(|| "--data-dir needs a folder".to_string())?;
                parsed.data_dir = Some(PathBuf::from(value));
            }
            other => {
                if let Some(value) = other.strip_prefix("--data-dir=") {
                    if value.is_empty() {
                        return Err("--data-dir needs a folder".to_string());
                    }
                    parsed.data_dir = Some(PathBuf::from(value));
                } else {
                    return Err(format!("Unknown option: {other}"));
                }
            }
        }
    }
    Ok(parsed)
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|value| {
            let value = value.trim().to_ascii_lowercase();
            matches!(value.as_str(), "1" | "true" | "yes" | "on")
        })
        .unwrap_or(false)
}

fn has_public(dir: &Path) -> bool {
    dir.join("public").is_dir()
}

/// Where the app lives: a source checkout / extracted release folder when one
/// is found, otherwise the executable's own folder (the single-file app).
fn app_root() -> PathBuf {
    if let Some(root) = std::env::var_os("RUSTBOOK_ROOT").filter(|value| !value.is_empty()) {
        return PathBuf::from(root);
    }
    if let Ok(cwd) = std::env::current_dir() {
        if has_public(&cwd) {
            return cwd;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if has_public(dir) {
                return dir.to_path_buf();
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.to_path_buf();
        }
    }
    PathBuf::from(".")
}

fn load_env_files(root: &Path) {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd);
    }
    dirs.push(root.to_path_buf());
    for dir in dirs {
        load_env_file(&dir);
    }
}

fn package_install(root: &Path) -> bool {
    if !root.join("public/index.html").is_file() {
        return false;
    }
    ["rustbook-share", "rustbook-share.exe", "rustbook-server", "rustbook-server.exe"]
        .iter()
        .any(|name| root.join(name).is_file())
}

async fn server_is_up(port: &str) -> bool {
    let client = match reqwest::Client::builder().timeout(Duration::from_millis(1000)).build() {
        Ok(client) => client,
        Err(_) => return false,
    };
    match client.get(format!("http://127.0.0.1:{port}/api/info")).send().await {
        Ok(response) => response.status().is_success(),
        Err(_) => false,
    }
}

fn notebook_url(port: u16, data_dir: &Path) -> String {
    match latest_space_id(data_dir) {
        Some(id) => format!("http://127.0.0.1:{port}/?space={id}"),
        None => format!("http://127.0.0.1:{port}/"),
    }
}

fn open_browser(url: &str) {
    #[cfg(target_os = "windows")]
    let result = Command::new("cmd")
        .args(["/C", &format!("start \"\" \"{url}\"")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    #[cfg(target_os = "macos")]
    let result = Command::new("open").arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = Command::new("xdg-open").arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    if let Err(error) = result {
        eprintln!("Could not open the browser automatically ({error}). Open this link: {url}");
    }
}

fn kill_child(child: &Arc<Mutex<Option<Child>>>) {
    if let Ok(mut guard) = child.lock() {
        if let Some(child) = guard.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    if let Some(dir) = &args.data_dir {
        std::env::set_var(rustbook_server::DATA_DIR_ENV, dir);
    }

    use_embedded_assets();
    let root = app_root();
    load_env_files(&root);

    let port = env_or("PORT", "3000");
    let host = env_or("HOST", "127.0.0.1");
    let ngrok_domain = env_or("NGROK_DOMAIN", "");
    let ngrok_api_port = env_or("NGROK_API_PORT", "4040");
    if std::env::var_os("TUNNEL_API").is_none() {
        std::env::set_var("TUNNEL_API", format!("http://127.0.0.1:{ngrok_api_port}/api/tunnels"));
    }
    let no_open = args.no_open || env_flag("RUSTBOOK_NO_OPEN");
    // Open the browser when a person is running the app in a terminal
    // (including double-clicking the Windows .exe). Piped/headless test runs
    // still print the URL without launching a browser.
    let should_open = !no_open && std::io::stdout().is_terminal();
    let already_running = server_is_up(&port).await;

    if !already_running {
        let update_result = if update::is_source_checkout(&root) || package_install(&root) {
            update::maybe_update(&root).await
        } else {
            update::maybe_update_standalone().await
        };
        match update_result {
            Ok(UpdateOutcome::Continue) => {}
            Ok(UpdateOutcome::Restarting) => return,
            Err(error) => eprintln!("Skipping update check: {error}"),
        }
    }

    let mut options = ServerOptions::for_app_root(&root);
    let data_dir = options.data_dir.clone();
    let numeric_port: u16 = port.parse().unwrap_or(3000);
    options.port = numeric_port;

    if already_running {
        let url = notebook_url(numeric_port, &data_dir);
        println!("RustBook is already running on port {port}.");
        println!("Notes are saved in: {}", data_dir.display());
        println!("Open in your browser: {url}");
        if should_open {
            open_browser(&url);
        }
        return;
    }

    let addr: SocketAddr = match format!("{host}:{port}").parse() {
        Ok(addr) => addr,
        Err(_) => match lookup_host((host.as_str(), numeric_port)).await.ok().and_then(|mut addrs| addrs.next()) {
            Some(addr) => addr,
            None => {
                eprintln!("The RustBook server did not start on port {port}.");
                std::process::exit(1);
            }
        },
    };
    let server = RustBookServer::new(options);
    let handle = match server.listen(addr).await {
        Ok(handle) => handle,
        Err(error) => {
            eprintln!("The RustBook server did not start on port {port}: {error}");
            std::process::exit(1);
        }
    };
    let bound_port = handle.port();

    let child_handle: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    if !env_flag("RUSTBOOK_NO_TUNNEL") {
        let mut ngrok_args: Vec<String> = vec!["http".into(), bound_port.to_string(), "--log=stdout".into()];
        if !ngrok_domain.is_empty() {
            ngrok_args.push("--domain".into());
            ngrok_args.push(ngrok_domain.clone());
        }
        match Command::new("ngrok")
            .args(&ngrok_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                if let Ok(mut guard) = child_handle.lock() {
                    *guard = Some(child);
                }
            }
            Err(_) => {
                println!("ngrok was not found; Share & sync will use your local network.");
            }
        }
    }

    let url = notebook_url(bound_port, &data_dir);
    println!();
    println!("  RustBook is running at http://127.0.0.1:{bound_port}");
    println!("  Open in your browser: {url}");
    println!("  Notes are saved in: {}", data_dir.display());
    println!("  Press Ctrl+C to stop.");
    println!();
    if should_open {
        open_browser(&url);
    }

    wait_for_shutdown_signal().await;
    kill_child(&child_handle);
    handle.shutdown().await;
}
