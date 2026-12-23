//! End-to-end tests for the RustBook HTTP API, live sync stream and static files.

use std::net::SocketAddr;
use std::path::PathBuf;

use futures_util::StreamExt;
use rustbook_server::{RustBookServer, ServerHandle, ServerOptions};
use serde_json::{json, Value};
use tempfile::TempDir;

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn options(data_dir: &TempDir) -> ServerOptions {
    let root = project_root();
    ServerOptions {
        data_dir: data_dir.path().to_path_buf(),
        public_dir: root.join("public"),
        assets_dir: root.join("assets"),
        max_spaces: 500,
        max_stream_subscribers: 200,
        tunnel_api: "http://127.0.0.1:1/api/tunnels".to_string(),
        port: 0,
    }
}

async fn start(options: ServerOptions) -> ServerHandle {
    let server = RustBookServer::new(options);
    server.listen(SocketAddr::from(([127, 0, 0, 1], 0))).await.expect("server binds")
}

async fn with_server<F, Fut>(f: F)
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let data_dir = TempDir::new().expect("temp dir");
    let handle = start(options(&data_dir)).await;
    let base = handle.url();
    f(base).await;
    handle.shutdown().await;
}

async fn create_space(client: &reqwest::Client, base: &str) -> Value {
    let response = client.post(format!("{base}/api/spaces")).send().await.expect("create request");
    assert_eq!(response.status(), 201);
    response.json::<Value>().await.expect("create json")
}

async fn next_text<S, B>(stream: &mut S, until: &str) -> String
where
    S: futures_util::Stream<Item = Result<B, reqwest::Error>> + Unpin,
    B: AsRef<[u8]>,
{
    let mut text = String::new();
    while !text.contains(until) {
        match tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await {
            Ok(Some(Ok(chunk))) => text.push_str(&String::from_utf8_lossy(chunk.as_ref())),
            _ => break,
        }
    }
    text
}

#[tokio::test]
async fn http_create_and_sync_flow() {
    with_server(|base| async move {
        let client = reqwest::Client::new();
        let created = create_space(&client, &base).await;
        let space_id = created["doc"]["id"].as_str().unwrap().to_string();
        assert!(space_id.len() >= 10);

        let note_id = created["doc"]["notes"][0]["id"].as_str().unwrap().to_string();
        let op = json!({
            "type": "note.update",
            "noteId": note_id,
            "patch": { "body": "A synced note" },
            "at": "2025-01-01T00:00:00.000Z",
        });
        let ops_response = client
            .post(format!("{base}/api/spaces/{space_id}/ops"))
            .header("Content-Type", "application/json")
            .body(serde_json::to_string(&json!({ "ops": [op] })).unwrap())
            .send()
            .await
            .expect("ops request");
        assert_eq!(ops_response.status(), 200);
        let ops_data: Value = ops_response.json().await.unwrap();
        assert_eq!(ops_data["applied"], 1);
        assert_eq!(ops_data["revision"], 1);

        let got: Value = client.get(format!("{base}/api/spaces/{space_id}")).send().await.unwrap().json().await.unwrap();
        let note = got["doc"]["notes"].as_array().unwrap().iter().find(|n| n["id"] == note_id).unwrap();
        assert_eq!(note["body"], "A synced note");
        assert_eq!(got["doc"]["revision"], 1);
    })
    .await;
}

#[tokio::test]
async fn sse_snapshot_arrives_when_revision_differs() {
    let data_dir = TempDir::new().unwrap();
    let handle = start(options(&data_dir)).await;
    let base = handle.url();
    let client = reqwest::Client::new();

    let created = create_space(&client, &base).await;
    let space_id = created["doc"]["id"].as_str().unwrap();

    let response = client.get(format!("{base}/api/spaces/{space_id}/events?since=999")).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("content-type").unwrap().to_str().unwrap().starts_with("text/event-stream"));

    let mut stream = response.bytes_stream();
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while !text.contains("event: snapshot") && tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(chunk))) => text.push_str(&String::from_utf8_lossy(&chunk)),
            _ => break,
        }
    }
    drop(stream);
    assert!(text.contains("event: snapshot"), "got: {text:?}");
    assert!(text.contains("retry: 3000"));
    assert!(text.contains(&space_id));
    handle.shutdown().await;
}

