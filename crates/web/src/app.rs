//! The RustBook browser app: state, rendering (HTML templates over the same
//! DOM structure and CSS classes) and event handling. A port of `app.js`.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

use rustbook_core::ops::LIMITS;
use rustbook_core::seed::new_note_id;
use rustbook_core::time::now_iso;
use rustbook_core::{apply_ops, Note, Space};
use serde_json::{json, Value};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{Event, HtmlInputElement, HtmlTextAreaElement, KeyboardEvent};

use crate::dom;
use crate::dom::esc;
use crate::engine::{Callbacks, Connection, EngineHandle, EngineStatus};
use crate::icons::icon;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modal {
    Share,
    Delete,
}

struct Toast {
    message: String,
    kind: &'static str,
}

#[derive(Default)]
struct Editor {
    note_id: Option<String>,
    title: String,
    body: String,
    dirty: bool,
}

struct AppState {
    space_id: Option<String>,
    doc: Option<Space>,
    connection: Connection,
    peers: u32,
    pending: usize,
    missing: bool,
    boot_error: Option<&'static str>,
    selected_note_id: Option<String>,
    nav_open: bool,
    modal: Option<Modal>,
    toast: Option<Toast>,
    lan_urls: Vec<String>,
    public_url: String,
    install_prompt: Option<JsValue>,
    confirm_new_space: bool,
    editor: Editor,
    save_timer: Option<i32>,
    toast_timer: Option<i32>,
    engine: Option<EngineHandle>,
}

impl AppState {
    fn new() -> Self {
        AppState {
            space_id: None,
            doc: None,
            connection: Connection::Connecting,
            peers: 0,
            pending: 0,
            missing: false,
            boot_error: None,
            selected_note_id: None,
            nav_open: false,
            modal: None,
            toast: None,
            lan_urls: Vec::new(),
            public_url: String::new(),
            install_prompt: None,
            confirm_new_space: false,
            editor: Editor::default(),
            save_timer: None,
            toast_timer: None,
            engine: None,
        }
    }

    // ---- derived state ----------------------------------------------------

    fn sorted_notes(&self) -> Vec<Note> {
        let mut notes = self.doc.as_ref().map(|doc| doc.notes.clone()).unwrap_or_default();
        notes.sort_by(|a, b| {
            let by_update = dom::sort_time(&b.updated_at) - dom::sort_time(&a.updated_at);
            if by_update.is_finite() && by_update != 0.0 {
                return if by_update < 0.0 { Ordering::Less } else { Ordering::Greater };
            }
            let by_created = dom::sort_time(&b.created_at) - dom::sort_time(&a.created_at);
            if by_created.is_finite() && by_created != 0.0 {
                return if by_created < 0.0 { Ordering::Less } else { Ordering::Greater };
            }
            Ordering::Equal
        });
        notes
    }

    fn selected_note(&self) -> Option<Note> {
        let id = self.selected_note_id.as_ref()?;
        self.doc.as_ref()?.notes.iter().find(|note| &note.id == id).cloned()
    }

    fn save_status(&self) -> SaveStatus {
        if self.editor.dirty {
            return if self.connection == Connection::Offline { SaveStatus::Offline } else { SaveStatus::Saving };
        }
        if self.connection == Connection::Offline {
            return SaveStatus::Offline;
        }
        SaveStatus::Saved
    }

    // ---- toasts -----------------------------------------------------------

    fn show_toast(&mut self, message: &str, kind: &'static str) {
        if let Some(timer) = self.toast_timer.take() {
            dom::clear_timeout(timer);
        }
        self.toast = Some(Toast { message: message.to_string(), kind });
        self.render_toast();
        let timer = dom::set_timeout_once(
            || {
                with_app(|app| {
                    app.toast = None;
                    app.toast_timer = None;
                    app.render_toast();
                });
            },
            2600,
        );
        self.toast_timer = Some(timer);
    }

    fn render_toast(&self) {
        let Some(root) = dom::by_id("toast-root") else { return };
        let html = match &self.toast {
            Some(toast) => {
                let icon_name = if toast.kind == "error" { "circleAlert" } else { "circleCheck" };
                format!(
                    r#"<div class="toast toast-{kind}">{icon}<span>{message}</span></div>"#,
                    kind = toast.kind,
                    icon = icon(icon_name, 17, ""),
                    message = esc(&toast.message),
                )
            }
            None => String::new(),
        };
        dom::set_html(&root, &html);
    }

    // ---- chrome updates ---------------------------------------------------

    fn update_sync_badges(&self) {
        let html = sync_inner(self.connection);
        for card in dom::query_all("[data-sync-card]") {
            dom::set_html(&card, &html);
        }
        update_save_state(self.save_status());
    }

    fn update_editor_chrome(&self) {
        let note = self.selected_note();
        if let Some(crumb) = dom::query("[data-current-title]") {
            let title = note.as_ref().map(note_title).unwrap_or_else(|| "No note".to_string());
            crumb.set_text_content(Some(&title));
        }
        if let Some(meta) = dom::query("[data-note-meta]") {
            let text = match &note {
                Some(n) => {
                    let words = word_count(&self.editor.body);
                    let count = if words == 0 { "Empty note".to_string() } else { plural(words, "word") };
                    format!("{count} · Edited {}", time_ago(&n.updated_at))
                }
                None => String::new(),
            };
            meta.set_text_content(Some(&text));
        }
        for selector in ["[data-action=\"copy-note\"]", "[data-action=\"delete-note\"]"] {
            if let Some(button) = dom::query(selector) {
                if note.is_none() {
                    let _ = button.set_attribute("disabled", "");
                } else {
                    let _ = button.remove_attribute("disabled");
                }
            }
        }
        update_save_state(self.save_status());
    }

