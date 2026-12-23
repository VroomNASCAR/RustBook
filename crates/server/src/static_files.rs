//! Static file resolution and responses for `public/` and `assets/`.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};

pub struct FileData {
    pub path: PathBuf,
    pub data: Vec<u8>,
}

/// Resolve a decoded URL path against `base`, refusing anything that would
/// climb out of it (`..`). Mirrors Node's `path.resolve(base, '.' + decoded)`
/// followed by the confinement check.
pub fn safe_join(base: &Path, decoded: &str) -> Option<PathBuf> {
    if !decoded.starts_with('/') || decoded.contains('\0') {
        return None;
    }
    let mut out = base.to_path_buf();
    // Split on both separators so Windows-style `..\\` tricks are caught on
    // every platform, then check that each step stays inside `base`.
    for part in decoded.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if out == base {
                    return None;
                }
                out.pop();
            }
            other => {
                // Drive letters (`C:`) and NTFS alternate streams (`file:stream`)
                // must never appear in a URL path component.
                if other.contains(':') {
                    return None;
                }
                out.push(other);
            }
        }
    }
    if out != base && out.starts_with(base) {
        Some(out)
    } else {
        None
    }
}


/// Turn a decoded URL path into the key used by the embedded asset table,
/// e.g. `/pkg/app.wasm` under `public` becomes `public/pkg/app.wasm`.
pub fn embedded_key(base: &str, decoded: &str) -> Option<String> {
    if !decoded.starts_with('/') || decoded.contains('\0') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in decoded.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => {
                if other.contains(':') {
                    return None;
                }
                parts.push(other);
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!("{base}/{}", parts.join("/")))
}

/// A browser-app file built into this executable, when the disk copy is absent.
pub fn load_embedded(key: &str, display_path: &str) -> Option<FileData> {
    let data = crate::embedded::file(key)?;
    Some(FileData { path: PathBuf::from(display_path), data: data.to_vec() })
}

pub async fn load_file(path: &Path) -> Option<FileData> {
    let stat = tokio::fs::metadata(path).await.ok()?;
    if !stat.is_file() {
        return None;
    }
    let data = tokio::fs::read(path).await.ok()?;
    Some(FileData { path: path.to_path_buf(), data })
}

pub fn mime_for(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|ext| ext.to_str()).unwrap_or("").to_ascii_lowercase()
}

const CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' data:; connect-src 'self'; manifest-src 'self'; worker-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// A file from `assets/`: long-lived cache, no HTML so no CSP needed.
pub fn file_response(file: &FileData, _allow_cache: bool) -> Response {
    let mime = mime_for(&file.path);
    let builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, file.data.len())
        .header(header::CACHE_CONTROL, "public, max-age=86400");
    builder.body(Body::from(file.data.clone())).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// A file from `public/`: security headers, with CSP for HTML.
pub fn public_response(file: &FileData, head_only: bool) -> Response {
    let ext = extension(&file.path);
    let mime = mime_for(&file.path);
    let is_html = ext == "html";
    let is_volatile = is_html || ext == "webmanifest" || file.path.ends_with("sw.js");
    let cache = if is_volatile { "no-cache, no-store, must-revalidate" } else { "no-cache" };

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, file.data.len())
        .header(header::CACHE_CONTROL, cache)
        .header("X-Content-Type-Options", "nosniff")
        .header("Referrer-Policy", "no-referrer")
        .header("X-Frame-Options", "DENY");
    if is_html {
        builder = builder.header("Content-Security-Policy", CSP);
    }
    let body = if head_only { Body::empty() } else { Body::from(file.data.clone()) };
    builder.body(body).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Rewrite the manifest so a Home Screen install opens `space_id` instead of
/// the bare origin. The space id must already be validated by the caller.
pub fn manifest_for_space(data: &[u8], space_id: &str) -> Option<Vec<u8>> {
    let mut value: serde_json::Value = serde_json::from_slice(data).ok()?;
    let object = value.as_object_mut()?;
    let start = format!("/?space={space_id}");
    object.insert("id".to_string(), serde_json::Value::String(start.clone()));
    object.insert("start_url".to_string(), serde_json::Value::String(start));
    serde_json::to_vec_pretty(&value).ok()
}

