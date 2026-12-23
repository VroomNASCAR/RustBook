//! RustBook server entry point: `PORT` and `HOST` configure where it listens.

use std::net::SocketAddr;

use rustbook_server::{load_env_file, use_embedded_assets, RustBookServer, ServerOptions};

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("PORT").ok().and_then(|value| value.trim().parse().ok()).unwrap_or(3000);
    let host = std::env::var("HOST").ok().filter(|value| !value.is_empty()).unwrap_or_else(|| "0.0.0.0".to_string());
    let addr: SocketAddr = match format!("{host}:{port}").parse() {
        Ok(addr) => addr,
        Err(_) => {
            eprintln!("Invalid HOST or PORT ({host}:{port}).");
            std::process::exit(1);
        }
    };

    use_embedded_assets();
    let root = ServerOptions::default_root();
    load_env_file(&root);
    if !root.join("public/pkg/rustbook_web_bg.wasm").is_file() && !root.join("public").is_dir() {
        eprintln!("Warning: the web app is not built yet. Run ./scripts/build-web.sh (or make build-web).");
    }
    let mut options = ServerOptions::for_app_root(&root);
    options.port = port;
    let server = RustBookServer::new(options);
    let handle = match server.listen(addr).await {
        Ok(handle) => handle,
        Err(error) => {
            eprintln!("Could not start RustBook on {addr}: {error}");
            std::process::exit(1);
        }
    };

    println!("\n  RustBook is running at http://localhost:{}\n", handle.port());
    println!("  Open it on another device with the Share & sync link inside the app.");
    println!("  Press Ctrl+C to stop.\n");

    wait_for_shutdown().await;
    handle.shutdown().await;
}

async fn wait_for_shutdown() {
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