    // ---- templates --------------------------------------------------------

    fn note_list_html(&self) -> String {
        let notes = self.sorted_notes();
        if notes.is_empty() {
            return r#"<div class="rail-empty"><p>No notes yet.</p><button class="text-btn" data-action="new-note">Create one</button></div>"#.to_string();
        }
        notes
            .iter()
            .map(|note| {
                let active = self.selected_note_id.as_ref() == Some(&note.id);
                format!(
                    r#"<button class="note-item {}" data-action="select-note" data-id="{}" aria-current="{}">
    <span class="note-item-top">
      <span class="note-item-title">{}</span>
      <span class="note-item-time">{}</span>
    </span>
    <span class="note-item-preview">{}</span>
  </button>"#,
                    if active { "is-active" } else { "" },
                    esc(&note.id),
                    if active { "true" } else { "false" },
                    esc(&note_title(note)),
                    esc(&time_ago(&note.updated_at)),
                    esc(&preview_text(note)),
                )
            })
            .collect()
    }

    fn rail_html(&self) -> String {
        let count = self.doc.as_ref().map(|doc| doc.notes.len()).unwrap_or(0);
        let list = self.note_list_html();
        let sync = sync_inner(self.connection);
        format!(
            r#"
    <div class="rail-head">
      <div class="brand-row">
        <img class="brand-logo" src="/assets/rustbook-logo.png" alt="RustBook">
        <button class="icon-btn rail-close" data-action="close-rail" aria-label="Close notes">{icon_x}</button>
      </div>
      <button class="new-note-btn" data-action="new-note">{icon_plus}<span>New note</span></button>
    </div>
    <div class="rail-section"><span>Notes</span><span class="rail-count" data-note-count>{count}</span></div>
    <div id="note-list" class="note-list">{list}</div>
    <div class="rail-foot">
      <button class="sync-pill" data-action="open-sync" data-sync-card>{sync}</button>
    </div>"#,
            icon_x = icon("x", 18, ""),
            icon_plus = icon("plus", 17, ""),
        )
    }

    fn editor_html(&self) -> String {
        let Some(note) = self.selected_note() else {
            return format!(
                r#"<header class="editor-bar">
      <div class="editor-bar-left">
        <button class="icon-btn mobile-menu" data-action="open-rail" aria-label="Open notes">{icon_menu}</button>
        <img class="mobile-logo" src="/assets/rustbook-mark.png" alt="RustBook">
      </div>
      <div class="editor-bar-right"><span class="save-state save-saved" data-save-state>Saved</span></div>
    </header>
    <div class="editor-empty">
      <button class="btn btn-ghost" data-action="new-note">{icon_plus} New note</button>
    </div>"#,
                icon_menu = icon("menu", 21, ""),
                icon_plus = icon("plus", 16, ""),
            );
        };
        let status = self.save_status();
        format!(
            r#"<header class="editor-bar">
    <div class="editor-bar-left">
      <button class="icon-btn mobile-menu" data-action="open-rail" aria-label="Open notes">{icon_menu}</button>
      <img class="mobile-logo" src="/assets/rustbook-mark.png" alt="RustBook">
      <span class="editor-crumb editor-crumb-hide">RustBook</span>
      <span class="crumb-sep editor-crumb-hide">/</span>
      <span class="editor-current" data-current-title>{title}</span>
    </div>
    <div class="editor-bar-right">
      <span class="save-state save-{status_key}" data-save-state>{status_label}</span>
      <button class="bar-btn" data-action="copy-note">{icon_copy}<span class="bar-btn-label">Copy</span></button>
      <button class="icon-btn" data-action="open-sync" aria-label="Share and sync" title="Share &amp; sync">{icon_link}</button>
      <button class="icon-btn danger" data-action="delete-note" aria-label="Delete note" title="Delete note">{icon_trash}</button>
    </div>
  </header>
  <div class="editor-wrap">
    <input class="note-title-input" data-input="title" data-focus-key="title" type="text" value="{title_value}" placeholder="Untitled note" maxlength="{title_limit}" aria-label="Note title" autocomplete="off" spellcheck="false">
    <textarea class="note-body-input" data-input="body" data-focus-key="body" placeholder="Start writing…" maxlength="{note_limit}" aria-label="Note">{body_value}</textarea>
  </div>
  <footer class="editor-foot">
    <span data-note-meta>{meta}</span>
    <span class="foot-note">{icon_cloud} Autosaves</span>
  </footer>"#,
            icon_menu = icon("menu", 21, ""),
            icon_copy = icon("copy", 15, ""),
            icon_link = icon("link", 19, ""),
            icon_trash = icon("trash", 18, ""),
            icon_cloud = icon("cloud", 14, ""),
            title = esc(&note_title(&note)),
            status_key = status.key(),
            status_label = status.label(),
            title_value = esc(&self.editor.title),
            title_limit = LIMITS.title,
            note_limit = LIMITS.note,
            body_value = esc(&self.editor.body),
            meta = format!(
                "{} · Edited {}",
                if word_count(&self.editor.body) == 0 { "Empty note".to_string() } else { plural(word_count(&self.editor.body), "word") },
                esc(&time_ago(&note.updated_at))
            ),
        )
    }

    fn get_share_url(&self) -> String {
        format!("{}/?space={}", dom::window().location().origin().unwrap_or_default(), dom::encode_component(self.space_id.as_deref().unwrap_or("")))
    }

