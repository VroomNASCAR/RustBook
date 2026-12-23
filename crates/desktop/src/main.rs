//! RustBook desktop app: a single executable that starts RustBook locally and
//! opens your saved notebook in a native desktop window (not a browser tab).
//!
//! The web app and assets are embedded in the binary, and notebooks live in a
//! stable per-user data folder so launching this executable and running
//! `cargo run --release -p rustbook-share` always share the same notes.

// On Windows, release builds are GUI-subsystem apps so double-clicking the
// executable does not leave a console window open. Debug builds keep the
// console for `cargo run` and tests.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustbook_server::update::{self, UpdateOutcome};
use rustbook_server::{
    latest_space_id, load_env_file, use_embedded_assets, RustBookServer, ServerHandle, ServerOptions,
};
use tokio::net::lookup_host;

// A GUI-subsystem Windows app has no console and may not have valid stdout or
// stderr handles. The standard print macros panic on a failed write, so these
// helpers ignore write errors while keeping normal terminal/test output.
macro_rules! outln {
    () => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout());
    }};
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

macro_rules! errln {
    () => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr());
    }};
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

const USAGE: &str = "RustBook desktop app

Usage: RustBook [--no-open] [--data-dir <folder>]

Starts the local RustBook server, opens your saved notebook in a native window
and shares notes with `cargo run --release -p rustbook-share`.

