//! RustBook's HTTP + SSE server: JSON API, live sync streams and static files.

mod embedded;
mod sse;
mod static_files;
mod state;
pub mod update;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use rustbook_core::migrate::parse_space;
use rustbook_core::seed::{create_blank_space, create_seed_space};
use rustbook_core::time::now_iso;
use rustbook_core::validate::{normalize_ops, ops_to_values};
use rustbook_core::{apply_ops, HttpError, Space};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub use state::{
    latest_space_id, load_env_file, migrate_legacy_data, persistent_data_dir, resolve_data_dir,
    ServerOptions, DATA_DIR_ENV, DEFAULT_MAX_SPACES, DEFAULT_MAX_STREAM_SUBSCRIBERS, DEFAULT_TUNNEL_API,
};

/// Serve the browser app and assets that were built into this executable when
/// no `public/` or `assets/` folder is available on disk (single-file desktop app).
pub fn use_embedded_assets() {
    embedded::enable();
}

/// Request bodies are capped at 1 MB.
pub const MAX_BODY_BYTES: usize = 1_000_000;

/// Everything a request handler needs.
pub struct AppState {
    pub(crate) options: ServerOptions,
    pub(crate) spaces: tokio::sync::Mutex<HashMap<String, Space>>,
    pub(crate) subscribers: std::sync::Mutex<HashMap<String, HashMap<u64, tokio::sync::mpsc::UnboundedSender<String>>>>,
    pub(crate) next_subscriber: std::sync::atomic::AtomicU64,
    pub(crate) stream_count: std::sync::atomic::AtomicUsize,
    pub(crate) public_url_cache: std::sync::Mutex<(String, std::time::Instant)>,
    pub(crate) port: AtomicU16,
    pub(crate) http: reqwest::Client,
}

impl AppState {
    pub(crate) async fn load_space(&self, id: &str) -> Result<Option<Space>, HttpError> {
        let mut spaces = self.spaces.lock().await;
        if let Some(space) = spaces.get(id) {
            return Ok(Some(space.clone()));
        }
        let file = self.options.data_dir.join(format!("{id}.json"));
        match tokio::fs::read_to_string(&file).await {
            Ok(raw) => {
                let space = parse_space(&raw).map_err(|_| HttpError::new(500, "Something went wrong."))?;
                spaces.insert(id.to_string(), space.clone());
                Ok(Some(space))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(HttpError::new(500, "Something went wrong.")),
        }
    }

    /// Persist a space atomically (write a temp file, then rename it over the real one).
    pub(crate) async fn save_space(&self, space: &Space) -> Result<(), HttpError> {
        let dir = &self.options.data_dir;
        let target = dir.join(format!("{}.json", space.id));
        let serialized = serde_json::to_string(space).map_err(|_| HttpError::new(500, "Something went wrong."))?;
        tokio::fs::create_dir_all(dir).await.map_err(|_| HttpError::new(500, "Something went wrong."))?;
        let nonce: u64 = rand_nonce();
        let temp = dir.join(format!("{}.json.{}.{:x}.tmp", space.id, std::process::id(), nonce));
        tokio::fs::write(&temp, serialized).await.map_err(|_| HttpError::new(500, "Something went wrong."))?;
        tokio::fs::rename(&temp, &target).await.map_err(|_| HttpError::new(500, "Something went wrong."))?;
        Ok(())
    }
}

fn rand_nonce() -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    hasher.finish()
}

/// The RustBook server. Cheap to wrap in an `Arc`; all state is shared.
pub struct RustBookServer {
    state: Arc<AppState>,
}