    fn primary_share_url(&self) -> String {
        let suffix = format!("/?space={}", dom::encode_component(self.space_id.as_deref().unwrap_or("")));
        if !self.public_url.is_empty() {
            return format!("{}{}", self.public_url, suffix);
        }
        if is_local_origin() {
            if let Some(lan) = self.lan_urls.first() {
                return format!("{}{}", lan, suffix);
            }
        }
        self.get_share_url()
    }

    fn share_modal_html(&self) -> String {
        let url = self.primary_share_url();
        let local_only = is_local_origin();
        let qr = render_qr(&url);
        let local_note = if local_only && self.public_url.is_empty() {
            " This link works on the same Wi‑Fi; run <code>cargo run --release -p rustbook-share</code> on the host computer to use it anywhere."
        } else {
            ""
        };
        let install = if self.install_prompt.is_some() {
            format!(
                r#"<div class="modal-actions"><button class="btn btn-ghost" data-action="install-app">{} Install app</button></div>"#,
                icon("download", 16, "")
            )
        } else {
            String::new()
        };
        format!(
            r#"<div class="modal-overlay" data-action="backdrop-close">
    <div class="modal" role="dialog" aria-modal="true" aria-labelledby="share-title">
      <div class="modal-head">
        <div>
          <p class="modal-eyebrow">SYNC &amp; SHARE</p>
          <h2 id="share-title">Use on your devices</h2>
        </div>
        <button class="icon-btn" data-action="close-modal" aria-label="Close">{icon_x}</button>
      </div>
      <p class="modal-lede">Open this link on your iPhone, Mac, or Windows PC. Everything stays in sync.</p>
      <div class="share-main">
        <div class="share-qr">{qr}</div>
        <div class="share-link">
          <label class="field-label" for="share-url">Private link</label>
          <input id="share-url" class="share-input" readonly value="{url_value}">
          <button class="btn btn-ink share-copy" data-action="copy-link">{icon_copy} Copy link</button>
          <p class="share-note">Anyone with this link can view and edit. Keep it private.{local_note}</p>
        </div>
      </div>
      <p class="share-tip">{icon_phone} Tip: add it to your Home Screen on iPhone, or install it from your browser menu on desktop.</p>
      {install}
    </div>
  </div>"#,
            icon_x = icon("x", 18, ""),
            icon_copy = icon("copy", 16, ""),
            icon_phone = icon("smartphone", 15, ""),
            url_value = esc(&url),
        )
    }

    fn delete_modal_html(&self) -> String {
        let Some(note) = self.selected_note() else {
            return String::new();
        };
        format!(
            r#"<div class="modal-overlay" data-action="backdrop-close">
    <div class="modal modal-sm" role="dialog" aria-modal="true" aria-labelledby="delete-title">
      <div class="modal-head">
        <div>
          <p class="modal-eyebrow modal-eyebrow-danger">DELETE NOTE</p>
          <h2 id="delete-title">Delete “{title}”?</h2>
        </div>
        <button class="icon-btn" data-action="close-modal" aria-label="Close">{icon_x}</button>
      </div>
      <p class="modal-body-text">This removes the note from every device. It can’t be undone.</p>
      <div class="modal-actions">
        <button class="btn btn-ghost" data-action="close-modal">Keep it</button>
        <button class="btn btn-danger" data-action="confirm-delete">{icon_trash} Delete note</button>
      </div>
    </div>
  </div>"#,
            title = esc(&note_title(&note)),
            icon_x = icon("x", 18, ""),
            icon_trash = icon("trash", 16, ""),
        )
    }

    fn modal_html(&self) -> String {
        match self.modal {
            Some(Modal::Share) => self.share_modal_html(),
            Some(Modal::Delete) => self.delete_modal_html(),
            None => String::new(),
        }
    }

    fn render_modal(&self) {
        if let Some(root) = dom::by_id("modal-root") {
            dom::set_html(&root, &self.modal_html());
        }
        dom::body_class_toggle("modal-open", self.modal.is_some());
    }

    fn render(&mut self) {
        let Some(app_el) = dom::by_id("app") else { return };

        if self.boot_error.is_some() {
            let html = screen_html(
                "cloudOff",
                "Can’t reach your notebook",
                "Start the local server with <code>cargo run --release -p rustbook-server</code>, then try again.",
                "retry-boot",
                "Try again",
            );
            dom::set_html(&app_el, &html);
            return;
        }
        if self.confirm_new_space {
            dom::set_html(
                &app_el,
                &format!(
                    r#"<div class="screen">
      <div class="screen-card">
        <div class="screen-icon">{icon_file}</div>
        <h1>Start a new notebook?</h1>
        <p>This one has its own link and its own notes. It will not appear in your other notebook, and your current notes stay where they are.</p>
        <div class="screen-actions">
          <button class="btn btn-ink" data-action="confirm-new-space">Create it</button>
          <button class="btn btn-ghost" data-action="cancel-new-space">Cancel</button>
        </div>
      </div>
    </div>"#,
                    icon_file = icon("fileText", 28, "")
                ),
            );
            return;
        }
        if self.missing {
            let html = screen_html(
                "link",
                "That notebook link doesn’t exist",
                "It may have been removed, or the link is incomplete.",
                "create-fresh",
                "Start a fresh notebook",
            );
            dom::set_html(&app_el, &html);
            return;
        }
        if self.doc.is_none() {
            let note = if self.connection == Connection::Offline {
                "Offline. Your saved notes will appear when you reconnect."
            } else {
                "Opening your notes…"
            };
            dom::set_html(
                &app_el,
                &format!(
                    r#"<div class="boot-screen">
      <div class="boot-mark"><img src="/assets/rustbook-mark.png" width="62" height="62" alt=""></div>
      <p class="boot-word">RustBook</p>
      <p class="boot-note">{note}</p>
    </div>"#
                ),
            );
            return;
        }

        if dom::by_id("rail").is_none() {
            dom::set_html(
                &app_el,
                r#"<aside id="rail" class="rail" aria-label="Notes"></aside>
      <div id="rail-scrim" class="rail-scrim" data-action="close-rail" aria-hidden="true"></div>
      <section id="editor" class="editor" aria-label="Note editor"></section>"#,
            );
        }
        let rail = self.rail_html();
        if let Some(element) = dom::by_id("rail") {
            dom::set_html(&element, &rail);
        }
        let editor = self.editor_html();
        if let Some(element) = dom::by_id("editor") {
            dom::set_html(&element, &editor);
        }
        dom::body_class_toggle("rail-open", self.nav_open);
        dom::body_class_toggle("modal-open", self.modal.is_some());
        self.render_modal();
        self.render_toast();
    }