/// Point the manifest `<link>` in an HTML shell at the space-specific manifest.
pub fn html_for_space(data: &[u8], space_id: &str) -> Option<Vec<u8>> {
    let html = std::str::from_utf8(data).ok()?;
    let plain = r#"href="/manifest.webmanifest""#;
    if !html.contains(plain) {
        return None;
    }
    let scoped = format!(r#"href="/manifest.webmanifest?space={space_id}""#);
    Some(html.replacen(plain, &scoped, 1).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_join_confines_paths() {
        let base = Path::new("/srv/public");
        assert_eq!(safe_join(base, "/index.html"), Some(PathBuf::from("/srv/public/index.html")));
        assert_eq!(safe_join(base, "/js/app.js"), Some(PathBuf::from("/srv/public/js/app.js")));
        assert_eq!(safe_join(base, "/../package.json"), None);
        assert_eq!(safe_join(base, "/js/../../package.json"), None);
        // Windows-style separators and drive/stream syntax must be rejected too.
        assert_eq!(safe_join(base, "/..\\..\\package.json"), None);
        assert_eq!(safe_join(base, "/js\\..\\..\\package.json"), None);
        assert_eq!(safe_join(base, "/js\\app.js"), Some(PathBuf::from("/srv/public/js/app.js")));
        assert_eq!(safe_join(base, "/C:/Windows/win.ini"), None);
        assert_eq!(safe_join(base, "/index.html:stream"), None);
        assert_eq!(safe_join(base, "/"), None);
        assert_eq!(safe_join(base, "/a/./b"), Some(PathBuf::from("/srv/public/a/b")));
    }

    #[test]
    fn manifest_can_be_scoped_to_a_space_for_home_screen_installs() {
        let base = br#"{"name":"RustBook","id":"/","start_url":"/","scope":"/"}"#;
        let scoped = manifest_for_space(base, "abcdefghijklmnopqrstuvwx").expect("manifest patched");
        let value: serde_json::Value = serde_json::from_slice(&scoped).unwrap();
        assert_eq!(value["id"], "/?space=abcdefghijklmnopqrstuvwx");
        assert_eq!(value["start_url"], "/?space=abcdefghijklmnopqrstuvwx");
        assert_eq!(value["scope"], "/");
        assert!(manifest_for_space(b"not json", "abcdefghijklmnopqrstuvwx").is_none());
    }

    #[test]
    fn html_manifest_link_can_be_scoped_to_a_space() {
        let html = br#"<link rel="manifest" href="/manifest.webmanifest">"#;
        let scoped = html_for_space(html, "abcdefghijklmnopqrstuvwx").expect("html patched");
        let text = String::from_utf8(scoped).unwrap();
        assert!(text.contains(r#"href="/manifest.webmanifest?space=abcdefghijklmnopqrstuvwx""#));
        assert!(!text.contains(r#"href="/manifest.webmanifest""#));
    }

    #[test]
    fn embedded_keys_stay_inside_their_base() {
        assert_eq!(embedded_key("public", "/index.html").as_deref(), Some("public/index.html"));
        assert_eq!(embedded_key("public", "/pkg/rustbook_web_bg.wasm").as_deref(), Some("public/pkg/rustbook_web_bg.wasm"));
        assert_eq!(embedded_key("assets", "/rustbook-mark.png").as_deref(), Some("assets/rustbook-mark.png"));
        assert_eq!(embedded_key("public", "/../secret"), None);
        assert_eq!(embedded_key("public", "/"), None);
        assert_eq!(embedded_key("public", "/C:/Windows/win.ini"), None);
    }

    #[test]
    fn mime_types_match_the_old_server() {
        assert_eq!(mime_for(Path::new("index.html")), "text/html; charset=utf-8");
        assert_eq!(mime_for(Path::new("app.wasm")), "application/wasm");
        assert_eq!(mime_for(Path::new("manifest.webmanifest")), "application/manifest+json; charset=utf-8");
        assert_eq!(mime_for(Path::new("icon.svg")), "image/svg+xml");
        assert_eq!(mime_for(Path::new("blob.bin")), "application/octet-stream");
    }
}