/// A running server: its address, background task and shutdown handle.
pub struct ServerHandle {
    pub addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl ServerHandle {
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    /// Stop accepting connections, give in-flight requests a moment to finish,
    /// then abort anything still open (such as live event streams).
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(mut task) = self.task.take() {
            if tokio::time::timeout(Duration::from_millis(500), &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
    }

    /// Wait until the server stops.
    pub async fn wait(mut self) {
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl RustBookServer {
    pub fn new(options: ServerOptions) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(1500))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let state = Arc::new(AppState {
            options,
            spaces: tokio::sync::Mutex::new(HashMap::new()),
            subscribers: std::sync::Mutex::new(HashMap::new()),
            next_subscriber: std::sync::atomic::AtomicU64::new(1),
            stream_count: std::sync::atomic::AtomicUsize::new(0),
            public_url_cache: std::sync::Mutex::new((String::new(), std::time::Instant::now() - Duration::from_secs(3600))),
            port: AtomicU16::new(0),
            http,
        });
        Arc::new(RustBookServer { state })
    }

    pub fn port(&self) -> u16 {
        self.state.port.load(Ordering::Relaxed)
    }

    fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/api/spaces", post(create_space).fallback(method_not_allowed))
            .route("/api/spaces/{id}", get(get_space).fallback(method_not_allowed))
            .route("/api/spaces/{id}/ops", post(post_ops).fallback(method_not_allowed))
            .route("/api/spaces/{id}/events", get(space_events).fallback(method_not_allowed))
            .route("/api/info", get(api_info).fallback(method_not_allowed))
            .route("/assets/{*path}", get(asset_file).fallback(method_not_allowed))
            .fallback(serve_public)
            .with_state(self.state.clone())
    }

    /// Bind and start serving. `addr` may use port 0 to pick a free port.
    pub async fn listen(self: &Arc<Self>, addr: SocketAddr) -> std::io::Result<ServerHandle> {
        let listener = TcpListener::bind(addr).await?;
        let local = listener.local_addr()?;
        self.state.port.store(local.port(), Ordering::Relaxed);
        let router = self.router();
        let (tx, rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let shutdown = async move {
                let _ = rx.await;
            };
            let _ = axum::serve(listener, router).with_graceful_shutdown(shutdown).await;
        });
        Ok(ServerHandle { addr: local, shutdown: Some(tx), task: Some(task) })
    }

    /// Create one space and persist it; returns it.
    pub async fn create_space_with(&self, seed: bool) -> Result<Space, HttpError> {
        let mut spaces = self.state.spaces.lock().await;
        if spaces.len() >= self.state.options.max_spaces {
            return Err(HttpError::new(429, "This RustBook server reached its notebook limit."));
        }
        let space = if seed { create_seed_space() } else { create_blank_space() };
        spaces.insert(space.id.clone(), space.clone());
        if let Err(error) = self.state.save_space(&space).await {
            spaces.remove(&space.id);
            return Err(error);
        }
        Ok(space)
    }
}