    fn render_note_list(&self) {
        if let Some(list) = dom::by_id("note-list") {
            dom::set_html(&list, &self.note_list_html());
        }
        if let Some(count) = dom::query("[data-note-count]") {
            let total = self.doc.as_ref().map(|doc| doc.notes.len()).unwrap_or(0);
            count.set_text_content(Some(&total.to_string()));
        }
    }

    // ---- editor / selection ----------------------------------------------

    fn load_editor(&mut self, note: Option<&Note>) {
        self.editor.note_id = note.map(|note| note.id.clone());
        self.editor.title = note.map(|note| note.title.clone()).unwrap_or_default();
        self.editor.body = note.map(|note| note.body.clone()).unwrap_or_default();
        self.editor.dirty = false;
    }

    fn ensure_selected_note(&mut self) -> bool {
        let notes = self.sorted_notes();
        if notes.is_empty() {
            self.selected_note_id = None;
            if self.editor.note_id.is_some() {
                self.load_editor(None);
            }
            return false;
        }
        let saved = self
            .space_id
            .as_ref()
            .and_then(|id| dom::storage_get(&format!("rustbook.selected.{id}")));
        let mut chosen = self.selected_note_id.as_ref().and_then(|id| notes.iter().find(|note| &note.id == id)).cloned();
        if chosen.is_none() {
            chosen = saved.as_ref().and_then(|id| notes.iter().find(|note| &note.id == id)).cloned().or_else(|| notes.first().cloned());
        }
        let Some(note) = chosen else { return false };
        self.selected_note_id = Some(note.id.clone());
        if self.editor.note_id.as_deref() != Some(note.id.as_str()) {
            self.load_editor(Some(&note));
            return true;
        }
        false
    }

    fn handle_doc_change(&mut self, doc: Space, reason: &'static str) {
        self.doc = Some(doc);
        let selection_changed = self.ensure_selected_note();

        if dom::by_id("rail").is_none() {
            self.render();
            return;
        }

        self.render_note_list();
        if selection_changed {
            self.render();
            return;
        }

        let Some(note) = self.selected_note() else {
            self.render();
            return;
        };

        if reason == "optimistic" {
            self.update_editor_chrome();
            return;
        }

        if !self.editor.dirty && reason != "cache" {
            self.editor.title = note.title.clone();
            self.editor.body = note.body.clone();
            if let Some(title_el) = dom::query("[data-input=\"title\"]") {
                if !dom::is_active(&title_el) {
                    if let Some(input) = title_el.dyn_ref::<HtmlInputElement>() {
                        input.set_value(&self.editor.title);
                    }
                }
            }
            if let Some(body_el) = dom::query("[data-input=\"body\"]") {
                if !dom::is_active(&body_el) {
                    if let Some(textarea) = body_el.dyn_ref::<HtmlTextAreaElement>() {
                        textarea.set_value(&self.editor.body);
                    }
                }
            }
        } else if reason == "cache" && self.editor.note_id.as_deref() == Some(note.id.as_str()) && !self.editor.dirty {
            self.editor.title = note.title.clone();
            self.editor.body = note.body.clone();
        }

        self.update_editor_chrome();
        self.update_sync_badges();
    }

    // ---- actions ----------------------------------------------------------

    fn select_note(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        if self.selected_note_id.as_deref() == Some(id) {
            self.nav_open = false;
            self.render();
            return;
        }
        self.save_now();
        let Some(note) = self.doc.as_ref().and_then(|doc| doc.notes.iter().find(|note| note.id == id)).cloned() else {
            return;
        };
        self.selected_note_id = Some(id.to_string());
        self.nav_open = false;
        self.load_editor(Some(&note));
        if let Some(space_id) = &self.space_id {
            dom::storage_set(&format!("rustbook.selected.{space_id}"), id);
        }
        self.render();
    }

    fn new_note(&mut self) {
        self.save_now();
        if self.doc.is_none() {
            return;
        }
        let at = now_iso();
        let id = new_note_id();
        let note = Note { id: id.clone(), title: String::new(), body: String::new(), created_at: at.clone(), updated_at: at.clone() };
        self.selected_note_id = Some(id.clone());
        self.nav_open = false;
        self.load_editor(Some(&note));
        if let Some(space_id) = &self.space_id {
            dom::storage_set(&format!("rustbook.selected.{space_id}"), &id);
        }
        let op = json!({ "type": "note.create", "note": { "id": id, "title": "", "body": "", "createdAt": at }, "at": at });
        // Mirror the optimistic edit locally so the editor appears right away;
        // the engine's optimistic callback carries the identical document.
        if let Some(doc) = self.doc.as_mut() {
            apply_ops(doc, std::slice::from_ref(&op));
        }
        if let Some(engine) = &self.engine {
            engine.submit(vec![op]);
        }
        self.render();
        spawn_local(async {
            // Wait one frame before focusing the new note's title.
            let promise = js_sys::Promise::new(&mut |resolve, _reject| {
                let callback = Closure::once_into_js(move || {
                    let _ = resolve.call0(&JsValue::UNDEFINED);
                });
                let _ = dom::window().request_animation_frame(callback.unchecked_ref::<js_sys::Function>());
            });
            let _ = JsFuture::from(promise).await;
            dom::focus_selector("[data-input=\"title\"]");
        });
    }

