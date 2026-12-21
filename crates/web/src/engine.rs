//! The sync engine: optimistic local edits, pending-operation queue, snapshot
//! fetch, live SSE stream and offline retry. A line-by-line port of the old
//! `engine.js`, with callbacks delivered on a microtask so UI code can freely
//! borrow app state while calling into the engine.

use std::cell::RefCell;
use std::rc::Rc;

use rustbook_core::time::now_iso;
use rustbook_core::{apply_ops, Space};
use serde_json::{json, Value};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Event, EventSource, MessageEvent};

use crate::dom;

const CACHE_PREFIX: &str = "rustbook.cache.";
const PENDING_PREFIX: &str = "rustbook.pending.";
const RETRY_MS: i32 = 3500;
const FETCH_TIMEOUT_MS: u32 = 15_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Connecting,
    Online,
    Offline,
}

#[derive(Clone, Copy, Debug)]
pub struct EngineStatus {
    pub connection: Connection,
    pub peers: u32,
    pub pending: usize,
}

pub struct Callbacks {
    pub on_doc: Rc<dyn Fn(Space, &'static str)>,
    pub on_status: Rc<dyn Fn(EngineStatus)>,
    pub on_missing: Rc<dyn Fn()>,
    pub on_notice: Rc<dyn Fn(String)>,
}

struct Listener {
    window: bool,
    event: &'static str,
    closure: Closure<dyn FnMut(Event)>,
}

struct Engine {
    space_id: String,
    cache_key: String,
    pending_key: String,
    doc: Option<Space>,
    revision: u64,
    pending: Vec<Value>,
    connection: Connection,
    peers: u32,
    missing: bool,
    source: Option<EventSource>,
    source_generation: u64,
    source_closures: Vec<Closure<dyn FnMut(MessageEvent)>>,
    source_error: Option<Closure<dyn FnMut(Event)>>,
    syncing: bool,
    sync_queued: bool,
    retry_timer: Option<i32>,
    event_buffer: Vec<(&'static str, Value)>,
    destroyed: bool,
    callbacks: Callbacks,
    listeners: Vec<Listener>,
}

#[derive(Clone)]
pub struct EngineHandle(Rc<RefCell<Engine>>);

/// Deliver a callback on a microtask: the caller's `RefCell` borrows are
/// released before UI code runs.
fn later<F: FnOnce() + 'static>(f: F) {
    spawn_local(async move { f() });
}

fn deliver_doc(callback: Rc<dyn Fn(Space, &'static str)>, doc: Space, reason: &'static str) {
    later(move || callback(doc, reason));
}

impl EngineHandle {
    pub fn new(space_id: String, callbacks: Callbacks) -> Self {
        let engine = Engine {
            cache_key: format!("{CACHE_PREFIX}{space_id}"),
            pending_key: format!("{PENDING_PREFIX}{space_id}"),
            space_id,
            doc: None,
            revision: 0,
            pending: Vec::new(),
            connection: Connection::Connecting,
            peers: 0,
            missing: false,
            source: None,
            source_generation: 0,
            source_closures: Vec::new(),
            source_error: None,
            syncing: false,
            sync_queued: false,
            retry_timer: None,
            event_buffer: Vec::new(),
            destroyed: false,
            callbacks,
            listeners: Vec::new(),
        };
        EngineHandle(Rc::new(RefCell::new(engine)))
    }

    fn status(&self) -> EngineStatus {
        let engine = self.0.borrow();
        EngineStatus { connection: engine.connection, peers: engine.peers, pending: engine.pending.len() }
    }

    fn emit_status(&self) {
        let callback = { self.0.borrow().callbacks.on_status.clone() };
        let status = self.status();
        later(move || callback(status));
    }

    fn set_connection(&self, next: Connection) {
        let changed = {
            let mut engine = self.0.borrow_mut();
            if engine.connection == next {
                false
            } else {
                engine.connection = next;
                if next == Connection::Offline {
                    engine.peers = 0;
                }
                true
            }
        };
        if changed {
            self.emit_status();
        }
    }

    fn set_peers(&self, next: u32) {
        let changed = {
            let mut engine = self.0.borrow_mut();
            if engine.peers == next {
                false
            } else {
                engine.peers = next;
                true
            }
        };
        if changed {
            self.emit_status();
        }
    }

    fn write_cache(&self) {
        let engine = self.0.borrow();
        let Some(doc) = &engine.doc else { return };
        let value = json!({ "doc": doc, "revision": engine.revision, "savedAt": dom::date_now_ms() });
        dom::write_json(&engine.cache_key, Some(&value));
    }

    fn write_pending(&self) {
        let engine = self.0.borrow();
        if engine.pending.is_empty() {
            dom::write_json(&engine.pending_key, None);
        } else {
            dom::write_json(&engine.pending_key, Some(&json!(engine.pending)));
        }
    }

    fn schedule_retry(&self) {
        {
            let engine = self.0.borrow();
            if engine.retry_timer.is_some() || engine.destroyed || engine.missing {
                return;
            }
        }
        let handle = self.clone();
        let timer = dom::set_timeout_once(
            move || {
                {
                    let mut engine = handle.0.borrow_mut();
                    engine.retry_timer = None;
                }
                let should_sync = {
                    let engine = handle.0.borrow();
                    !engine.pending.is_empty() || engine.connection != Connection::Online
                };
                if should_sync {
                    handle.sync_now();
                }
            },
            RETRY_MS,
        );
        self.0.borrow_mut().retry_timer = Some(timer);
    }

    fn fail_missing(&self) {
        { self.0.borrow_mut().missing = true; }
        self.close_events();
        let callback = { self.0.borrow().callbacks.on_missing.clone() };
        later(move || callback());
    }

    fn network_failure(&self) {
        let (destroyed, missing) = {
            let engine = self.0.borrow();
            (engine.destroyed, engine.missing)
        };
        if !destroyed && !missing {
            self.set_connection(Connection::Offline);
            self.schedule_retry();
        }
    }

    fn notice(&self, message: &str) {
        let callback = { self.0.borrow().callbacks.on_notice.clone() };
        let message = message.to_string();
        later(move || callback(message));
    }

    /// Kick off a sync pass unless one is already running (then queue one).
    pub fn sync_now(&self) {
        {
            let mut engine = self.0.borrow_mut();
            if engine.destroyed || engine.missing {
                return;
            }
            if engine.syncing {
                engine.sync_queued = true;
                return;
            }
            engine.syncing = true;
        }
        let handle = self.clone();
        spawn_local(async move {
            handle.sync_steps().await;
            let queued = {
                let mut engine = handle.0.borrow_mut();
                engine.syncing = false;
                std::mem::replace(&mut engine.sync_queued, false)
            };
            if queued {
                let again = handle.clone();
                spawn_local(async move { again.sync_now() });
            }
        });
    }

    async fn sync_steps(&self) {
        loop {
            {
                let engine = self.0.borrow();
                if engine.destroyed || engine.missing {
                    return;
                }
            }
            if !dom::window().navigator().on_line() {
                self.set_connection(Connection::Offline);
                self.schedule_retry();
                return;
            }

            let (batch, space_id) = {
                let engine = self.0.borrow();
                (engine.pending.clone(), engine.space_id.clone())
            };

            if !batch.is_empty() {
                let url = format!("/api/spaces/{}/ops", dom::encode_component(&space_id));
                let body = serde_json::to_string(&json!({ "ops": batch })).unwrap_or_else(|_| "{}".to_string());
                let response = match dom::fetch(&url, "POST", Some("application/json"), Some(body), false, Some(FETCH_TIMEOUT_MS)).await {
                    Ok(response) => response,
                    Err(error) => {
                        if !dom::is_abort_error(&error) {
                            self.network_failure();
                        }
                        return;
                    }
                };
                if response.status == 404 {
                    self.fail_missing();
                    return;
                }
                if !response.ok {
                    if response.status == 400 {
                        {
                            let mut engine = self.0.borrow_mut();
                            engine.pending.retain(|op| !batch.contains(op));
                        }
                        self.write_pending();
                        self.notice("A change could not be saved and was rolled back.");
                    } else {
                        self.network_failure();
                        return;
                    }
                } else {
                    {
                        let mut engine = self.0.borrow_mut();
                        engine.pending.retain(|op| !batch.contains(op));
                    }
                    self.write_pending();
                }
            }

            let url = format!("/api/spaces/{}", dom::encode_component(&space_id));
            let response = match dom::fetch(&url, "GET", None, None, true, Some(FETCH_TIMEOUT_MS)).await {
                Ok(response) => response,
                Err(error) => {
                    if !dom::is_abort_error(&error) {
                        self.network_failure();
                    }
                    return;
                }
            };
            if response.status == 404 {
                self.fail_missing();
                return;
            }
            if !response.ok {
                self.network_failure();
                return;
            }
            let Ok(payload) = serde_json::from_str::<Value>(&response.text) else {
                self.network_failure();
                return;
            };
            let Some(fresh_value) = payload.get("doc").cloned().filter(|doc| !doc.is_null()) else {
                self.network_failure();
                return;
            };
            let Ok(mut fresh) = serde_json::from_value::<Space>(fresh_value) else {
                self.network_failure();
                return;
            };

            let (pending, revision_override, doc_callback) = {
                let mut engine = self.0.borrow_mut();
                if !engine.pending.is_empty() {
                    apply_ops(&mut fresh, &engine.pending);
                }
                engine.doc = Some(fresh.clone());
                engine.revision = fresh.revision;
                (engine.pending.clone(), fresh.revision, engine.callbacks.on_doc.clone())
            };
            let _ = revision_override;
            self.write_cache();
            // New local changes can arrive while the request is in flight.
            deliver_doc(doc_callback, fresh, "snapshot");
            if !pending.is_empty() {
                continue;
            }
            break;
        }

        {
            let engine = self.0.borrow();
            if engine.destroyed || engine.missing {
                return;
            }
        }
        self.set_connection(Connection::Online);
        self.ensure_events();
        self.flush_buffer();
    }

    fn flush_buffer(&self) {
        if self.0.borrow().syncing {
            return;
        }
        let buffered = {
            let mut engine = self.0.borrow_mut();
            std::mem::take(&mut engine.event_buffer)
        };
        for (kind, data) in buffered {
            let revision = data.get("revision").and_then(Value::as_u64).unwrap_or(0);
            let current = self.0.borrow().revision;
            match kind {
                "ops" => {
                    if revision <= current {
                        continue;
                    }
                    if revision == current + 1 {
                        self.process_stream_event("ops", &data);
                    } else {
                        self.sync_now();
                        return;
                    }
                }
                "snapshot" => {
                    if revision > current {
                        self.process_stream_event("snapshot", &data);
                    }
                }
                "ready" => {
                    if let Some(peers) = data.get("peers").filter(|value| !value.is_null()) {
                        self.set_peers(peers.as_u64().unwrap_or(0) as u32);
                    }
                    if revision > current {
                        self.sync_now();
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    fn process_stream_event(&self, kind: &str, data: &Value) {
        if self.0.borrow().destroyed {
            return;
        }
        let revision = data.get("revision").and_then(Value::as_u64).unwrap_or(0);

        match kind {
            "presence" => {
                self.set_peers(data.get("count").and_then(Value::as_u64).unwrap_or(0) as u32);
            }
            "ready" => {
                self.set_connection(Connection::Online);
                if let Some(peers) = data.get("peers").filter(|value| !value.is_null()) {
                    self.set_peers(peers.as_u64().unwrap_or(0) as u32);
                }
                let (current, has_pending) = {
                    let engine = self.0.borrow();
                    (engine.revision, !engine.pending.is_empty())
                };
                if revision > current || has_pending {
                    self.sync_now();
                }
            }
            "snapshot" => {
                let Some(doc_value) = data.get("doc").cloned().filter(|doc| !doc.is_null()) else {
                    return;
                };
                let (current, has_pending) = {
                    let engine = self.0.borrow();
                    (engine.revision, !engine.pending.is_empty())
                };
                if revision <= current && !has_pending {
                    self.set_connection(Connection::Online);
                    return;
                }
                let Ok(mut fresh) = serde_json::from_value::<Space>(doc_value) else {
                    return;
                };
                let (pending, doc_callback) = {
                    let mut engine = self.0.borrow_mut();
                    if !engine.pending.is_empty() {
                        apply_ops(&mut fresh, &engine.pending);
                    }
                    engine.doc = Some(fresh.clone());
                    engine.revision = fresh.revision;
                    (engine.pending.clone(), engine.callbacks.on_doc.clone())
                };
                self.write_cache();
                deliver_doc(doc_callback, fresh, "remote");
                self.set_connection(Connection::Online);
                if !pending.is_empty() {
                    self.sync_now();
                }
            }
            "ops" => {
                self.set_connection(Connection::Online);
                let current = self.0.borrow().revision;
                if revision <= current {
                    return;
                }
                if revision != current + 1 {
                    self.sync_now();
                    return;
                }
                let ops: Vec<Value> = data.get("ops").and_then(Value::as_array).cloned().unwrap_or_default();
                let (doc, callback) = {
                    let mut engine = self.0.borrow_mut();
                    let Some(doc) = engine.doc.as_mut() else { return };
                    apply_ops(doc, &ops);
                    let doc = doc.clone();
                    engine.revision = revision;
                    (doc, engine.callbacks.on_doc.clone())
                };
                self.write_cache();
                deliver_doc(callback, doc, "remote");
            }
            _ => {}
        }
    }

    fn handle_stream_event(&self, kind: &'static str, raw: &str) {
        if self.0.borrow().destroyed {
            return;
        }
        let Ok(data) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        if self.0.borrow().syncing {
            self.0.borrow_mut().event_buffer.push((kind, data));
            return;
        }
        self.process_stream_event(kind, &data);
    }

    fn close_events(&self) {
        let (source, closures, error_closure) = {
            let mut engine = self.0.borrow_mut();
            engine.source_generation = engine.source_generation.wrapping_add(1);
            (engine.source.take(), std::mem::take(&mut engine.source_closures), engine.source_error.take())
        };
        if let Some(source) = source {
            source.close();
        }
        drop(closures);
        drop(error_closure);
    }

    fn ensure_events(&self) {
        {
            let engine = self.0.borrow();
            if let Some(source) = &engine.source {
                if EventSource::ready_state(source) != EventSource::CLOSED {
                    return;
                }
            }
        }
        self.close_events();
        let (space_id, revision, generation) = {
            let mut engine = self.0.borrow_mut();
            engine.source_generation = engine.source_generation.wrapping_add(1);
            (engine.space_id.clone(), engine.revision, engine.source_generation)
        };
        let url = format!("/api/spaces/{}/events?since={}", dom::encode_component(&space_id), revision);
        let Ok(source) = EventSource::new(&url) else {
            return;
        };
        let mut closures: Vec<Closure<dyn FnMut(MessageEvent)>> = Vec::with_capacity(4);
        for kind in ["ready", "snapshot", "ops", "presence"] {
            let handle = self.clone();
            let closure = Closure::wrap(Box::new(move |event: MessageEvent| {
                {
                    let engine = handle.0.borrow();
                    if engine.destroyed || engine.source_generation != generation {
                        return;
                    }
                }
                if let Some(raw) = event.data().as_string() {
                    handle.handle_stream_event(kind, &raw);
                }
            }) as Box<dyn FnMut(MessageEvent)>);
            let _ = source.add_event_listener_with_callback(kind, closure.as_ref().unchecked_ref());
            closures.push(closure);
        }
        let handle = self.clone();
        let error_closure = Closure::wrap(Box::new(move |_event: Event| {
            {
                let engine = handle.0.borrow();
                if engine.destroyed || engine.source_generation != generation {
                    return;
                }
            }
            handle.set_connection(Connection::Offline);
        }) as Box<dyn FnMut(Event)>);
        let _ = source.add_event_listener_with_callback("error", error_closure.as_ref().unchecked_ref());
        source.set_onerror(None);
        let mut engine = self.0.borrow_mut();
        engine.source = Some(source);
        engine.source_closures = closures;
        engine.source_error = Some(error_closure);
    }

    /// Queue local operations: apply them optimistically, persist the pending
    /// queue, then sync.
    pub fn submit(&self, ops: Vec<Value>) {
        if ops.is_empty() {
            return;
        }
        let at = now_iso();
        let stamped: Vec<Value> = ops
            .into_iter()
            .map(|mut op| {
                let needs_time = match op.get("at") {
                    None | Some(Value::Null) => true,
                    Some(Value::String(s)) => s.is_empty(),
                    Some(Value::Bool(b)) => !*b,
                    Some(Value::Number(n)) => n.as_f64() == Some(0.0),
                    _ => false,
                };
                if needs_time {
                    if let Some(object) = op.as_object_mut() {
                        object.insert("at".to_string(), Value::String(at.clone()));
                    }
                }
                op
            })
            .collect();

        let (doc, callback) = {
            let mut engine = self.0.borrow_mut();
            let Some(doc) = engine.doc.as_mut() else { return };
            apply_ops(doc, &stamped);
            let doc = doc.clone();
            engine.pending.extend(stamped);
            (doc, engine.callbacks.on_doc.clone())
        };
        self.write_cache();
        self.write_pending();
        deliver_doc(callback, doc, "optimistic");
        self.emit_status();
        self.sync_now();
    }

    fn handle_online(&self) {
        if self.0.borrow().destroyed {
            return;
        }
        self.set_connection(Connection::Connecting);
        self.sync_now();
    }

    fn handle_offline(&self) {
        if self.0.borrow().destroyed {
            return;
        }
        self.set_connection(Connection::Offline);
    }

    fn handle_visibility(&self) {
        let hidden = dom::document().hidden();
        if !hidden {
            let engine = self.0.borrow();
            if !engine.pending.is_empty() || engine.connection != Connection::Online {
                drop(engine);
                self.sync_now();
            }
        }
    }

    fn add_listener(&self, target_window: bool, event: &'static str, callback: Box<dyn FnMut(Event)>) {
        let closure = Closure::wrap(callback);
        if target_window {
            let _ = dom::window().add_event_listener_with_callback(event, closure.as_ref().unchecked_ref());
        } else {
            let _ = dom::document().add_event_listener_with_callback(event, closure.as_ref().unchecked_ref());
        }
        self.0.borrow_mut().listeners.push(Listener { window: target_window, event, closure });
    }

    pub fn start(&self) {
        let handle = self.clone();
        self.add_listener(true, "online", Box::new(move |_| handle.handle_online()));
        let handle = self.clone();
        self.add_listener(true, "offline", Box::new(move |_| handle.handle_offline()));
        let handle = self.clone();
        self.add_listener(false, "visibilitychange", Box::new(move |_| handle.handle_visibility()));

        let (cache_key, pending_key) = {
            let engine = self.0.borrow();
            (engine.cache_key.clone(), engine.pending_key.clone())
        };
        let cached = dom::read_json(&cache_key);
        let pending: Vec<Value> = dom::read_json(&pending_key).and_then(|value| value.as_array().cloned()).unwrap_or_default();

        let (doc, callback) = {
            let mut engine = self.0.borrow_mut();
            engine.pending = pending;
            let cached_doc = cached.as_ref().and_then(|value| value.get("doc")).cloned().filter(|doc| !doc.is_null());
            let mut loaded: Option<Space> = cached_doc.and_then(|value| serde_json::from_value::<Space>(value).ok());
            if let Some(doc) = loaded.as_mut() {
                let cached_revision = cached.as_ref().and_then(|value| value.get("revision")).and_then(Value::as_u64);
                engine.revision = cached_revision.filter(|rev| *rev != 0).unwrap_or(doc.revision);
                if !engine.pending.is_empty() {
                    apply_ops(doc, &engine.pending);
                }
                let doc = doc.clone();
                engine.doc = Some(doc.clone());
                let callback = engine.callbacks.on_doc.clone();
                (Some(doc), Some(callback))
            } else {
                (None, None)
            }
        };
        self.emit_status();
        if let (Some(doc), Some(callback)) = (doc, callback) {
            deliver_doc(callback, doc, "cache");
        }
        self.sync_now();
    }

    pub fn destroy(&self) {
        let listeners = {
            let mut engine = self.0.borrow_mut();
            engine.destroyed = true;
            if let Some(timer) = engine.retry_timer.take() {
                dom::clear_timeout(timer);
            }
            std::mem::take(&mut engine.listeners)
        };
        self.close_events();
        for listener in listeners {
            if listener.window {
                let _ = dom::window().remove_event_listener_with_callback(listener.event, listener.closure.as_ref().unchecked_ref());
            } else {
                let _ = dom::document().remove_event_listener_with_callback(listener.event, listener.closure.as_ref().unchecked_ref());
            }
        }
    }
}