/// Valid ids in API paths: `/api/spaces/<id>` where id is 10–64 url-safe chars.
fn valid_space_id(id: &str) -> bool {
    (10..=64).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn json_response(status: u16, value: &Value) -> Response {
    let body = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CONTENT_LENGTH, body.len())
        .header(header::CACHE_CONTROL, "no-store, no-cache, must-revalidate")
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(crate) fn text_response(status: u16, value: &str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(value.to_string()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// JSON error envelope used by the API.
pub struct ApiError(pub HttpError);

impl From<HttpError> for ApiError {
    fn from(error: HttpError) -> Self {
        ApiError(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        json_response(self.0.status, &json!({ "error": self.0.message }))
    }
}

async fn method_not_allowed() -> Response {
    text_response(405, "Method not allowed.")
}

/// Read and parse a JSON request body, enforcing the size cap.
async fn read_json(body: Body) -> Result<Value, HttpError> {
    let bytes = match to_bytes(body, MAX_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => return Err(HttpError::new(413, "Request body is too large.")),
    };
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|_| HttpError::new(400, "Request body is not valid JSON."))
}

async fn create_space(State(state): State<Arc<AppState>>, headers: HeaderMap, body: Body) -> Response {
    // Browsers always attach a Content-Type to cross-site form posts; only
    // accept JSON (or no header, as the app's own fetch sends).
    if let Some(content_type) = headers.get(header::CONTENT_TYPE) {
        let content_type = content_type.to_str().unwrap_or("").to_ascii_lowercase();
        if !content_type.contains("application/json") {
            return ApiError(HttpError::new(415, "Send the request as application/json.")).into_response();
        }
    }
    let body = match read_json(body).await {
        Ok(body) => body,
        Err(error) => return ApiError(error).into_response(),
    };
    let seed = body.get("seed").and_then(Value::as_bool).unwrap_or(true);
    let mut spaces = state.spaces.lock().await;
    if spaces.len() >= state.options.max_spaces {
        return ApiError(HttpError::new(429, "This RustBook server reached its notebook limit.")).into_response();
    }
    let space = if seed { create_seed_space() } else { create_blank_space() };
    spaces.insert(space.id.clone(), space.clone());
    if let Err(error) = state.save_space(&space).await {
        spaces.remove(&space.id);
        return ApiError(error).into_response();
    }
    drop(spaces);
    json_response(201, &json!({ "doc": space }))
}

async fn get_space(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    if !valid_space_id(&id) {
        return text_response(404, "Not found.");
    }
    match state.load_space(&id).await {
        Ok(Some(space)) => json_response(200, &json!({ "doc": space })),
        Ok(None) => ApiError(HttpError::new(404, "That notebook was not found.")).into_response(),
        Err(error) => ApiError(error).into_response(),
    }
}

async fn post_ops(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if !valid_space_id(&id) {
        return text_response(405, "Method not allowed.");
    }
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !content_type.contains("application/json") {
        return ApiError(HttpError::new(415, "Send operations as application/json.")).into_response();
    }
    match post_ops_inner(&state, &id, body).await {
        Ok(response) => response,
        Err(error) => ApiError(error).into_response(),
    }
}

async fn post_ops_inner(state: &Arc<AppState>, id: &str, body: Body) -> Result<Response, HttpError> {
    // Reject unknown notebooks before reading the body, like the Node server did.
    if state.load_space(id).await?.is_none() {
        return Ok(ApiError(HttpError::new(404, "That notebook was not found.")).into_response());
    }
    let body = read_json(body).await?;
    let now = now_iso();
    let ops = normalize_ops(&body, &now)?;
    let values = ops_to_values(&ops);

    let mut spaces = state.spaces.lock().await;
    let Some(space) = spaces.get_mut(id) else {
        return Ok(ApiError(HttpError::new(404, "That notebook was not found.")).into_response());
    };
    let applied = apply_ops(space, &values);
    if applied == 0 {
        return Ok(json_response(200, &json!({ "revision": space.revision, "applied": 0 })));
    }
    space.revision = space.revision.saturating_add(1);
    space.updated_at = now;
    let revision = space.revision;
    state.save_space(space).await?;
    drop(spaces);

    sse::broadcast(state, id, "ops", &json!({ "revision": revision, "ops": values }));
    Ok(json_response(200, &json!({ "revision": revision, "applied": applied })))
}

#[derive(Debug, Default, serde::Deserialize)]
struct EventsQuery {
    since: Option<String>,
    #[allow(dead_code)]
    device: Option<String>,
}

async fn space_events(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<EventsQuery>,
) -> Response {
    if !valid_space_id(&id) {
        return text_response(404, "Not found.");
    }
    let space = match state.load_space(&id).await {
        Ok(Some(space)) => space,
        Ok(None) => return ApiError(HttpError::new(404, "That notebook was not found.")).into_response(),
        Err(error) => return ApiError(error).into_response(),
    };
    sse::open_stream(&state, &id, &space, query.since.as_deref()).await
}

async fn api_info(State(state): State<Arc<AppState>>) -> Response {
    let lan_urls = lan_urls(state.port.load(Ordering::Relaxed));
    let public_url = sse::public_url(&state).await;
    json_response(
        200,
        &json!({
            "lanUrls": lan_urls,
            "publicUrl": public_url,
            // Lets the desktop app tell which build is serving this port so a
            // newly launched executable can replace a stale background server.
            "version": env!("CARGO_PKG_VERSION"),
            "pid": std::process::id(),
        }),
    )
}

/// Addresses other devices on the same network can use to reach this server.
fn lan_urls(port: u16) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return result;
    };
    for interface in interfaces {
        if interface.is_loopback() {
            continue;
        }
        if let if_addrs::IfAddr::V4(v4) = interface.addr {
            let ip = v4.ip;
            if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
                continue;
            }
            let url = format!("http://{ip}:{port}");
            if !result.contains(&url) {
                result.push(url);
            }
        }
    }
    result
}