    fn schedule_save(&mut self) {
        if let Some(timer) = self.save_timer.take() {
            dom::clear_timeout(timer);
        }
        let timer = dom::set_timeout_once(
            || {
                with_app(|app| {
                    app.save_timer = None;
                    app.save_now();
                });
            },
            650,
        );
        self.save_timer = Some(timer);
    }

    fn save_now(&mut self) {
        if let Some(timer) = self.save_timer.take() {
            dom::clear_timeout(timer);
        }
        if self.editor.note_id.is_none() || !self.editor.dirty {
            update_save_state(self.save_status());
            return;
        }
        let Some(note) = self.editor.note_id.as_ref().and_then(|id| self.doc.as_ref().and_then(|doc| doc.notes.iter().find(|note| &note.id == id))).cloned() else {
            return;
        };

        let title: String = self.editor.title.chars().take(LIMITS.title).collect();
        let body: String = self.editor.body.chars().take(LIMITS.note).collect();
        let mut patch = serde_json::Map::new();
        if title != note.title {
            patch.insert("title".into(), Value::String(title));
        }
        if body != note.body {
            patch.insert("body".into(), Value::String(body));
        }
        self.editor.dirty = false;

        if !patch.is_empty() {
            if let (Some(engine), Some(note_id)) = (&self.engine, &self.editor.note_id) {
                let op = json!({ "type": "note.update", "noteId": note_id, "patch": Value::Object(patch), "at": now_iso() });
                engine.submit(vec![op]);
            }
        }
        update_save_state(self.save_status());
    }

    fn delete_note(&mut self) {
        let Some(note) = self.selected_note() else {
            return;
        };
        let remaining: Vec<Note> = self.sorted_notes().into_iter().filter(|n| n.id != note.id).collect();
        let next = remaining.first().cloned();
        self.selected_note_id = next.as_ref().map(|n| n.id.clone());
        self.load_editor(next.as_ref());
        if let Some(space_id) = &self.space_id {
            match &next {
                Some(next) => dom::storage_set(&format!("rustbook.selected.{space_id}"), &next.id),
                None => dom::storage_remove(&format!("rustbook.selected.{space_id}")),
            }
        }
        let op = json!({ "type": "note.delete", "noteId": note.id, "at": now_iso() });
        if let Some(doc) = self.doc.as_mut() {
            apply_ops(doc, std::slice::from_ref(&op));
        }
        if let Some(engine) = &self.engine {
            engine.submit(vec![op]);
        }
        self.modal = None;
        self.render();
        self.show_toast("Note deleted.", "info");
    }

    // ---- boot -------------------------------------------------------------

    fn start_engine(&mut self) {
        let Some(space_id) = self.space_id.clone() else { return };
        let callbacks = Callbacks {
            on_doc: Rc::new(|doc: Space, reason: &'static str| {
                with_app(|app| app.handle_doc_change(doc, reason));
            }),
            on_status: Rc::new(|status: EngineStatus| {
                with_app(|app| {
                    app.connection = status.connection;
                    app.peers = status.peers;
                    app.pending = status.pending;
                    app.update_sync_badges();
                });
            }),
            on_missing: Rc::new(|| {
                with_app(|app| {
                    app.missing = true;
                    if let Some(engine) = app.engine.take() {
                        engine.destroy();
                    }
                    app.render();
                });
            }),
            on_notice: Rc::new(|message: String| {
                with_app(|app| app.show_toast(&message, "error"));
            }),
        };
        let handle = EngineHandle::new(space_id, callbacks);
        self.engine = Some(handle.clone());
        // `start` may deliver callbacks, so it must run outside the app borrow.
        let start = move || handle.start();
        pending_start(start);
    }
}

type StartFn = Box<dyn FnOnce()>;

thread_local! {
    static APP: RefCell<AppState> = RefCell::new(AppState::new());
    static PENDING_STARTS: RefCell<Vec<StartFn>> = const { RefCell::new(Vec::new()) };
}

fn pending_start(f: impl FnOnce() + 'static) {
    PENDING_STARTS.with(|starts| starts.borrow_mut().push(Box::new(f)));
}

fn run_pending_starts() {
    let starts: Vec<StartFn> = PENDING_STARTS.with(|starts| std::mem::take(&mut *starts.borrow_mut()));
    for start in starts {
        start();
    }
}

fn with_app<R>(f: impl FnOnce(&mut AppState) -> R) -> R {
    APP.with(|cell| f(&mut cell.borrow_mut()))
}

// ---- free rendering helpers ----------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveStatus {
    Saving,
    Offline,
    Saved,
}

impl SaveStatus {
    fn key(self) -> &'static str {
        match self {
            SaveStatus::Saving => "saving",
            SaveStatus::Offline => "offline",
            SaveStatus::Saved => "saved",
        }
    }

    fn label(self) -> &'static str {
        match self {
            SaveStatus::Saving => "Saving…",
            SaveStatus::Offline => "Offline",
            SaveStatus::Saved => "Saved",
        }
    }
}