Options:
  --no-open            Do not open the RustBook window automatically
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
                outln!("{USAGE}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                outln!("RustBook v{}", env!("CARGO_PKG_VERSION"));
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

struct ServerInfo {
    version: Option<String>,
    pid: Option<u32>,
}

async fn running_server(port: &str) -> Option<ServerInfo> {
    let client = reqwest::Client::builder().timeout(Duration::from_millis(1000)).build().ok()?;
    let response = client.get(format!("http://127.0.0.1:{port}/api/info")).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value: serde_json::Value = response.json().await.ok()?;
    Some(ServerInfo {
        version: value.get("version").and_then(serde_json::Value::as_str).map(str::to_owned),
        pid: value
            .get("pid")
            .and_then(serde_json::Value::as_u64)
            .and_then(|pid| u32::try_from(pid).ok()),
    })
}

fn kill_pid(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn kill_port_listener(port: u16) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = format!(
            "$listeners = @(Get-NetTCPConnection -LocalPort {port} -State Listen -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique); foreach ($owner in $listeners) {{ Stop-Process -Id $owner -Force -ErrorAction SilentlyContinue }}"
        );
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(unix)]
    {
        if let Ok(output) = Command::new("lsof")
            .args(["-ti", &format!("tcp:{port}"), "-sTCP:LISTEN"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        {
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
    }
}

async fn stop_server_instance(port: u16, pid: Option<u32>) -> bool {
    if let Some(pid) = pid {
        kill_pid(pid);
    }
    for _ in 0..20 {
        if running_server(&port.to_string()).await.is_none() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    kill_port_listener(port);
    for _ in 0..30 {
        if running_server(&port.to_string()).await.is_none() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn notebook_url(port: u16, data_dir: &Path) -> String {
    match latest_space_id(data_dir) {
        Some(id) => format!("http://127.0.0.1:{port}/?space={id}"),
        None => format!("http://127.0.0.1:{port}/"),
    }
}

fn open_browser(url: &str) {
    #[cfg(target_os = "windows")]
    let result = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // `cmd /C start` mangles Rust's quoted arguments on Windows (cmd sees
        // the escaped quotes as a literal path and reports `cannot find "\"`).
        // rundll32's URL handler takes the URL as a normal argument and opens
        // it in the default browser without a console window.
        Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
    };
    #[cfg(target_os = "macos")]
    let result = Command::new("open").arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = Command::new("xdg-open").arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    if let Err(error) = result {
        errln!("Could not open the browser automatically ({error}). Open this link: {url}");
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

fn launched_without_stdout() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let handle = std::io::stdout().as_raw_handle();
        handle.is_null() || handle as isize == -1
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn window_icon() -> Option<tao::window::Icon> {
    let bytes = include_bytes!("../../../assets/rustbook-mark.png");
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes.as_slice()));
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).ok()?;
    let pixels = &buffer[..info.buffer_size()];
    if info.color_type != png::ColorType::Rgba {
        return None;
    }
    tao::window::Icon::from_rgba(pixels.to_vec(), info.width, info.height).ok()
}

/// Show RustBook in its own native webview window. Returns only when the
/// window could not be created; closing the window shuts the server down and
/// exits the app.
fn run_window(
    url: &str,
    data_dir: &Path,
    runtime: tokio::runtime::Handle,
    server: Arc<Mutex<Option<ServerHandle>>>,
    ngrok: Arc<Mutex<Option<Child>>>,
) -> Result<(), String> {
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoop};
    use tao::window::WindowBuilder;
    use wry::{WebContext, WebViewBuilder};

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("RustBook")
        .with_inner_size(LogicalSize::new(1180.0, 820.0))
        .with_min_inner_size(LogicalSize::new(640.0, 480.0))
        .with_window_icon(window_icon())
        .build(&event_loop)
        .map_err(|error| format!("Could not create the RustBook window: {error}"))?;

    let webview_data = if data_dir.file_name().and_then(|name| name.to_str()) == Some("data") {
        data_dir.parent().map(|parent| parent.join("webview")).unwrap_or_else(|| data_dir.join("webview"))
    } else {
        data_dir.join("webview")
    };
    let _ = std::fs::create_dir_all(&webview_data);
    let mut context = WebContext::new(Some(webview_data));
    let builder = WebViewBuilder::new_with_web_context(&mut context).with_url(url);

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android"))]
    let webview = builder
        .build(&window)
        .map_err(|error| format!("Could not start the RustBook webview: {error}"))?;
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android")))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window
            .default_vbox()
            .ok_or_else(|| "Could not find the RustBook window container.".to_string())?;
        builder
            .build_gtk(vbox)
            .map_err(|error| format!("Could not start the RustBook webview: {error}"))?
    };

    event_loop.run(move |event, _, control_flow| {
        let _ = (&webview, &context);
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = event {
            kill_child(&ngrok);
            let server = server.lock().ok().and_then(|mut guard| guard.take());
            runtime.block_on(async move {
                if let Some(server) = server {
                    server.shutdown().await;
                }
            });
            std::process::exit(0);
        }
    });
}

struct Launch {
    url: String,
    data_dir: PathBuf,
    server: Option<ServerHandle>,
    ngrok: Arc<Mutex<Option<Child>>>,
    should_open: bool,
}

async fn prepare(port: String, host: String, ngrok_domain: String, root: PathBuf, should_open: bool) -> Launch {
    let numeric_port: u16 = port.parse().unwrap_or(3000);
    let mut running = running_server(&port).await;
    let already_running = running.is_some();

    // Standalone builds always ask about updates, even when an older hidden
    // background server is still running, so an old exe can update itself.
    let is_standalone = !update::is_source_checkout(&root) && !package_install(&root);
    let update_result = if is_standalone {
        update::maybe_update_standalone_with(if already_running { Some(numeric_port) } else { None }).await
    } else if already_running {
        Ok(UpdateOutcome::Continue)
    } else {
        update::maybe_update(&root).await
    };
    match update_result {
        Ok(UpdateOutcome::Continue) => {}
        Ok(UpdateOutcome::Restarting) => std::process::exit(0),
        Err(error) => errln!("Skipping update check: {error}"),
    }

    // If the process serving this port is a different version (for example an
    // old windowless exe that kept running after a manual replacement), stop
    // it and start this binary's server instead of opening stale UI.
    if let Some(server) = &running {
        if server.version.as_deref() != Some(env!("CARGO_PKG_VERSION")) {
            if stop_server_instance(numeric_port, server.pid).await {
                running = None;
            }
        }
    }

    let ngrok: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    let mut options = ServerOptions::for_app_root(&root);
    let data_dir = options.data_dir.clone();
    options.port = numeric_port;

    if running.is_some() {
        let url = notebook_url(numeric_port, &data_dir);
        outln!("RustBook is already running on port {port}.");
        outln!("Notes are saved in: {}", data_dir.display());
        outln!("Notebook URL: {url}");
        return Launch { url, data_dir, server: None, ngrok, should_open };
    }

    let addr: SocketAddr = match format!("{host}:{port}").parse() {
        Ok(addr) => addr,
        Err(_) => match lookup_host((host.as_str(), numeric_port)).await.ok().and_then(|mut addrs| addrs.next()) {
            Some(addr) => addr,
            None => {
                errln!("The RustBook server did not start on port {port}.");
                std::process::exit(1);
            }
        },
    };
    let server = RustBookServer::new(options);
    let handle = match server.listen(addr).await {
        Ok(handle) => handle,
        Err(error) => {
            errln!("The RustBook server did not start on port {port}: {error}");
            std::process::exit(1);
        }
    };
    let bound_port = handle.port();

    if !env_flag("RUSTBOOK_NO_TUNNEL") {
        let mut ngrok_args: Vec<String> = vec!["http".into(), bound_port.to_string(), "--log=stdout".into()];
        if !ngrok_domain.is_empty() {
            ngrok_args.push("--domain".into());
            ngrok_args.push(ngrok_domain.clone());
        }
        let mut ngrok_command = Command::new("ngrok");
        ngrok_command
            .args(&ngrok_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            ngrok_command.creation_flags(CREATE_NO_WINDOW);
        }
        match ngrok_command.spawn() {
            Ok(child) => {
                if let Ok(mut guard) = ngrok.lock() {
                    *guard = Some(child);
                }
            }
            Err(_) => {
                outln!("ngrok was not found; Share & sync will use your local network.");
            }
        }
    }

    let url = notebook_url(bound_port, &data_dir);
    outln!();
    outln!("  RustBook is running at http://127.0.0.1:{bound_port}");
    outln!("  Notebook URL: {url}");
    outln!("  Notes are saved in: {}", data_dir.display());
    outln!("  Press Ctrl+C to stop.");
    outln!();
    Launch { url, data_dir, server: Some(handle), ngrok, should_open }
}

fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            errln!("{error}\n\n{USAGE}");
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
    // Open the native window when a person is running the app in a terminal or
    // double-clicked the Windows .exe. Piped/headless test runs still print
    // the URL without opening a window. A GUI-subsystem Windows app started
    // from Explorer has no inherited stdout handle, so its terminal check is
    // false even though it should open the window.
    let should_open = !no_open && (std::io::stdout().is_terminal() || launched_without_stdout());

    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            errln!("Could not start RustBook: {error}");
            std::process::exit(1);
        }
    };
    let launch = runtime.block_on(prepare(port, host, ngrok_domain, root, should_open));
    let server = Arc::new(Mutex::new(launch.server));

    if !launch.should_open {
        runtime.block_on(wait_for_shutdown_signal());
        kill_child(&launch.ngrok);
        if let Some(handle) = server.lock().ok().and_then(|mut guard| guard.take()) {
            runtime.block_on(handle.shutdown());
        }
        return;
    }

    // Closing the terminal / pressing Ctrl+C should also close the window.
    let signal_server = server.clone();
    let signal_ngrok = launch.ngrok.clone();
    runtime.handle().spawn(async move {
        wait_for_shutdown_signal().await;
        kill_child(&signal_ngrok);
        let handle = signal_server.lock().ok().and_then(|mut guard| guard.take());
        if let Some(handle) = handle {
            handle.shutdown().await;
        }
        std::process::exit(0);
    });

    if let Err(error) = run_window(&launch.url, &launch.data_dir, runtime.handle().clone(), server.clone(), launch.ngrok.clone()) {
        errln!("Could not open the RustBook window ({error}). Opening in your browser instead.");
        open_browser(&launch.url);
        runtime.block_on(wait_for_shutdown_signal());
        kill_child(&launch.ngrok);
        if let Some(handle) = server.lock().ok().and_then(|mut guard| guard.take()) {
            runtime.block_on(handle.shutdown());
        }
    }
}