async fn asset_file(State(state): State<Arc<AppState>>, Path(path): Path<String>) -> Response {
    let decoded = match percent_encoding::percent_decode_str(&format!("/{path}")).decode_utf8() {
        Ok(decoded) => decoded.into_owned(),
        Err(_) => return response_or_404(),
    };
    let Some(file_path) = static_files::safe_join(&state.options.assets_dir, &decoded) else {
        return response_or_404();
    };
    match static_files::load_file(&file_path).await {
        Some(file) => static_files::file_response(&file, true),
        None => match static_files::embedded_key("assets", &decoded)
            .and_then(|key| static_files::load_embedded(&key, &decoded))
        {
            Some(file) => static_files::file_response(&file, true),
            None => response_or_404(),
        },
    }
}

fn response_or_404() -> Response {
    text_response(404, "Not found.")
}

/// Decode one query-string parameter (`?name=value`).
fn query_param(query: &str, name: &str) -> Option<String> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let Ok(key) = percent_encoding::percent_decode_str(key).decode_utf8() else { continue };
        if key == name {
            return percent_encoding::percent_decode_str(value).decode_utf8().ok().map(|value| value.into_owned());
        }
    }
    None
}

async fn serve_public(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let method = req.method().clone();
    let pathname = req.uri().path().to_string();
    let space = query_param(req.uri().query().unwrap_or(""), "space").filter(|id| valid_space_id(id));

    let target = if pathname == "/" { "/index.html" } else { pathname.as_str() };
    let decoded = match percent_encoding::percent_decode_str(target).decode_utf8() {
        Ok(decoded) => decoded.into_owned(),
        Err(_) => return text_response(400, "Bad request."),
    };
    let file_path = match static_files::safe_join(&state.options.public_dir, &decoded) {
        Some(path) => path,
        None => return text_response(400, "Bad request."),
    };

    if method != Method::GET && method != Method::HEAD {
        return text_response(405, "Method not allowed.");
    }

    let mut file = match static_files::load_file(&file_path).await {
        Some(file) => file,
        None => match static_files::embedded_key("public", &decoded)
            .and_then(|key| static_files::load_embedded(&key, &decoded))
        {
            Some(file) => file,
            None => return text_response(404, "Not found."),
        },
    };
    if let Some(space_id) = &space {
        if pathname == "/" || pathname == "/index.html" {
            if let Some(html) = static_files::html_for_space(&file.data, space_id) {
                file.data = html;
            }
        } else if pathname == "/manifest.webmanifest" {
            if let Some(manifest) = static_files::manifest_for_space(&file.data, space_id) {
                file.data = manifest;
            }
        }
    }
    static_files::public_response(&file, method == Method::HEAD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_urls_skip_link_local() {
        // Just make sure the helper runs and returns usable URLs.
        for url in lan_urls(3000) {
            assert!(url.starts_with("http://"));
            assert!(url.ends_with(":3000"));
            assert!(!url.contains("169.254."));
        }
    }

    #[test]
    fn body_limit_is_one_megabyte() {
        assert_eq!(MAX_BODY_BYTES, 1_000_000);
        assert_eq!(rustbook_core::ops::LIMITS.ops, 100);
    }
}