fn update_save_state(status: SaveStatus) {
    let Some(el) = dom::query("[data-save-state]") else { return };
    let _ = el.set_attribute("class", &format!("save-state save-{}", status.key()));
    el.set_text_content(Some(status.label()));
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn time_ago(iso: &str) -> String {
    dom::time_ago(iso)
}

fn note_title(note: &Note) -> String {
    let title = note.title.trim();
    if title.is_empty() { "Untitled note".to_string() } else { title.to_string() }
}

fn preview_text(note: &Note) -> String {
    let text = note.body.split_whitespace().collect::<Vec<_>>().join(" ");
    let sliced: String = text.chars().take(110).collect();
    if sliced.is_empty() { "Empty note".to_string() } else { sliced }
}

fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

fn sync_inner(connection: Connection) -> String {
    let (dot, title, sub) = match connection {
        Connection::Online => ("online", "Synced", "Share with your devices"),
        Connection::Connecting => ("connecting", "Syncing…", "Catching up"),
        Connection::Offline => ("offline", "Offline", "Saved on this device"),
    };
    format!(
        r#"<span class="sync-text"><strong class="status-{dot}">{title}</strong><small>{sub}</small></span>
    <span class="sync-chevron">{chevron}</span>"#,
        chevron = icon("chevronRight", 15, ""),
    )
}

fn screen_html(icon_name: &str, title: &str, text: &str, action: &str, label: &str) -> String {
    format!(
        r#"<div class="screen">
    <div class="screen-card">
      <div class="screen-icon">{icon}</div>
      <h1>{title}</h1>
      <p>{text}</p>
      <button class="btn btn-ink" data-action="{action}">{label}</button>
    </div>
  </div>"#,
        icon = icon(icon_name, 28, ""),
    )
}

fn is_local_origin() -> bool {
    matches!(dom::window().location().hostname().unwrap_or_default().as_str(), "localhost" | "127.0.0.1" | "[::1]")
}

fn render_qr(text: &str) -> String {
    use qrcode::render::svg;
    use qrcode::{EcLevel, QrCode};

    let fallback = format!(r#"<div class="qr-fallback">{}</div>"#, icon("link", 28, ""));
    match QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M) {
        Ok(code) => code.render::<svg::Color>().quiet_zone(true).module_dimensions(4, 4).build(),
        Err(_) => fallback,
    }
}

// ---- clipboard ------------------------------------------------------------

async fn copy_text(text: &str) -> bool {
    let window = dom::window();
    if window.is_secure_context() {
        let clipboard = window.navigator().clipboard();
        let promise = clipboard.write_text(text);
        if JsFuture::from(promise).await.is_ok() {
            return true;
        }
    }
    let fallback = || -> Result<bool, JsValue> {
        let document = dom::document();
        let element = document.create_element("textarea")?;
        let area: HtmlTextAreaElement = element.dyn_into()?;
        area.set_value(text);
        let _ = area.set_attribute("readonly", "");
        let _ = area.set_attribute("style", "position:fixed;top:-9999px");
        document.body().ok_or(JsValue::NULL)?.append_child(area.as_ref())?;
        area.select();
        let html_document: web_sys::HtmlDocument = document.dyn_into()?;
        let ok = html_document.exec_command("copy").unwrap_or(false);
        area.remove();
        Ok(ok)
    };
    fallback().unwrap_or(false)
}

fn flash_button(el: &web_sys::Element, label: &str) {
    let original = el.inner_html();
    let html = format!("{}<span>{}</span>", icon("check", 15, ""), esc(label));
    dom::set_html(el, &html);
    let _ = el.class_list().add_1("is-copied");
    let el_clone = el.clone();
    dom::set_timeout_once(
        move || {
            if !el_clone.is_connected() {
                return;
            }
            dom::set_html(&el_clone, &original);
            let _ = el_clone.class_list().remove_1("is-copied");
        },
        1400,
    );
}

// ---- async actions --------------------------------------------------------

fn copy_note_action(el: web_sys::Element) {
    let text = with_app(|app| {
        app.save_now();
        if app.selected_note().is_none() {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        let title = app.editor.title.trim().to_string();
        if !title.is_empty() {
            parts.push(title);
        }
        if !app.editor.body.is_empty() {
            parts.push(app.editor.body.clone());
        }
        Some(parts.join("\n\n"))
    });
    let Some(text) = text else { return };
    spawn_local(async move {
        let ok = copy_text(&text).await;
        with_app(|app| {
            if ok {
                flash_button(&el, "Copied");
                app.show_toast("Note copied.", "info");
            } else {
                app.show_toast("Could not copy. Select the text and copy it manually.", "error");
            }
        });
    });
}

fn copy_link_action(el: web_sys::Element) {
    let fallback_url = with_app(|app| app.get_share_url());
    let input_value = dom::by_id("share-url")
        .and_then(|input| input.dyn_ref::<HtmlInputElement>().map(|input| input.value()))
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_url);
    spawn_local(async move {
        let ok = copy_text(&input_value).await;
        if ok {
            with_app(|app| {
                flash_button(&el, "Copied");
                app.show_toast("Link copied.", "info");
            });
        }
    });
}

fn open_sync_action() {
    with_app(|app| {
        app.save_now();
        app.modal = Some(Modal::Share);
        app.render_modal();
    });
    spawn_local(async move {
        if let Ok(response) = dom::fetch("/api/info", "GET", None, None, false, None).await {
            if let Ok(data) = serde_json::from_str::<Value>(&response.text) {
                let lan_urls: Vec<String> = data
                    .get("lanUrls")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                let public_url = data.get("publicUrl").and_then(Value::as_str).unwrap_or("").to_string();
                with_app(|app| {
                    app.lan_urls = lan_urls;
                    app.public_url = public_url;
                    if app.modal == Some(Modal::Share) {
                        app.render_modal();
                    }
                });
            }
        }
    });
}

fn install_app_action() {
    let prompt = with_app(|app| app.install_prompt.clone());
    let Some(prompt) = prompt else { return };
    let Some(prompt_fn) = js_sys::Reflect::get(&prompt, &JsValue::from_str("prompt")).ok().and_then(|f| f.dyn_into::<js_sys::Function>().ok()) else {
        return;
    };
    let _ = prompt_fn.call0(&prompt);
    let Some(user_choice) = js_sys::Reflect::get(&prompt, &JsValue::from_str("userChoice")).ok().and_then(|p| p.dyn_into::<js_sys::Promise>().ok()) else {
        return;
    };
    spawn_local(async move {
        let _ = JsFuture::from(user_choice).await;
        with_app(|app| {
            app.install_prompt = None;
            app.render_modal();
        });
    });
}

fn replace_url_space(space_id: &str) {
    let url = format!("/?space={}", dom::encode_component(space_id));
    if let Ok(history) = dom::window().history() {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&url));
    }
}

