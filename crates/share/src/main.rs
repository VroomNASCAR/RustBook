//! Start RustBook on this computer and expose it with ngrok, so the same
//! private link works on iPhone, Mac, and Windows from anywhere.
//!
//! Works on macOS, Linux and Windows:
//!   cargo run --release -p rustbook-share
//!
//! Optional `.env` settings: PORT, HOST, NGROK_DOMAIN, NGROK_API_PORT.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustbook_server::{RustBookServer, ServerOptions};

mod update;
use update::UpdateOutcome;
use serde_json::Value;
use tokio::net::lookup_host;
use tokio::time::sleep;

const SHARE_OPTIONS_HELP: &str = "Get it at https://ngrok.com/download, then run: ngrok config add-authtoken <token>";

fn load_env_file(root: &PathBuf) {
    let file = root.join(".env");
    let Ok(text) = std::fs::read_to_string(file) else {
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

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|value| !value.is_empty()).unwrap_or_else(|| default.to_string())
}

fn web_assets_built(root: &PathBuf) -> bool {
    root.join("public/pkg/rustbook_web.js").is_file() && root.join("public/pkg/rustbook_web_bg.wasm").is_file()
}

fn build_web_assets(root: &PathBuf) -> bool {
    println!("Building the RustBook web app...");
    let build = Command::new("cargo")
        .current_dir(root)
        .args(["build", "--release", "-p", "rustbook-web", "--target", "wasm32-unknown-unknown"])
        .status();
    if !matches!(build, Ok(status) if status.success()) {
        return false;
    }
    let bind = Command::new("wasm-bindgen")
        .current_dir(root)
        .args([
            "--target",
            "web",
            "--out-dir",
            "public/pkg",
            "--out-name",
            "rustbook_web",
            "target/wasm32-unknown-unknown/release/rustbook_web.wasm",
        ])
        .status();
    matches!(bind, Ok(status) if status.success())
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

async fn find_public_url(api: &str, client: &reqwest::Client) -> String {
    for _ in 0..60 {
        if let Ok(response) = client.get(api).send().await {
            if let Ok(data) = response.json::<Value>().await {
                let tunnels = data.get("tunnels").and_then(Value::as_array).cloned().unwrap_or_default();
                let urls: Vec<&str> = tunnels.iter().filter_map(|tunnel| tunnel.get("public_url").and_then(Value::as_str)).collect();
                if let Some(url) = urls.iter().find(|url| url.starts_with("https://")).copied().or_else(|| urls.first().copied()) {
                    if !url.is_empty() {
                        return url.to_string();
                    }
                }
            }
        }
        sleep(Duration::from_millis(500)).await;
    }
    String::new()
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
    let root = ServerOptions::default_root();
    load_env_file(&root);

    let port = env_or("PORT", "3000");
    let host = env_or("HOST", "127.0.0.1");
    let ngrok_domain = env_or("NGROK_DOMAIN", "");
    let ngrok_api = format!("http://127.0.0.1:{}/api/tunnels", env_or("NGROK_API_PORT", "4040"));
    let already_running = server_is_up(&port).await;

    if !already_running {
        match update::maybe_update(&root).await {
            Ok(UpdateOutcome::Continue) => {}
            Ok(UpdateOutcome::Restarting) => return,
            Err(error) => eprintln!("Skipping update check: {error}"),
        }
    }

    if !web_assets_built(&root) && !build_web_assets(&root) {
        eprintln!("The RustBook web app is not built. Set up the WebAssembly tools, then run ./scripts/build-web.sh:");
        eprintln!("  rustup target add wasm32-unknown-unknown");
        eprintln!("  cargo install wasm-bindgen-cli --version 0.2.130 --locked");
        std::process::exit(1);
    }

    let mut server_handle = None;
    if already_running {
        println!("RustBook is already running on port {port}.");
    } else {
        let mut options = ServerOptions::for_root(&root);
        let numeric_port: u16 = port.parse().unwrap_or(3000);
        options.port = numeric_port;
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
        match server.listen(addr).await {
            Ok(handle) => server_handle = Some(handle),
            Err(error) => {
                eprintln!("The RustBook server did not start on port {port}: {error}");
                std::process::exit(1);
            }
        }
    }

    println!("Opening a public tunnel...");
    let mut ngrok_args: Vec<String> = vec!["http".into(), port.clone(), "--log=stdout".into()];
    if !ngrok_domain.is_empty() {
        ngrok_args.push("--domain".into());
        ngrok_args.push(ngrok_domain.clone());
    }
    let child_handle: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    match Command::new("ngrok").args(&ngrok_args).stdin(Stdio::null()).stdout(Stdio::inherit()).stderr(Stdio::inherit()).spawn() {
        Ok(child) => {
            if let Ok(mut guard) = child_handle.lock() {
                *guard = Some(child);
            }
        }
        Err(_) => {
            eprintln!("ngrok is not installed. {SHARE_OPTIONS_HELP}");
            if let Some(handle) = server_handle.take() {
                handle.shutdown().await;
            }
            std::process::exit(1);
        }
    }

    let client = reqwest::Client::builder().timeout(Duration::from_millis(1000)).build().unwrap_or_else(|_| reqwest::Client::new());
    let url = find_public_url(&ngrok_api, &client).await;
    if url.is_empty() {
        eprintln!("Could not read the ngrok URL. Is another ngrok session already running?");
        kill_child(&child_handle);
        if let Some(handle) = server_handle.take() {
            handle.shutdown().await;
        }
        std::process::exit(1);
    }

    println!();
    println!("  RustBook is live at: {url}");
    println!("  Open that link on your iPhone, Mac, or Windows PC.");
    println!("  Press Ctrl+C to stop.");
    println!();

    wait_for_shutdown_signal().await;
    kill_child(&child_handle);
    if let Some(handle) = server_handle.take() {
        handle.shutdown().await;
    }
}
