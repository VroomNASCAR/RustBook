//! Server-sent events: live operation broadcasts, presence and snapshots.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::{header, StatusCode};
use axum::response::Response;
use futures_util::{Stream, StreamExt};
use rustbook_core::Space;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::{json_response, text_response, AppState};

const HEARTBEAT: Duration = Duration::from_secs(25);
const PUBLIC_URL_TTL: Duration = Duration::from_secs(5);
const RETRY_HINT: &str = "retry: 3000\n\n";

fn frame(event: &str, data: &Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

/// Send an event to every open stream of a space.
pub fn broadcast(state: &Arc<AppState>, space_id: &str, event: &str, data: &Value) {
    let payload = frame(event, data);
    let mut all = match state.subscribers.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let Some(set) = all.get_mut(space_id) else {
        return;
    };
    let mut failed = Vec::new();
    for (id, sender) in set.iter() {
        if sender.send(payload.clone()).is_err() {
            failed.push(*id);
        }
    }
    for id in failed {
        set.remove(&id);
    }
}

/// A live event stream for one subscriber. Dropping it cleans up presence.
pub struct SseStream {
    state: Arc<AppState>,
    space_id: String,
    sub_id: u64,
    rx: mpsc::UnboundedReceiver<String>,
    finished: bool,
}

impl Stream for SseStream {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(payload)) => Poll::Ready(Some(Ok(Bytes::from(payload)))),
            Poll::Ready(None) => {
                self.finished = true;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for SseStream {
    fn drop(&mut self) {
        self.state.stream_count.fetch_sub(1, Ordering::SeqCst);
        let remaining = {
            let mut all = match self.state.subscribers.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            match all.get_mut(&self.space_id) {
                Some(set) => {
                    set.remove(&self.sub_id);
                    if set.is_empty() {
                        all.remove(&self.space_id);
                        None
                    } else {
                        Some(set.len())
                    }
                }
                None => None,
            }
        };
        if let Some(count) = remaining {
            broadcast(&self.state, &self.space_id, "presence", &json!({ "count": count }));
        }
    }
}

/// Open an SSE stream for a space. Sends a `ready` event when the client is
/// already at the current revision, otherwise a full `snapshot`.
pub async fn open_stream(
    state: &Arc<AppState>,
    space_id: &str,
    space: &Space,
    since: Option<&str>,
) -> Response {
    let previous = state.stream_count.fetch_add(1, Ordering::SeqCst);
    if previous >= state.options.max_stream_subscribers {
        state.stream_count.fetch_sub(1, Ordering::SeqCst);
        return json_response(503, &json!({ "error": "Too many open connections. Try again in a moment." }));
    }

    let sub_id = state.next_subscriber.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = mpsc::unbounded_channel::<String>();

    // Register and queue the initial event atomically with respect to broadcasts.
    let count = {
        let mut all = match state.subscribers.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let set = all.entry(space_id.to_string()).or_default();
        set.insert(sub_id, tx.clone());
        let count = set.len();
        let since = since.and_then(|raw| raw.parse::<f64>().ok()).filter(|n| n.is_finite());
        let initial = match since {
            Some(n) if n == space.revision as f64 => frame("ready", &json!({ "revision": space.revision, "peers": count })),
            _ => frame("snapshot", &json!({ "revision": space.revision, "doc": space })),
        };
        let _ = tx.send(initial);
        count
    };
    broadcast(state, space_id, "presence", &json!({ "count": count }));

    // Heartbeat comments keep proxies from closing idle connections.
    let heartbeat_tx = tx.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
        loop {
            ticker.tick().await;
            if heartbeat_tx.send(": ping\n\n".to_string()).is_err() {
                break;
            }
        }
    });

    let stream = SseStream { state: state.clone(), space_id: space_id.to_string(), sub_id, rx, finished: false };
    let body = Body::from_stream(
        futures_util::stream::once(async { Ok::<Bytes, Infallible>(Bytes::from_static(RETRY_HINT.as_bytes())) }).chain(stream),
    );

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .header(header::CONNECTION, "keep-alive")
        .header("X-Accel-Buffering", "no")
        .body(body)
        .unwrap_or_else(|_| text_response(500, "Something went wrong."))
}

/// Ask the local tunnel agent (ngrok by default) for the public https URL.
/// Cached for a few seconds so pages never block on a slow lookup.
pub async fn public_url(state: &Arc<AppState>) -> String {
    let now = Instant::now();
    {
        let mut cache = match state.public_url_cache.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if now.duration_since(cache.1) < PUBLIC_URL_TTL {
            return cache.0.clone();
        }
        cache.1 = now;
    }
    let Ok(response) = state.http.get(&state.options.tunnel_api).send().await else {
        return String::new();
    };
    if !response.status().is_success() {
        return String::new();
    }
    let Ok(data) = response.json::<Value>().await else {
        return String::new();
    };
    let tunnels = data.get("tunnels").and_then(Value::as_array).cloned().unwrap_or_default();
    let urls: Vec<&str> = tunnels.iter().filter_map(|tunnel| tunnel.get("public_url").and_then(Value::as_str)).collect();
    let value = urls.iter().find(|url| url.starts_with("https://")).copied().or_else(|| urls.first().copied()).unwrap_or("").to_string();
    if let Ok(mut cache) = state.public_url_cache.lock() {
        cache.0 = value.clone();
    }
    value
}