fn create_new_space() {
    spawn_local(async move {
        let result = async {
            let response = dom::fetch("/api/spaces", "POST", None, None, false, None).await.map_err(|_| ())?;
            if !response.ok {
                return Err(());
            }
            let data: Value = serde_json::from_str(&response.text).map_err(|_| ())?;
            let id = data.get("doc").and_then(|doc| doc.get("id")).and_then(Value::as_str).ok_or(())?.to_string();
            Ok::<String, ()>(id)
        }
        .await;
        match result {
            Ok(id) => {
                with_app(|app| {
                    app.space_id = Some(id.clone());
                    dom::storage_set("rustbook.spaceId", &id);
                    replace_url_space(&id);
                    app.boot_error = None;
                    app.missing = false;
                    if let Some(app_el) = dom::by_id("app") {
                        dom::set_html(&app_el, "");
                    }
                    app.start_engine();
                });
                run_pending_starts();
            }
            Err(()) => with_app(|app| {
                app.boot_error = Some("create-failed");
                app.render();
            }),
        }
    });
}

fn is_space_id(value: &str) -> bool {
    (10..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn boot() {
    let search = dom::window().location().search().unwrap_or_default();
    let url_space = web_sys::UrlSearchParams::new_with_str(&search).ok().and_then(|params| params.get("space"));
    let stored = dom::storage_get("rustbook.spaceId");
    let candidate = url_space
        .as_deref()
        .filter(|value| is_space_id(value))
        .map(str::to_string)
        .or_else(|| stored.filter(|value| is_space_id(value)));

    let Some(candidate) = candidate else {
        with_app(|app| {
            app.confirm_new_space = true;
            app.render();
        });
        return;
    };
    with_app(|app| app.space_id = Some(candidate.clone()));
    dom::storage_set("rustbook.spaceId", &candidate);
    if url_space.is_some() {
        replace_url_space(&candidate);
    }
    with_app(|app| app.start_engine());
    run_pending_starts();
}

// ---- event handlers -------------------------------------------------------

fn on_click(event: Event) {
    let Some(target) = event.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) else {
        return;
    };
    if target.class_list().contains("modal-overlay") {
        with_app(|app| {
            app.modal = None;
            app.render_modal();
        });
        return;
    }
    if target.closest("#rail-scrim").ok().flatten().is_some() {
        with_app(|app| app.nav_open = false);
        dom::body_class_remove("rail-open");
        return;
    }
    let Some(el) = target.closest("[data-action]").ok().flatten() else {
        return;
    };
    let Some(action) = el.get_attribute("data-action") else {
        return;
    };

    match action.as_str() {
        "open-rail" => {
            with_app(|app| app.nav_open = true);
            dom::body_class_add("rail-open");
        }
        "close-rail" => {
            with_app(|app| app.nav_open = false);
            dom::body_class_remove("rail-open");
        }
        "new-note" => with_app(|app| app.new_note()),
        "select-note" => {
            if let Some(id) = el.get_attribute("data-id") {
                with_app(|app| app.select_note(&id));
            }
        }
        "copy-note" => copy_note_action(el),
        "open-sync" => open_sync_action(),
        "copy-link" => copy_link_action(el),
        "delete-note" => with_app(|app| {
            app.save_now();
            if app.selected_note().is_some() {
                app.modal = Some(Modal::Delete);
                app.render_modal();
            }
        }),
        "confirm-delete" => with_app(|app| app.delete_note()),
        "close-modal" => with_app(|app| {
            app.modal = None;
            app.render_modal();
        }),
        "backdrop-close" => {
            if target.class_list().contains("modal-overlay") {
                with_app(|app| {
                    app.modal = None;
                    app.render_modal();
                });
            }
        }
        "install-app" => install_app_action(),
        "retry-boot" => {
            let _ = dom::window().location().reload();
        }
        "create-fresh" => with_app(|app| {
            app.confirm_new_space = true;
            app.render();
        }),
        "confirm-new-space" => {
            with_app(|app| app.confirm_new_space = false);
            create_new_space();
        }
        "cancel-new-space" => with_app(|app| {
            app.confirm_new_space = false;
            app.render();
        }),
        _ => {}
    }
}

fn on_input(event: Event) {
    let Some(target) = event.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) else {
        return;
    };
    let field = target.get_attribute("data-input");
    match field.as_deref() {
        Some("title") => {
            let value = target.dyn_ref::<HtmlInputElement>().map(|input| input.value()).unwrap_or_default();
            with_app(|app| {
                app.editor.title = value;
                app.editor.dirty = true;
                app.update_editor_chrome();
                app.schedule_save();
            });
        }
        Some("body") => {
            let value = target.dyn_ref::<HtmlTextAreaElement>().map(|textarea| textarea.value()).unwrap_or_default();
            with_app(|app| {
                app.editor.body = value;
                app.editor.dirty = true;
                app.update_editor_chrome();
                app.schedule_save();
            });
        }
        _ => {}
    }
}