#[tokio::test]
async fn sse_ready_when_since_matches_and_ops_broadcast() {
    let data_dir = TempDir::new().unwrap();
    let handle = start(options(&data_dir)).await;
    let base = handle.url();
    let client = reqwest::Client::new();

    let created = create_space(&client, &base).await;
    let space_id = created["doc"]["id"].as_str().unwrap().to_string();
    let note_id = created["doc"]["notes"][0]["id"].as_str().unwrap().to_string();

    let response = client.get(format!("{base}/api/spaces/{space_id}/events?since=0")).send().await.unwrap();
    let mut stream = response.bytes_stream();
    let first = next_text(&mut stream, "event: ready").await;
    assert!(first.contains("event: ready"), "got: {first:?}");
    assert!(first.contains("\"peers\":1"));
    let second = next_text(&mut stream, "event: presence").await;
    assert!(second.contains("event: presence"), "got: {second:?}");
    assert!(second.contains("\"count\":1"));

    // Another device submits an update; this stream receives the ops event.
    let op = json!({ "type": "note.update", "noteId": note_id, "patch": { "body": "live" }, "at": "2025-01-01T00:00:00.000Z" });
    let ops_response = client
        .post(format!("{base}/api/spaces/{space_id}/ops"))
        .json(&json!({ "ops": [op] }))
        .send()
        .await
        .unwrap();
    assert_eq!(ops_response.status(), 200);
    let broadcast = next_text(&mut stream, "event: ops").await;
    assert!(broadcast.contains("event: ops"), "got: {broadcast:?}");
    assert!(broadcast.contains("\"revision\":1"));
    assert!(broadcast.contains("live"));
    drop(stream);
    handle.shutdown().await;
}

#[tokio::test]
async fn static_files_send_security_headers_and_csp_for_html() {
    with_server(|base| async move {
        let client = reqwest::Client::new();
        let page = client.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(page.status(), 200);
        assert_eq!(page.headers().get("x-content-type-options").unwrap(), "nosniff");
        assert_eq!(page.headers().get("x-frame-options").unwrap(), "DENY");
        assert_eq!(page.headers().get("referrer-policy").unwrap(), "no-referrer");
        let csp = page.headers().get("content-security-policy").unwrap().to_str().unwrap().to_string();
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("frame-ancestors 'none'"));
        assert!(page.headers().get("cache-control").unwrap().to_str().unwrap().contains("no-store"));

        let css = client.get(format!("{base}/styles.css")).send().await.unwrap();
        assert_eq!(css.status(), 200);
        assert_eq!(css.headers().get("x-content-type-options").unwrap(), "nosniff");
        assert!(css.headers().get("content-security-policy").is_none());
        assert_eq!(css.headers().get("cache-control").unwrap(), "no-cache");
        assert!(css.headers().get("content-type").unwrap().to_str().unwrap().starts_with("text/css"));

        let head = client.head(format!("{base}/styles.css")).send().await.unwrap();
        assert_eq!(head.status(), 200);
        assert!(head.headers().get("content-length").is_some());
    })
    .await;
}