fn on_focusout(event: Event) {
    let Some(target) = event.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) else {
        return;
    };
    if matches!(target.get_attribute("data-input").as_deref(), Some("title") | Some("body")) {
        dom::set_timeout_once(
            || {
                with_app(|app| app.save_now());
            },
            0,
        );
    }
}

fn on_keydown(event: KeyboardEvent) {
    let key = event.key();
    if key == "Escape" {
        let handled = with_app(|app| {
            if app.modal.is_some() {
                app.modal = None;
                app.render_modal();
                return true;
            }
            if app.nav_open {
                app.nav_open = false;
                return true;
            }
            false
        });
        if handled {
            dom::body_class_remove("rail-open");
            event.prevent_default();
        }
        return;
    }

    if (event.meta_key() || event.ctrl_key()) && key.eq_ignore_ascii_case("s") {
        event.prevent_default();
        with_app(|app| app.save_now());
        return;
    }

    let target = event.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok());
    let field = target.as_ref().and_then(|el| el.get_attribute("data-input"));

    if key == "Enter" && field.as_deref() == Some("title") {
        event.prevent_default();
        dom::focus_selector("[data-input=\"body\"]");
        return;
    }

    if key == "Tab" && field.as_deref() == Some("body") {
        event.prevent_default();
        if let Some(el) = target.as_ref().and_then(|el| el.dyn_ref::<HtmlTextAreaElement>()) {
            let start = el.selection_start().ok().flatten().unwrap_or(0);
            let end = el.selection_end().ok().flatten().unwrap_or(0);
            let _ = el.set_range_text_with_start_and_end_and_mode("  ", start, end, "end");
            let value = el.value();
            with_app(|app| {
                app.editor.body = value;
                app.editor.dirty = true;
                app.update_editor_chrome();
                app.schedule_save();
            });
        }
    }
}

fn forget_listener<F: FnMut(Event) + 'static>(target: &web_sys::EventTarget, event: &str, f: F) {
    let closure = Closure::wrap(Box::new(f) as Box<dyn FnMut(Event)>);
    let _ = target.add_event_listener_with_callback(event, closure.as_ref().unchecked_ref());
    closure.forget();
}

fn register_listeners() {
    let document = dom::document();
    let window = dom::window();
    let document_target = document.unchecked_ref::<web_sys::EventTarget>();
    let window_target = window.unchecked_ref::<web_sys::EventTarget>();
    forget_listener(document_target, "click", on_click);
    forget_listener(document_target, "input", on_input);
    forget_listener(document_target, "focusout", on_focusout);

    let keydown = Closure::wrap(Box::new(|event: KeyboardEvent| on_keydown(event)) as Box<dyn FnMut(KeyboardEvent)>);
    let _ = dom::document().add_event_listener_with_callback("keydown", keydown.as_ref().unchecked_ref());
    keydown.forget();

    forget_listener(document_target, "visibilitychange", |_| {
        if dom::document().hidden() {
            with_app(|app| app.save_now());
        }
    });
    forget_listener(window_target, "pagehide", |_| {
        with_app(|app| app.save_now());
    });
    forget_listener(window_target, "beforeinstallprompt", |event: Event| {
        event.prevent_default();
        let value: JsValue = event.into();
        with_app(|app| app.install_prompt = Some(value));
    });
    forget_listener(window_target, "appinstalled", |_| {
        with_app(|app| {
            app.install_prompt = None;
            app.show_toast("RustBook installed.", "info");
        });
    });

    // Register the service worker (for offline shell caching) on load.
    let load = Closure::wrap(Box::new(|_event: Event| {
        spawn_local(async {
            let navigator = dom::window().navigator();
            let container = navigator.service_worker();
            let promise: js_sys::Promise = container.register("/sw.js");
            let _ = JsFuture::from(promise).await;
        });
    }) as Box<dyn FnMut(Event)>);
    let _ = dom::window().add_event_listener_with_callback("load", load.as_ref().unchecked_ref());
    load.forget();
}

pub fn start() {
    register_listeners();
    with_app(|app| app.render());
    boot();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_codes_render_as_scalable_svg() {
        let svg = render_qr("https://example.ngrok-free.dev/?space=abcdefghijklmnopqrstuvwx");
        assert!(svg.starts_with("<?xml") || svg.starts_with("<svg"), "unexpected qr output: {svg}");
        assert!(svg.contains("<svg"));
        assert!(svg.contains("viewBox="));
        assert!(svg.contains("</svg>"));
    }

    #[test]
    fn note_helpers_match_the_ui_rules() {
        let note = Note {
            id: "n_testnote".into(),
            title: "   ".into(),
            body: "  one\n\n two   three  ".into(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert_eq!(note_title(&note), "Untitled note");
        assert_eq!(preview_text(&note), "one two three");
        assert_eq!(word_count("  a b\n c "), 3);
        assert_eq!(plural(1, "word"), "1 word");
        assert_eq!(plural(2, "word"), "2 words");
    }

    #[test]
    fn space_ids_are_validated_like_the_server() {
        assert!(is_space_id("NS98h9qiQd6UwaceLk7qb7tZ"));
        assert!(!is_space_id("short"));
        assert!(!is_space_id("has spaces in it"));
    }
}