#[tokio::test]
async fn manifest_and_index_scope_home_screen_installs_to_the_notebook() {
    with_server(|base| async move {
        let client = reqwest::Client::new();
        let space = "abcdefghijklmnopqrstuvwx";

        let manifest: Value = client
            .get(format!("{base}/manifest.webmanifest?space={space}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(manifest["start_url"], format!("/?space={space}"));
        assert_eq!(manifest["id"], format!("/?space={space}"));
        assert_eq!(manifest["scope"], "/");
        let icons = manifest["icons"].as_array().unwrap();
        assert!(icons.iter().any(|icon| icon["src"] == "/icons/apple-touch-icon.png"));

        let plain: Value = client
            .get(format!("{base}/manifest.webmanifest"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(plain["start_url"], "/");

        let bad: Value = client
            .get(format!("{base}/manifest.webmanifest?space=bad"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad["start_url"], "/");

        let page = client.get(format!("{base}/?space={space}")).send().await.unwrap().text().await.unwrap();
        assert!(page.contains(&format!(r#"href="/manifest.webmanifest?space={space}""#)));
        assert!(page.contains(r#"rel="apple-touch-icon""#));

        let root_icon = client.get(format!("{base}/apple-touch-icon.png")).send().await.unwrap();
        assert_eq!(root_icon.status(), 200);
        assert_eq!(root_icon.headers().get("content-type").unwrap(), "image/png");
    })
    .await;
}

#[tokio::test]
async fn path_traversal_is_rejected() {
    with_server(|base| async move {
        let client = reqwest::Client::new();
        // Send the path verbatim; URL builders would normalize `..` away.
        for attempt in ["..%2f..%2fpackage.json", "..%5c..%5cpackage.json", "js%2f..%2f..%2fpackage.json"] {
            let response = client.get(format!("{base}/{attempt}")).send().await.unwrap();
            assert!(response.status() == 400 || response.status() == 404, "{attempt}: status {}", response.status());
            let text = response.text().await.unwrap();
            assert!(!text.contains("\"name\": \"rustbook-server\""));
        }
    })
    .await;
}

#[tokio::test]
async fn invalid_operations_are_rejected_without_changing_the_notebook() {
    with_server(|base| async move {
        let client = reqwest::Client::new();
        let created = create_space(&client, &base).await;
        let space_id = created["doc"]["id"].as_str().unwrap();
        let initial_notes = created["doc"]["notes"].as_array().unwrap().len();

        let wrong_type = client
            .post(format!("{base}/api/spaces/{space_id}/ops"))
            .header("Content-Type", "text/plain")
            .body(serde_json::to_string(&json!({ "ops": [] })).unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_type.status(), 415);

        let bad_op = client
            .post(format!("{base}/api/spaces/{space_id}/ops"))
            .header("Content-Type", "application/json")
            .body(serde_json::to_string(&json!({ "ops": [{ "type": "note.update", "noteId": "not valid", "patch": { "body": "x" } }] })).unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(bad_op.status(), 400);

        let after: Value = client.get(format!("{base}/api/spaces/{space_id}")).send().await.unwrap().json().await.unwrap();
        assert_eq!(after["doc"]["revision"], 0);
        assert_eq!(after["doc"]["notes"].as_array().unwrap().len(), initial_notes);
    })
    .await;
}

#[tokio::test]
async fn unknown_notebook_and_seed_flag() {
    with_server(|base| async move {
        let client = reqwest::Client::new();
        let missing = client.get(format!("{base}/api/spaces/doesnotexist123")).send().await.unwrap();
        assert_eq!(missing.status(), 404);
        let body: Value = missing.json().await.unwrap();
        assert_eq!(body["error"], "That notebook was not found.");

        let blank: Value = client.post(format!("{base}/api/spaces")).json(&json!({ "seed": false })).send().await.unwrap().json().await.unwrap();
        assert_eq!(blank["doc"]["notes"].as_array().unwrap().len(), 0);

        let info: Value = client.get(format!("{base}/api/info")).send().await.unwrap().json().await.unwrap();
        assert!(info["lanUrls"].is_array());
        assert!(info["publicUrl"].is_string());
        assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
        assert!(info["pid"].is_u64());

        // Cross-site form posts (which carry a non-JSON Content-Type) cannot create notebooks.
        let form = client
            .post(format!("{base}/api/spaces"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body("x=1")
            .send()
            .await
            .unwrap();
        assert_eq!(form.status(), 415);
    })
    .await;
}

#[tokio::test]
async fn notes_persist_across_restarts() {
    let data_dir = TempDir::new().unwrap();
    let space_id;
    {
        let handle = start(options(&data_dir)).await;
        let base = handle.url();
        let client = reqwest::Client::new();
        let created = create_space(&client, &base).await;
        space_id = created["doc"]["id"].as_str().unwrap().to_string();
        let note_id = created["doc"]["notes"][0]["id"].as_str().unwrap().to_string();
        let op = json!({ "type": "note.update", "noteId": note_id, "patch": { "body": "persisted" }, "at": "2025-01-01T00:00:00.000Z" });
        let response = client.post(format!("{base}/api/spaces/{space_id}/ops")).json(&json!({ "ops": [op] })).send().await.unwrap();
        assert_eq!(response.status(), 200);
        handle.shutdown().await;
        assert!(data_dir.path().join(format!("{space_id}.json")).is_file());
    }
    // A fresh server reads the same data directory.
    let handle = start(options(&data_dir)).await;
    let base = handle.url();
    let client = reqwest::Client::new();
    let got: Value = client.get(format!("{base}/api/spaces/{space_id}")).send().await.unwrap().json().await.unwrap();
    assert_eq!(got["doc"]["notes"][0]["body"], "persisted");
    assert_eq!(got["doc"]["revision"], 1);
    handle.shutdown().await;
}

#[tokio::test]
async fn inline_marks_persist_across_restarts() {
    let data_dir = TempDir::new().unwrap();
    let space_id;
    let note_id;
    {
        let handle = start(options(&data_dir)).await;
        let base = handle.url();
        let client = reqwest::Client::new();
        let created = create_space(&client, &base).await;
        space_id = created["doc"]["id"].as_str().unwrap().to_string();
        note_id = created["doc"]["notes"][0]["id"].as_str().unwrap().to_string();
        let op = json!({ "type": "note.update", "noteId": note_id, "at": "2025-01-01T00:00:00.000Z", "patch": {
            "blocks": [{ "type": "paragraph", "text": "hello world" }],
            "marks": [[{ "len": 5, "i": true }, { "len": 6, "s": true }]],
        } });
        let response = client.post(format!("{base}/api/spaces/{space_id}/ops")).json(&json!({ "ops": [op] })).send().await.unwrap();
        assert_eq!(response.status(), 200);
        let got: Value = client.get(format!("{base}/api/spaces/{space_id}")).send().await.unwrap().json().await.unwrap();
        let note = got["doc"]["notes"].as_array().unwrap().iter().find(|n| n["id"] == note_id).unwrap();
        assert_eq!(note["marks"][0][0]["len"], 5);
        assert_eq!(note["marks"][0][0]["i"], true);
        assert_eq!(note["marks"][0][1]["s"], true);
        handle.shutdown().await;
    }
    let handle = start(options(&data_dir)).await;
    let base = handle.url();
    let client = reqwest::Client::new();
    let got: Value = client.get(format!("{base}/api/spaces/{space_id}")).send().await.unwrap().json().await.unwrap();
    let note = got["doc"]["notes"].as_array().unwrap().iter().find(|n| n["id"] == note_id).unwrap();
    assert_eq!(note["marks"][0][0]["i"], true);
    assert_eq!(note["marks"][0][1]["s"], true);
    handle.shutdown().await;
}

#[tokio::test]
async fn legacy_project_files_are_migrated_on_load() {
    let data_dir = TempDir::new().unwrap();
    let id = "legacyspace123456789";
    std::fs::write(
        data_dir.path().join(format!("{id}.json")),
        r#"{"id":"legacyspace123456789","revision":2,"createdAt":"2024-01-01T00:00:00.000Z","updatedAt":"2024-01-01T00:00:00.000Z","projects":[{"id":"n_oldnote","title":"Old","summary":"Sum","ideas":[{"text":"idea","pinned":true}]}]}"#,
    )
    .unwrap();
    let handle = start(options(&data_dir)).await;
    let base = handle.url();
    let client = reqwest::Client::new();
    let got: Value = client.get(format!("{base}/api/spaces/{id}")).send().await.unwrap().json().await.unwrap();
    assert_eq!(got["doc"]["notes"][0]["id"], "n_oldnote");
    assert_eq!(got["doc"]["notes"][0]["body"], "Sum\n\n- [Pinned] idea");
    assert!(got["doc"].get("projects").is_none());
    handle.shutdown().await;
}

#[tokio::test]
async fn body_limit_is_enforced() {
    with_server(|base| async move {
        let client = reqwest::Client::new();
        let created = create_space(&client, &base).await;
        let space_id = created["doc"]["id"].as_str().unwrap();
        let huge = "x".repeat(1_000_001);
        let body = format!(r#"{{"ops":[{{"type":"note.delete","noteId":"n_abcdefgh","pad":"{huge}"}}]}}"#);
        let response = client
            .post(format!("{base}/api/spaces/{space_id}/ops"))
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 413);
        let json: Value = response.json().await.unwrap();
        assert_eq!(json["error"], "Request body is too large.");
    })
    .await;
}

#[tokio::test]
async fn stream_limit_and_space_limit_are_enforced() {
    let data_dir = TempDir::new().unwrap();
    let mut opts = options(&data_dir);
    opts.max_spaces = 1;
    opts.max_stream_subscribers = 1;
    let handle = start(opts).await;
    let base = handle.url();
    let client = reqwest::Client::new();

    let created = create_space(&client, &base).await;
    let space_id = created["doc"]["id"].as_str().unwrap().to_string();

    let second = client.post(format!("{base}/api/spaces")).send().await.unwrap();
    assert_eq!(second.status(), 429);
    let body: Value = second.json().await.unwrap();
    assert_eq!(body["error"], "This RustBook server reached its notebook limit.");

    let first_stream = client.get(format!("{base}/api/spaces/{space_id}/events?since=0")).send().await.unwrap();
    assert_eq!(first_stream.status(), 200);
    let second_stream = client.get(format!("{base}/api/spaces/{space_id}/events?since=0")).send().await.unwrap();
    assert_eq!(second_stream.status(), 503);
    drop(first_stream);
    handle.shutdown().await;
}
