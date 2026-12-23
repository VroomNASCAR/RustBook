//! The RustBook browser app: state, rendering (HTML templates over the same
//! DOM structure and CSS classes) and event handling. A port of `app.js`.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

use rustbook_core::model::HeadingLevel;
use rustbook_core::ops::LIMITS;
use rustbook_core::rich;
use rustbook_core::seed::new_note_id;
use rustbook_core::time::now_iso;
use rustbook_core::{apply_ops, Block, Note, Space};
use serde_json::{json, Value};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{Event, HtmlInputElement, KeyboardEvent};
use web_sys::HtmlTextAreaElement;

use crate::dom;
use crate::dom::esc;
use crate::editor::{self, Caret, Marks, MarksVec, Sel};
use crate::engine::{Callbacks, Connection, EngineHandle, EngineStatus};
use crate::icons::icon;
use crate::richtext;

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
    /// A formatted note's blocks and inline marks, as the DOM shows them.
    blocks: Vec<Block>,
    marks: MarksVec,
    /// Pending inline-mark change (the DOM still shows `marks`), with the
    /// selection it was applied to so it can be re-applied once known.
    pending_marks: Option<(Sel, MarksVec)>,
    /// A plain note's text, until formatting is first applied.
    plain_title: String,
    plain_body: String,
    /// True once the note has formatting.
    rich: bool,
    /// The HTML last put into the editor, to skip redundant re-renders.
    last_rendered: String,
    /// Text changed since the last save.
    dirty: bool,
    /// An IME composition is in progress; input events are not applied.
    suppress_input: bool,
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
            let title = match &note {
                Some(n) => {
                    let live = self.plain_text().0;
                    if live.trim().is_empty() {
                        note_title(n)
                    } else {
                        live
                    }
                }
                None => "No note".to_string(),
            };
            crumb.set_text_content(Some(&title));
        }
        if let Some(meta) = dom::query("[data-note-meta]") {
            let text = match &note {
                Some(n) => {
                    let (title, body) = self.plain_text();
                    let words = word_count(&title) + word_count(&body);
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
        let meta = self.note_meta(&note);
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
    <div id="rt" class="rt" contenteditable="true" role="textbox" aria-multiline="true" aria-label="Note" spellcheck="true">{rich}</div>
  </div>
  <footer class="editor-foot">
    <span data-note-meta>{meta}</span>
    <span class="foot-note">{icon_cloud} Autosaves</span>
  </footer>
  <div id="fmt-bar" class="fmt-bar" role="menu" aria-label="Text formatting" hidden></div>
  <div id="sel-bubble" class="sel-bubble" role="toolbar" aria-label="Selection"></div>
  <div id="cell-menu" class="cell-menu" role="menu" aria-label="Table cell" hidden></div>
  <div id="check-panel" class="fmt-bar check-panel" aria-label="Checklist" hidden></div>
  <div id="feature-dock" class="feature-dock" role="toolbar" aria-label="Note tools" hidden></div>"#,
            icon_menu = icon("menu", 21, ""),
            icon_copy = icon("copy", 15, ""),
            icon_link = icon("link", 19, ""),
            icon_trash = icon("trash", 18, ""),
            icon_cloud = icon("cloud", 14, ""),
            title = esc(&note_title(&note)),
            status_key = status.key(),
            status_label = status.label(),
            rich = self.editor_html_body(),
            meta = esc(&meta),
        )
    }

    /// The HTML inside the editable area: the rendered blocks while editing,
    /// or the note's current text.
    fn editor_html_body(&self) -> String {
        richtext::render_blocks_html(&self.display_blocks(), &self.display_marks(), &richtext::RenderOpts::default())
    }

    /// The blocks the editor shows: the note's own when it is formatted,
    /// otherwise its plain title and body as a title block and body text.
    fn display_blocks(&self) -> Vec<Block> {
        if self.editor.rich {
            self.editor.blocks.clone()
        } else if self.editor.note_id.is_some() {
            richtext::plain_to_blocks(&self.editor.plain_title, &self.editor.plain_body)
        } else {
            Vec::new()
        }
    }

    fn display_marks(&self) -> MarksVec {
        if self.editor.rich {
            self.editor.marks.clone()
        } else {
            MarksVec::for_blocks(&self.display_blocks())
        }
    }

    fn note_meta(&self, note: &Note) -> String {
        let (title, body) = self.plain_text();
        let words = word_count(&title) + word_count(&body);
        format!(
            "{} · Edited {}",
            if words == 0 { "Empty note".to_string() } else { plural(words, "word") },
            time_ago(&note.updated_at)
        )
    }

    /// The plain title and body of the note being edited: its formatted
    /// blocks while it has any formatting, its plain text otherwise (for
    /// counts, copy, and note-list previews).
    fn plain_text(&self) -> (String, String) {
        if self.editor.note_id.is_none() {
            return (String::new(), String::new());
        }
        if self.editor.rich {
            rich::derive_text(&self.editor.blocks)
        } else {
            (self.editor.plain_title.clone(), self.editor.plain_body.clone())
        }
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
        self.editor.last_rendered = self.editor_html_now();
        dom::body_class_toggle("rail-open", self.nav_open);
        dom::body_class_toggle("modal-open", self.modal.is_some());
        self.render_modal();
        self.render_toast();
        cell_menu_close();
        fmt_hide();
        bubble_refresh(self);
        check_panel_refresh(self);
        DOCK_DIRTY.with(|d| d.set(true));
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
        self.editor = Editor { note_id: note.map(|note| note.id.clone()), ..Editor::default() };
        self.editor.last_rendered = self.editor_html_body();
        if let Some(note) = note {
            match &note.blocks {
                Some(blocks) if !blocks.is_empty() => {
                    self.editor.rich = true;
                    self.editor.blocks = blocks.clone();
                    self.editor.marks = editor::marks_from_note(&self.editor.blocks, note.marks.as_deref());
                }
                _ => {
                    self.editor.plain_title = note.title.clone();
                    self.editor.plain_body = note.body.clone();
                }
            }
        }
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

    /// Take an updated version of the note being edited (from another device).
    fn adopt_note(&mut self, note: &Note) {
        let focused = self.editor_focused();
        self.editor = Editor { note_id: Some(note.id.clone()), ..Editor::default() };
        match &note.blocks {
            Some(blocks) if !blocks.is_empty() => {
                self.editor.rich = true;
                self.editor.blocks = blocks.clone();
                self.editor.marks = editor::marks_from_note(&self.editor.blocks, note.marks.as_deref());
            }
            _ => {
                self.editor.plain_title = note.title.clone();
                self.editor.plain_body = note.body.clone();
            }
        }
        self.editor.last_rendered.clear();
        if focused {
            self.render_editor();
        }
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

        if self.editor.note_id.as_deref() == Some(note.id.as_str()) && (reason == "optimistic" || self.editor.dirty) {
            // Our own edits echo back; the editor is the source of truth here.
            self.update_editor_chrome();
            return;
        }

        // Anything else that differs from the editor (another device, or our
        // own saved edit echoing back after the timer fired) is adopted.
        if self.editor.note_id.as_deref() == Some(note.id.as_str()) {
            let same = if note.blocks.is_some() || self.editor.rich {
                let blocks_same = note.blocks.as_deref().map(|b| !b.is_empty()).unwrap_or(false)
                    && note.blocks.as_deref() == Some(self.editor.blocks.as_slice());
                let marks_same = blocks_same
                    && editor::marks_from_note(&self.editor.blocks, note.marks.as_deref()) == self.editor.marks;
                blocks_same && marks_same
            } else {
                note.title == self.editor.plain_title && note.body == self.editor.plain_body
            };
            if !same {
                self.adopt_note(&note);
                self.render_editor();
            }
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
        self.flush_and_save();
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
        self.flush_and_save();
        if self.doc.is_none() {
            return;
        }
        let at = now_iso();
        let id = new_note_id();
        let note = Note { id: id.clone(), title: String::new(), body: String::new(), created_at: at.clone(), updated_at: at.clone(), blocks: None, marks: None };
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
            submit_ops(engine, vec![op]);
        }
        self.render();
        spawn_local(async {
            // Wait one frame before focusing the new note.
            let promise = js_sys::Promise::new(&mut |resolve, _reject| {
                let callback = Closure::once_into_js(move || {
                    let _ = resolve.call0(&JsValue::UNDEFINED);
                });
                let _ = dom::window().request_animation_frame(callback.unchecked_ref::<js_sys::Function>());
            });
            let _ = JsFuture::from(promise).await;
            dom::focus_selector("#rt");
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

    /// Fold any DOM edits into the model before saving.
    fn flush_and_save(&mut self) {
        self.settle_pending_text();
        self.save_now();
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

        let mut patch = serde_json::Map::new();
        if self.editor.rich {
            let (blocks, marks) = editor::normalize_for_save_with_marks(&self.editor.blocks, &self.editor.marks);
            let marks_doc = editor::marks_to_note(&blocks, &marks);
            let (title, body) = rich::derive_text(&blocks);
            let title: String = title.chars().take(LIMITS.title).collect();
            let body: String = body.chars().take(LIMITS.note).collect();
            if note.blocks.as_deref() != Some(blocks.as_slice())
                || note.marks != marks_doc
                || note.title != title
                || note.body != body
            {
                patch.insert("title".into(), Value::String(title));
                patch.insert("body".into(), Value::String(body));
                patch.insert("blocks".into(), serde_json::to_value(&blocks).unwrap_or(Value::Null));
                patch.insert(
                    "marks".into(),
                    match &marks_doc {
                        Some(doc) => serde_json::to_value(doc).unwrap_or(Value::Null),
                        None => Value::Array(Vec::new()),
                    },
                );
            }
        } else {
            let title: String = self.editor.plain_title.trim().chars().take(LIMITS.title).collect();
            let body: String = self.editor.plain_body.chars().take(LIMITS.note).collect();
            if title != note.title {
                patch.insert("title".into(), Value::String(title));
            }
            if body != note.body {
                patch.insert("body".into(), Value::String(body));
            }
        }
        self.editor.dirty = false;

        if !patch.is_empty() {
            if let (Some(engine), Some(note_id)) = (&self.engine, &self.editor.note_id) {
                let op = json!({ "type": "note.update", "noteId": note_id, "patch": Value::Object(patch), "at": now_iso() });
                submit_ops(engine, vec![op]);
            }
        }
        update_save_state(self.save_status());
    }

    fn delete_note(&mut self) {
        let Some(note) = self.selected_note() else {
            return;
        };
        self.close_menus();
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
            submit_ops(engine, vec![op]);
        }
        self.modal = None;
        self.render();
        self.show_toast("Note deleted.", "info");
    }

    // ---- rich editing ------------------------------------------------------

    fn editor_focused(&self) -> bool {
        richtext::is_focused()
    }

    /// Read text the browser changed since the last input event (selection
    /// changes can arrive before input), so the model is current before any
    /// command looks at it.
    fn settle_pending_text(&mut self) {
        if !self.editor.rich || richtext::root().is_none() {
            return;
        }
        let mut changed = false;
        let count = self.editor.blocks.len();
        for i in 0..count {
            if matches!(self.editor.blocks[i], Block::Table { .. }) {
                continue;
            }
            let Some(el) = richtext::block_el(i) else { continue };
            let dom = richtext::dom_text(&el);
            if dom != editor::block_text(&self.editor.blocks[i]) {
                let (_, dom_marks) = richtext::read_block_runs(&el);
                editor::reconcile(&mut self.editor.blocks, &mut self.editor.marks, i, dom, dom_marks);
                changed = true;
            }
        }
        let before_tables = self.editor.blocks.clone();
        richtext::read_tables(&mut self.editor.blocks);
        if before_tables != self.editor.blocks {
            changed = true;
        }
        if changed {
            self.editor.dirty = true;
            self.editor.last_rendered.clear();
            self.update_editor_chrome();
            self.schedule_save();
        }
    }

    fn close_menus(&mut self) {
        cell_menu_close();
        check_panel_close();
    }

    /// The selection right now, settling any DOM text first.
    fn current_sel(&mut self) -> Option<Sel> {
        self.settle_pending_text();
        if !self.editor.rich || richtext::root().is_none() {
            return None;
        }
        richtext::read_sel(&self.editor.blocks)
    }

    fn caret_now(&self) -> Option<Caret> {
        if !self.editor.rich || !self.editor_focused() {
            return None;
        }
        match richtext::read_sel(&self.editor.blocks)? {
            Sel::Range { block, start, .. } => Some((block, start)),
            Sel::Cross { end_block, end, .. } => Some((end_block, end.unwrap_or(0))),
            Sel::Blocks { first } => Some((first, 0)),
        }
    }

    /// Apply a pending inline-mark change (made by a key or bar button while
    /// text was selected) to whatever text is selected now.
    fn apply_pending(&mut self, sel: Option<Sel>) {
        if let (Some(recorded), Some(now)) = (self.editor.pending_marks.take(), sel) {
            self.editor.marks = editor::retarget_marks(&self.editor.marks, &recorded, &now);
            let _ = recorded;
        }
    }

    /// Whether the note has to switch from plain to rich (blocks) now.
    fn ensure_rich(&mut self) {
        if self.editor.rich {
            return;
        }
        self.editor.rich = true;
        self.editor.blocks = richtext::plain_to_blocks(&self.editor.plain_title, &self.editor.plain_body);
        self.editor.marks = MarksVec::for_blocks(&self.editor.blocks);
        self.editor.pending_marks = None;
        self.editor.last_rendered.clear();
    }

    /// The HTML the editor should show right now.
    fn editor_html_now(&self) -> String {
        richtext::render_blocks_html(
            &self.display_blocks(),
            &self.display_marks(),
            &richtext::RenderOpts { focus: None, sel_cell: cell_menu_cell() },
        )
    }

    /// Re-render the editor's HTML if it differs from the model.
    fn render_editor(&mut self) -> bool {
        if !self.editor.rich {
            return false;
        }
        if richtext::root().is_none() {
            return false;
        }
        let html = self.editor_html_now();
        if richtext::set_editor_html(&html) {
            self.editor.last_rendered = html;
            true
        } else {
            false
        }
    }

    /// A format menu entry for the current selection.
    fn format_blocks(&mut self, format: &str, level: Option<u8>) {
        let focused = self.editor_focused();
        let sel = self.current_sel();
        self.apply_pending(sel.clone());
        if !self.editor.rich {
            // A plain note is formatted as one block; without a selection in the
            // editor that is the whole note.
            self.ensure_rich();
        }
        let sel = sel.unwrap_or(Sel::Range { block: 0, start: 0, end: 0 });
        let before = self.editor.blocks.clone();
        let caret_block = editor::apply_format(&mut self.editor.blocks, &mut self.editor.marks, &sel, format, level);
        if before == self.editor.blocks {
            return;
        }
        self.render_editor();
        let blocks = self.editor.blocks.clone();
        match format {
            "insert" => {
                if focused {
                    richtext::place_caret(&blocks, (caret_block, 0));
                    richtext::scroll_block_into_view(&blocks, caret_block);
                }
            }
            "table" => {
                if focused {
                    richtext::place_caret(&blocks, (caret_block, 0));
                }
            }
            _ => {
                if focused {
                    richtext::place_sel(&blocks, &sel);
                }
            }
        }
        self.editor.dirty = true;
        self.update_editor_chrome();
        self.schedule_save();
    }

    /// Toggle an inline mark ("b", "i", "u", "s", "code", "quote") on the
    /// selected text.
    fn toggle_mark(&mut self, mark: &str) {
        let focused = self.editor_focused();
        self.settle_pending_text();
        if self.editor.note_id.is_none() {
            return;
        }
        if !self.editor.rich {
            // Formatting a selection in a plain note turns it into blocks;
            // the text is unchanged, so the DOM selection still describes it.
            self.ensure_rich();
            self.render_editor();
        }
        let Some(sel) = self.current_sel() else { return };
        let Some(new_sel) = editor::toggle_inline(&self.editor.blocks, &mut self.editor.marks, &sel, mark) else { return };
        self.render_editor();
        if focused {
            richtext::place_sel(&self.editor.blocks.clone(), &new_sel);
        }
        self.editor.dirty = true;
        self.update_editor_chrome();
        self.schedule_save();
    }

    /// A mark key pressed with no text selected: open the format menu at the
    /// caret (as in the reference editor) rather than arming a mark.
    fn toggle_mark_pending(&mut self, _mark: &str) {
        fmt_show(false);
    }

    /// Enter in the editor.
    fn on_enter(&mut self) {
        if self.editor.note_id.is_none() {
            return;
        }
        self.settle_pending_text();
        let sel0 = self.current_sel_internal();
        self.apply_pending(sel0);
        let Some(sel) = self.current_sel_internal() else { return };
        if !self.editor.rich && !self.editor.plain_body.is_empty() {
            // Enter on a plain note starts its blocks.
            self.ensure_rich();
            self.render_editor();
            let len = self.editor.blocks.first().map(editor::block_text).map(editor::char_len).unwrap_or(0);
            richtext::place_caret(&self.editor.blocks.clone(), (0, len));
        }
        let Sel::Range { block, start, .. } = sel else {
            // Multi-block selection: let the browser replace it, then read back.
            self.reconcile_dom();
            return;
        };
        if matches!(self.editor.blocks.get(block), Some(Block::Code { .. })) {
            // A line break inside monospace.
            let text = data_newline();
            let sel = Sel::Range { block, start, end: start };
            self.editor.blocks[block] = match self.editor.blocks[block].clone() {
                Block::Code { text: t } => Block::Code { text: format!("{}{}{}", editor::slice(&t, 0, start), text, editor::slice(&t, start, editor::char_len(&t))) },
                other => other,
            };
            self.editor.marks = MarksVec::for_blocks(&self.editor.blocks);
            self.render_editor_at((block, start + 1));
            self.editor.dirty = true;
            self.update_editor_chrome();
            self.schedule_save();
            let _ = sel;
            return;
        }
        if let Some(Block::Table { rows, cols, .. }) = self.editor.blocks.get(block).cloned() {
            // Next cell, or a new paragraph after the table.
            let count = (rows * cols) as usize;
            let next = start + 1;
            if next < count {
                richtext::place_caret(&self.editor.blocks.clone(), (block, next));
            } else {
                self.editor.blocks.insert(block + 1, Block::Paragraph { text: String::new() });
                self.editor.marks.0.insert(block + 1, Vec::new());
                self.render_editor_at((block + 1, 0));
                self.editor.dirty = true;
                self.update_editor_chrome();
                self.schedule_save();
            }
            return;
        }
        match editor::enter(&mut self.editor.blocks, &mut self.editor.marks, (block, start)) {
            Some(caret) => {
                self.render_editor_at(caret);
            }
            None => {
                // Native line break inside a block: read it back.
                self.reconcile_dom();
            }
        }
        self.editor.dirty = true;
        self.update_editor_chrome();
        self.schedule_save();
    }

    fn current_sel_internal(&mut self) -> Option<Sel> {
        if !self.editor.rich || richtext::root().is_none() {
            return None;
        }
        richtext::read_sel(&self.editor.blocks)
    }

    /// Backspace at the start of a block (joins/lifts) — returns true when handled.
    fn on_backspace_pre(&mut self) -> bool {
        if self.editor.note_id.is_none() || !self.editor.rich {
            return false;
        }
        self.settle_pending_text();
        let Some(Sel::Range { block, start, end }) = self.current_sel_internal() else { return false };
        if end > start {
            // Range delete: let the browser do it, then read back.
            return false;
        }
        if start > 0 {
            return false;
        }
        let before = self.editor.blocks.clone();
        match editor::backspace(&mut self.editor.blocks, &mut self.editor.marks, (block, 0)) {
            Some(caret) => {
                self.render_editor_at(caret);
                if before != self.editor.blocks {
                    self.editor.dirty = true;
                    self.update_editor_chrome();
                    self.schedule_save();
                }
                true
            }
            None => {
                if matches!(self.editor.blocks.get(block), Some(Block::Table { .. })) {
                    return true;
                }
                false
            }
        }
    }

    /// Tab: two spaces in monospace, next cell in a table, otherwise focus leaves.
    fn on_tab(&mut self, _shift: bool) -> bool {
        if self.editor.note_id.is_none() || !self.editor.rich {
            return false;
        }
        self.settle_pending_text();
        let Some(Sel::Range { block, start, .. }) = self.current_sel_internal() else { return false };
        match self.editor.blocks.get(block) {
            Some(Block::Code { text }) => {
                let new_text = format!("{}{}{}", editor::slice(text, 0, start), "  ", editor::slice(text, start, editor::char_len(text)));
                self.editor.blocks[block] = Block::Code { text: new_text };
                self.editor.marks = MarksVec::for_blocks(&self.editor.blocks);
                self.render_editor_at((block, start + 2));
                self.editor.dirty = true;
                self.schedule_save();
                true
            }
            _ => false,
        }
    }

    /// The selection formatting commands act on: the editor's selection; a
    /// plain note (no blocks yet) is treated as its first block.
    fn rich_sel(&self) -> Option<Sel> {
        if self.editor.note_id.is_none() {
            return None;
        }
        let fallback = Some(Sel::Range { block: 0, start: 0, end: 0 });
        if !self.editor.rich || richtext::root().is_none() {
            return fallback;
        }
        richtext::read_sel(&self.editor.blocks).or(fallback)
    }

    /// The blocks the format bar describes (a plain note is shown as blocks too).
    fn format_blocks_view(&self) -> Vec<Block> {
        self.display_blocks()
    }

    /// The blocks the checklist panel lists.
    fn check_blocks(&self) -> Vec<Block> {
        self.display_blocks()
    }

    /// Toggle a checklist entry (a task block or a `[ ]` line) and re-render.
    fn toggle_check_item(&mut self, item: &editor::CheckItem) {
        self.settle_pending_text();
        if !self.editor.rich {
            self.ensure_rich();
        }
        if item.index >= self.editor.blocks.len() {
            return;
        }
        editor::toggle_check(&mut self.editor.blocks, &mut self.editor.marks, item);
        self.editor.last_rendered.clear();
        self.render_editor();
        self.editor.dirty = true;
        self.update_editor_chrome();
        self.schedule_save();
        check_panel_refresh(self);
    }

    /// Table edits: "insert" adds a 3×3 table after the current block; the rest
    /// are the cell menu's actions on the cell the menu was opened on.
    fn table_op(&mut self, action: &str) {
        self.settle_pending_text();
        if action == "insert" {
            self.format_blocks("table", None);
            return;
        }
        let Some((block, cell)) = cell_menu_cell() else { return };
        let Some(Block::Table { rows, cols, .. }) = self.editor.blocks.get(block).cloned() else {
            cell_menu_close();
            return;
        };
        let cols = cols.max(1);
        let row = ((cell as u32) / cols).min(rows.saturating_sub(1));
        let col = (cell as u32 % cols).min(cols - 1);
        let before = self.editor.blocks.clone();
        match action {
            "row-above" => editor::table_add_row(&mut self.editor.blocks, block, row),
            "row-below" => editor::table_add_row(&mut self.editor.blocks, block, row + 1),
            "col-left" => editor::table_add_col(&mut self.editor.blocks, block, col),
            "col-right" => editor::table_add_col(&mut self.editor.blocks, block, col + 1),
            "row-delete" => editor::table_remove_row(&mut self.editor.blocks, &mut self.editor.marks, block, row),
            "col-delete" => editor::table_remove_col(&mut self.editor.blocks, &mut self.editor.marks, block, col),
            "delete" => {
                self.editor.blocks.remove(block);
                if block < self.editor.marks.0.len() {
                    self.editor.marks.0.remove(block);
                }
            }
            _ => {}
        }
        cell_menu_close();
        if before != self.editor.blocks {
            self.editor.last_rendered.clear();
            self.render_editor();
            self.editor.dirty = true;
            self.update_editor_chrome();
            self.schedule_save();
        }
    }

    /// Re-render the editor and put the caret at `caret`.
    fn render_editor_at(&mut self, caret: Caret) {
        self.editor.last_rendered.clear();
        self.render_editor();
        richtext::place_caret(&self.editor.blocks.clone(), caret);
    }

    /// Read every block's text back from the DOM into the model, without
    /// re-rendering (the DOM is the source of truth after a native edit).
    /// When the browser changed the block structure itself (a cross-block
    /// delete, a drag, a native paste), the whole block list is rebuilt.
    fn reconcile_dom(&mut self) {
        if !self.editor.rich {
            return;
        }
        if richtext::dom_block_count() != self.editor.blocks.len() {
            if let Some((blocks, marks)) = richtext::dom_blocks() {
                if !blocks.is_empty() {
                    self.editor.blocks = blocks;
                    self.editor.marks = marks;
                }
            }
            self.editor.dirty = true;
            self.editor.last_rendered.clear();
            self.update_editor_chrome();
            self.schedule_save();
            return;
        }
        // A block's kind can change under us (a heading turned into a paragraph
        // by Backspace in some browsers): rebuild when the DOM's block classes
        // no longer describe the model's blocks.
        if let Some((dom_blocks, dom_marks)) = richtext::dom_blocks() {
            let same_shape = dom_blocks.len() == self.editor.blocks.len()
                && dom_blocks
                    .iter()
                    .zip(self.editor.blocks.iter())
                    .all(|(a, b)| std::mem::discriminant(a) == std::mem::discriminant(b));
            if !same_shape {
                if !dom_blocks.is_empty() {
                    self.editor.blocks = dom_blocks;
                    self.editor.marks = dom_marks;
                    self.editor.dirty = true;
                    self.editor.last_rendered.clear();
                    self.update_editor_chrome();
                    self.schedule_save();
                }
                return;
            }
        }
        let mut changed = false;
        for i in 0..self.editor.blocks.len() {
            if matches!(self.editor.blocks[i], Block::Table { .. }) {
                continue;
            }
            let Some(el) = richtext::block_el(i) else { continue };
            let dom = richtext::dom_text(&el);
            if dom != editor::block_text(&self.editor.blocks[i]) {
                let (_, dom_marks) = richtext::read_block_runs(&el);
                editor::reconcile(&mut self.editor.blocks, &mut self.editor.marks, i, dom, dom_marks);
                changed = true;
            }
        }
        let before_tables = self.editor.blocks.clone();
        richtext::read_tables(&mut self.editor.blocks);
        if before_tables != self.editor.blocks {
            changed = true;
        }
        if changed {
            self.editor.dirty = true;
            self.editor.last_rendered.clear();
            self.update_editor_chrome();
            self.schedule_save();
        }
    }

    /// Handle a native edit in the contenteditable editor: typing, deleting,
    /// pasting, or an IME commit. The browser has already applied the edit to
    /// the DOM; the model catches up from it.
    fn on_editor_input(&mut self, input_type: &str, data: Option<String>) {
        if self.editor.note_id.is_none() || self.editor.suppress_input {
            return;
        }
        if !self.editor.rich {
            // The first edit turns a plain note into blocks. The DOM already
            // holds the text, so the model only has to catch up.
            self.ensure_rich();
        }
        let text = data.unwrap_or_default();
        let structural = matches!(
            input_type,
            "insertParagraph"
                | "insertLineBreak"
                | "insertFromPaste"
                | "insertFromDrop"
                | "insertCompositionText"
                | "insertReplacementText"
                | "insertFromYank"
                | "insertTranspose"
                | "historyUndo"
                | "historyRedo"
        ) || input_type.starts_with("delete")
            || text.is_empty();
        if structural {
            // The browser changed the block structure itself (or deleted a
            // range): read the result back. A pasted multi-line text arrives
            // as blocks/line breaks in the DOM.
            self.reconcile_dom();
            self.finish_input(true);
            return;
        }
        // Typed text: read the block's text and marks back into the model.
        self.reconcile_dom();
        if text == " " && self.auto_convert_at_caret() {
            return;
        }
        self.finish_input(true);
    }

    /// After a space was typed: a paragraph that starts with a Markdown-style
    /// marker (`# `, `- `, `1. `, `> `, `[ ] `, ...) becomes that block; a task
    /// line that starts with `[ ] ` / `[x] ` gets its box set. Re-renders and
    /// returns true when the block changed.
    fn auto_convert_at_caret(&mut self) -> bool {
        let Some((block, ch)) = self.caret_now() else { return false };
        let current = self.editor.blocks.get(block).cloned();
        let mut converted = false;
        match current {
            Some(Block::Paragraph { .. }) => {
                // Markers work when the space ends the paragraph being typed.
                let len = self.editor.blocks.get(block).map(editor::block_text).map(editor::char_len).unwrap_or(0);
                if ch == len {
                    converted = editor::auto_convert(&mut self.editor.blocks, &mut self.editor.marks, block);
                }
            }
            Some(Block::Todo { text, done }) => {
                // Typing "[ ] " / "[x] " at the start of a task sets its box.
                if let Some((checked, byte_lead)) = editor::marker_prefix(&text) {
                    let lead = text[..byte_lead].chars().count();
                    let rest: String = text.chars().skip(lead + 3).collect();
                    if ch == lead + 4 {
                        if let Some(rest) = rest.strip_prefix([' ', '\u{a0}']) {
                            let removed = editor::char_len(&text) - editor::char_len(rest);
                            if let Some(m) = self.editor.marks.0.get_mut(block) {
                                if removed <= m.len() {
                                    m.drain(..removed);
                                }
                            }
                            self.editor.blocks[block] = Block::Todo { text: rest.to_string(), done: done || checked };
                            converted = true;
                        }
                    }
                }
            }
            _ => {}
        }
        if !converted {
            return false;
        }
        let len = self.editor.blocks.get(block).map(editor::block_text).map(editor::char_len).unwrap_or(0);
        self.render_editor_at((block, len));
        self.finish_input(true);
        true
    }

    /// After an edit: save, refresh the header, and re-schedule the save.
    fn finish_input(&mut self, changed: bool) {
        if changed {
            self.editor.dirty = true;
            self.editor.last_rendered.clear();
        }
        self.update_editor_chrome();
        self.schedule_save();
    }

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

/// A newline character as text.
fn data_newline() -> String {
    "\n".to_string()
}

// ---- app state access ---------------------------------------------------------

type StartFn = Box<dyn FnOnce()>;

thread_local! {
    static APP: RefCell<AppState> = RefCell::new(AppState::new());
    static PENDING_STARTS: RefCell<Vec<StartFn>> = const { RefCell::new(Vec::new()) };
    /// Engine submissions made while the app state is borrowed: an engine
    /// submission echoes the new document back synchronously (on_doc), which
    /// needs the app again. Flushed once the borrow is released.
    static PENDING_OPS: RefCell<Vec<(EngineHandle, Vec<Value>)>> = const { RefCell::new(Vec::new()) };
    /// Set when the dock needs a re-render after the app borrow is released.
    static DOCK_DIRTY: Cell<bool> = const { Cell::new(false) };
    /// The cell context menu: (table block, cell index).
    static CELL_MENU: RefCell<Option<(usize, usize)>> = const { RefCell::new(None) };
    /// Whether the checklist panel is open.
    static CHECK_OPEN: RefCell<bool> = const { RefCell::new(false) };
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

/// Borrow the app state for `f`. Callbacks that re-enter (an engine echo
/// arriving synchronously) log and panic: work that can echo back goes
/// through `submit_ops` and `DOCK_DIRTY` instead.
fn with_app<R>(f: impl FnOnce(&mut AppState) -> R) -> R {
    let result = APP.with(|cell| {
        let mut app = match cell.try_borrow_mut() {
            Ok(app) => app,
            Err(_) => {
                web_sys::console::error_1(&JsValue::from_str("RustBook: with_app re-entrancy"));
                panic!("with_app re-entrancy");
            }
        };
        let out = f(&mut app);
        drop(app);
        out
    });
    after_app();
    result
}

/// Borrow the app state only when it is free: for work that may run inside a
/// `with_app` closure (the dock render, which is also called from the
/// selection handler). Returns `None` when the app is already borrowed.
fn with_app_or_skip<R>(f: impl FnOnce(&mut AppState) -> R) -> Option<R> {
    APP.with(|cell| match cell.try_borrow_mut() {
        Ok(mut app) => Some(f(&mut app)),
        Err(_) => None,
    })
}

/// Work deferred while the app state was borrowed: queued engine submissions,
/// then the dock refresh.
fn after_app() {
    flush_ops();
    if DOCK_DIRTY.with(|d| d.replace(false)) {
        dock_update();
    }
}

/// Send queued engine submissions now. Running them outside the app borrow
/// lets their synchronous `on_doc` echo call `with_app` safely.
fn flush_ops() {
    loop {
        let queued: Vec<(EngineHandle, Vec<Value>)> = PENDING_OPS.with(|q| std::mem::take(&mut *q.borrow_mut()));
        if queued.is_empty() {
            break;
        }
        for (engine, ops) in queued {
            engine.submit(ops);
        }
    }
}

/// Send operations to the engine, immediately when the app state is not
/// borrowed, otherwise as soon as the current borrow ends.
fn submit_ops(engine: &EngineHandle, ops: Vec<Value>) {
    PENDING_OPS.with(|q| q.borrow_mut().push((engine.clone(), ops)));
    if APP.with(|cell| cell.try_borrow_mut().is_ok()) {
        flush_ops();
    }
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
        app.flush_and_save();
        if app.selected_note().is_none() {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        let (title, body) = app.plain_text();
        let title = title.trim().to_string();
        if !title.is_empty() {
            parts.push(title);
        }
        if !body.is_empty() {
            parts.push(body);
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
        app.flush_and_save();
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
    let encoded = dom::encode_component(space_id);
    let url = format!("/?space={encoded}");
    if let Ok(history) = dom::window().history() {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&url));
    }
    // Keep the manifest scoped to this notebook so "Add to Home Screen"
    // opens the notebook the user was viewing, not a fresh one.
    let manifest = format!("/manifest.webmanifest?space={encoded}");
    if let Some(link) = dom::query("link[rel=\"manifest\"]") {
        let _ = link.set_attribute("href", &manifest);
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
    replace_url_space(&candidate);
    with_app(|app| app.start_engine());
    run_pending_starts();
}

// ---- event handlers -------------------------------------------------------

fn event_mouse_x(event: &Event) -> f64 {
    event.dyn_ref::<web_sys::MouseEvent>().map(|m| m.client_x() as f64).unwrap_or(0.0)
}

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
    // Table cell menu items.
    if let Some(item) = target.closest("[data-cell-action]").ok().flatten() {
        if let Some(action) = item.get_attribute("data-cell-action") {
            with_app(|app| app.table_op(&action));
        }
        refresh_bars();
        return;
    }
    // A click on the box of a task block toggles it.
    if let Some(block_el) = target.closest("#rt .rt-todo").ok().flatten() {
        let (x, _, _, _) = richtext::rect_of(&block_el);
        if event_mouse_x(&event) - x <= 30.0 {
            if let Some(idx) = block_el.get_attribute("data-b").and_then(|v| v.parse::<usize>().ok()) {
                with_app(|app| {
                    app.settle_pending_text();
                    let item = editor::checklist(&app.editor.blocks).into_iter().find(|it| it.index == idx);
                    if let Some(item) = item {
                        app.toggle_check_item(&item);
                    }
                });
            }
            refresh_bars();
            return;
        }
    }
    // A click inside the editor: the caret is moving; settle the text that was
    // typed and close the floating menus.
    if target.closest("#rt").ok().flatten().is_some() {
        with_app(|app| app.settle_pending_text());
        cell_menu_close();
        fmt_hide();
        check_panel_close();
        // Keep the selection bubble visible after the mouseup/click that
        // finished highlighting text; refresh_bars hides it once the
        // selection is actually collapsed.
        refresh_bars();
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
            app.flush_and_save();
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
        // ---- rich editor ---------------------------------------------------
        "fmt-open" => {
            let from_button = el.closest("#feature-dock").ok().flatten().is_some();
            if from_button && fmt_is_open() {
                fmt_hide();
                refresh_bars();
                return;
            }
            fmt_show(from_button);
        }
        "fmt-mark" => {
            if let Some(mark) = el.get_attribute("data-mark") {
                with_app(|app| app.toggle_mark(&mark));
            }
            refresh_bars();
        }
        "fmt-block" => {
            let format = el.get_attribute("data-format").unwrap_or_default();
            let level = el.get_attribute("data-level").and_then(|v| v.parse::<u8>().ok());
            // Hide before acting: the bar does not stay over the new block.
            fmt_hide();
            with_app(|app| app.format_blocks(&format, level));
            refresh_bars();
        }
        "toggle-todo" => {
            if let Some(idx) = el.get_attribute("data-idx").and_then(|v| v.parse::<usize>().ok()) {
                let item = with_app(|app| {
                    app.settle_pending_text();
                    editor::checklist(&app.editor.blocks).into_iter().find(|it| it.index == idx)
                });
                if let Some(item) = item {
                    with_app(|app| app.toggle_check_item(&item));
                }
            }
            refresh_bars();
        }
        "toggle-checklist" => check_panel_toggle(),
        "close-checklist" => check_panel_close(),
        "toggle-check" => {
            if let Some(idx) = el.get_attribute("data-idx").and_then(|v| v.parse::<usize>().ok()) {
                let item = with_app(|app| {
                    app.settle_pending_text();
                    editor::checklist(&app.check_blocks()).into_iter().nth(idx)
                });
                if let Some(item) = item {
                    with_app(|app| app.toggle_check_item(&item));
                }
            }
            refresh_bars();
        }
        "insert-table" => {
            with_app(|app| app.table_op("insert"));
            refresh_bars();
        }
        "table-row" => {
            if let Some(idx) = el.get_attribute("data-idx").and_then(|v| v.parse::<usize>().ok()) {
                with_app(|app| {
                    app.settle_pending_text();
                    editor::table_add_row(&mut app.editor.blocks, idx, u32::MAX);
                    app.editor.last_rendered.clear();
                    app.render_editor();
                    app.editor.dirty = true;
                    app.update_editor_chrome();
                    app.schedule_save();
                });
                refresh_bars();
            }
        }
        "table-col" => {
            if let Some(idx) = el.get_attribute("data-idx").and_then(|v| v.parse::<usize>().ok()) {
                with_app(|app| {
                    app.settle_pending_text();
                    editor::table_add_col(&mut app.editor.blocks, idx, u32::MAX);
                    app.editor.last_rendered.clear();
                    app.render_editor();
                    app.editor.dirty = true;
                    app.update_editor_chrome();
                    app.schedule_save();
                });
                refresh_bars();
            }
        }
        "table-remove" => {
            if let Some(idx) = el.get_attribute("data-idx").and_then(|v| v.parse::<usize>().ok()) {
                with_app(|app| {
                    app.settle_pending_text();
                    if idx < app.editor.blocks.len() {
                        app.editor.blocks.remove(idx);
                        if idx < app.editor.marks.0.len() {
                            app.editor.marks.0.remove(idx);
                        }
                    }
                    app.editor.last_rendered.clear();
                    app.render_editor();
                    app.editor.dirty = true;
                    app.update_editor_chrome();
                    app.schedule_save();
                });
                refresh_bars();
            }
        }
        "attach" => with_app(|app| app.show_toast("Attachments aren’t supported yet.", "info")),
        _ => {}
    }
}

fn on_input(event: Event) {
    let Some(target) = event.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) else {
        return;
    };
    if target.id() != richtext::ROOT_ID {
        return;
    }
    let input_type = event.dyn_ref::<web_sys::InputEvent>().map(|e| e.input_type()).unwrap_or_default();
    let data = event.dyn_ref::<web_sys::InputEvent>().and_then(|e| e.data());
    with_app(|app| app.on_editor_input(&input_type, data));
}

fn on_focusout(event: Event) {
    let Some(target) = event.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) else {
        return;
    };
    if target.id() == richtext::ROOT_ID || target.closest("#rt").ok().flatten().is_some() {
        // The caret left the editor (maybe for a bar): save what was typed.
        dom::set_timeout_once(
            || {
                with_app(|app| app.flush_and_save());
            },
            0,
        );
    }
}

fn is_editor_target(event: &KeyboardEvent) -> bool {
    let target = event.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
    target.and_then(|el| el.closest("#rt").ok().flatten()).is_some()
}

fn on_keydown(event: KeyboardEvent) {
    let key = event.key();
    let mod_key = event.meta_key() || event.ctrl_key();
    let shift = event.shift_key();
    let target = event.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
    let in_bar = target.as_ref().and_then(|el| el.closest("#fmt-bar, #sel-bubble, #check-panel, #cell-menu").ok().flatten()).is_some();

    if key == "Escape" {
        let handled = with_app(|app| {
            if app.modal.is_some() {
                app.modal = None;
                app.render_modal();
                return true;
            }
            if check_panel_open() {
                check_panel_close();
                return true;
            }
            if cell_menu_cell().is_some() {
                cell_menu_close();
                return true;
            }
            if fmt_is_open() {
                fmt_hide();
                DOCK_DIRTY.with(|d| d.set(true));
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

    if mod_key && !shift && key.eq_ignore_ascii_case("s") {
        event.prevent_default();
        with_app(|app| app.flush_and_save());
        return;
    }

    // Inline formatting shortcuts in the editor.
    if is_editor_target(&event) && mod_key {
        let mark = if !shift && key.eq_ignore_ascii_case("b") {
            Some("b")
        } else if !shift && key.eq_ignore_ascii_case("i") {
            Some("i")
        } else if !shift && key.eq_ignore_ascii_case("u") {
            Some("u")
        } else if shift && key.eq_ignore_ascii_case("s") {
            Some("s")
        } else if shift && key.eq_ignore_ascii_case("c") {
            Some("code")
        } else if shift && key.eq_ignore_ascii_case("q") {
            Some("quote")
        } else {
            None
        };
        if let Some(mark) = mark {
            event.prevent_default();
            let has_selection = with_app(|app| match app.rich_sel() {
                Some(Sel::Range { start, end, .. }) => end > start,
                Some(Sel::Cross { .. }) => true,
                _ => false,
            });
            with_app(|app| {
                if has_selection {
                    app.toggle_mark(mark);
                } else {
                    app.toggle_mark_pending(mark);
                }
            });
            refresh_bars();
            return;
        }
    }

    if !is_editor_target(&event) && !in_bar {
        return;
    }
    if in_bar && key == "Enter" && target.as_ref().map(|el| el.tag_name() == "BUTTON").unwrap_or(false) {
        return;
    }

    let plain = !mod_key && !event.alt_key();
    match key.as_str() {
        "Enter" if plain => {
            event.prevent_default();
            with_app(|app| app.on_enter());
        }
        "Backspace" if plain => {
            let handled = with_app(|app| app.on_backspace_pre());
            if handled {
                event.prevent_default();
            }
        }
        "Tab" if plain => {
            // Two spaces in monospace; everywhere else Tab moves focus on.
            let handled = with_app(|app| app.on_tab(shift));
            if handled {
                event.prevent_default();
            }
        }
        _ => {}
    }
}

// ---- floating bars: format menu, selection bubble, checklist, cell menu, dock ----

/// Refresh the floating UI after a formatting change or a selection change.
fn refresh_bars() {
    with_app(|app| {
        if fmt_is_open() {
            if let (Some(bar), Some(sel)) = (dom::by_id("fmt-bar"), app.rich_sel()) {
                let blocks = app.format_blocks_view();
                let block = blocks.get(sel.anchor_block().min(blocks.len().saturating_sub(1))).cloned();
                if let Some(block) = block {
                    let marks = if app.editor.rich { editor::selection_marks(&app.editor.marks, &blocks, &sel) } else { Marks::default() };
                    let html = format_bar_html(&block, &marks);
                    // Only touch the DOM when something actually changed: the
                    // bar is rebuilt on every selection change, and replacing
                    // it during mouseup detaches the button under the pointer
                    // before its click event fires.
                    if bar.inner_html() != html {
                        dom::set_html(&bar, &html);
                    }
                }
            }
        }
        bubble_refresh(app);
        check_panel_refresh(app);
        DOCK_DIRTY.with(|d| d.set(true));
    });
    dock_update();
}

fn cell_menu_cell() -> Option<(usize, usize)> {
    CELL_MENU.with(|m| *m.borrow())
}

fn cell_menu_close() {
    if CELL_MENU.with(|m| m.borrow_mut().take()).is_none() {
        return;
    }
    if let Some(menu) = dom::by_id("cell-menu") {
        let _ = menu.set_attribute("hidden", "");
        dom::set_html(&menu, "");
    }
    for el in dom::query_all(".rt-cell[data-selected]") {
        let _ = el.remove_attribute("data-selected");
    }
}

/// Show the cell's menu at `at` (mouse position), or under the cell when the
/// menu is re-placed (resize/scroll). Also marks the cell as selected.
fn cell_menu_open(block: usize, cell: usize, at: Option<(f64, f64)>) {
    CELL_MENU.with(|m| *m.borrow_mut() = Some((block, cell)));
    for el in dom::query_all(".rt-cell[data-selected]") {
        let _ = el.remove_attribute("data-selected");
    }
    let Some(menu) = dom::by_id("cell-menu") else { return };
    let cell_el = dom::query(&format!("[data-b=\"{block}\"] [data-c=\"{cell}\"]"));
    if let Some(el) = &cell_el {
        let _ = el.set_attribute("data-selected", "1");
    }
    let item = |action: &str, label: &str, danger: bool| format!(r#"<button type="button" data-cell-action="{action}"{cls}>{label}</button>"#, cls = if danger { r#" class="danger""# } else { "" });
    let html = [
        item("row-above", "Insert row above", false),
        item("row-below", "Insert row below", false),
        item("col-left", "Insert column left", false),
        item("col-right", "Insert column right", false),
        item("row-delete", "Delete row", true),
        item("col-delete", "Delete column", true),
        item("delete", "Delete table", true),
    ]
    .concat();
    dom::set_html(&menu, &html);
    let _ = menu.remove_attribute("hidden");
    let (vw, vh) = richtext::viewport();
    let (mx, my) = match at {
        Some((x, y)) => (x, y),
        None => match &cell_el {
            Some(el) => {
                let (x, y, _, h) = richtext::rect_of(el);
                (x, y + h + 4.0)
            }
            None => (40.0, 120.0),
        },
    };
    let (_, _, mw, mh) = richtext::rect_of(&menu);
    let mw = if mw > 0.0 { mw } else { 190.0 };
    let mh = if mh > 0.0 { mh } else { 280.0 };
    let left = mx.min(vw - mw - 8.0).max(8.0);
    let top = if my + mh > vh - 8.0 { (my - mh - 6.0).max(8.0) } else { my };
    let style = dom::style(&menu);
    let _ = style.set_property("left", &format!("{left:.0}px"));
    let _ = style.set_property("top", &format!("{top:.0}px"));
}

fn check_panel_close() {
    if !CHECK_OPEN.with(|o| std::mem::replace(&mut *o.borrow_mut(), false)) {
        return;
    }
    if let Some(panel) = dom::by_id("check-panel") {
        let _ = panel.set_attribute("hidden", "");
        dom::set_html(&panel, "");
    }
    DOCK_DIRTY.with(|d| d.set(true));
    dock_update();
}

fn check_panel_open() -> bool {
    CHECK_OPEN.with(|o| *o.borrow())
}

/// Fill the checklist panel from the current note.
fn check_panel_refresh(app: &AppState) {
    if !check_panel_open() {
        return;
    }
    let Some(panel) = dom::by_id("check-panel") else { return };
    let items = editor::checklist(&app.check_blocks());
    let _ = panel.remove_attribute("hidden");
    let mut html = format!(
        r#"<div class="check-head"><strong>Checklist</strong><button type="button" class="icon-btn" data-action="close-checklist" aria-label="Close checklist">{}</button></div>"#,
        icon("x", 16, "")
    );
    html.push_str(r#"<div class="check-list">"#);
    if items.is_empty() {
        html.push_str(r#"<div class="check-empty">No checklist items yet. Type “[ ] task” or pick a task list from the format menu.</div>"#);
    } else {
        for (n, item) in items.iter().enumerate() {
            let text = if item.text.trim().is_empty() { "(empty)".to_string() } else { esc(&item.text) };
            html.push_str(&format!(
                r#"<button type="button" class="check-item{cls}" data-action="toggle-check" data-idx="{n}"><span class="check-box" aria-hidden="true">{check}</span><span class="check-text">{text}</span></button>"#,
                cls = if item.done { " is-done" } else { "" },
                check = icon("check", 12, ""),
            ));
        }
    }
    html.push_str("</div>");
    if panel.inner_html() != html {
        dom::set_html(&panel, &html);
    }
    let (vw, _) = richtext::viewport();
    let top = richtext::header_bottom() + 8.0;
    let (_, _, pw, _) = richtext::rect_of(&panel);
    let pw = if pw > 0.0 { pw } else { 320.0 };
    let style = dom::style(&panel);
    let _ = style.set_property("left", &format!("{:.0}px", ((vw - pw) / 2.0).max(8.0)));
    let _ = style.set_property("top", &format!("{top:.0}px"));
}

fn check_panel_toggle() {
    if check_panel_open() {
        check_panel_close();
        return;
    }
    CHECK_OPEN.with(|o| *o.borrow_mut() = true);
    with_app(|app| {
        app.settle_pending_text();
        fmt_hide();
        check_panel_refresh(app);
        DOCK_DIRTY.with(|d| d.set(true));
    });
    dock_update();
}

// ---- format bar ---------------------------------------------------------------

/// The block types of the format menu, in the order the menu shows them.
const MENU: [(&str, &str, &str); 9] = [
    ("heading:1", "Title", "fmt-sample-title"),
    ("heading:2", "Heading", "fmt-sample-heading"),
    ("heading:3", "Subheading", "fmt-sample-subheading"),
    ("paragraph", "Body", "fmt-sample-body"),
    ("code", "Monostyled", "fmt-sample-mono"),
    ("bullet", "Bulleted List", "fmt-sample-bullet"),
    ("dashed", "Dashed List", "fmt-sample-dashed"),
    ("number", "Numbered List", "fmt-sample-number"),
    ("quote", "Block Quote", "fmt-sample-quote"),
];

fn menu_action(key: &str) -> (&'static str, Option<u8>) {
    match key {
        "heading:1" => ("heading", Some(1)),
        "heading:2" => ("heading", Some(2)),
        "heading:3" => ("heading", Some(3)),
        "paragraph" => ("paragraph", None),
        "code" => ("code", None),
        "bullet" => ("bullet", None),
        "dashed" => ("dashed", None),
        "number" => ("number", None),
        "quote" => ("quote", None),
        "insert" => ("insert", None),
        "table" => ("table", None),
        _ => ("paragraph", None),
    }
}

/// Whether `block` is already formatted as the menu entry `key`.
fn menu_active(key: &str, block: &Block) -> bool {
    match key {
        "heading:1" => matches!(block, Block::Heading { level: HeadingLevel::H1, .. }),
        "heading:2" => matches!(block, Block::Heading { level: HeadingLevel::H2, .. }),
        "heading:3" => matches!(block, Block::Heading { level: HeadingLevel::H3, .. }),
        "paragraph" => matches!(block, Block::Paragraph { .. } | Block::Insert { .. }),
        "code" => matches!(block, Block::Code { .. }),
        "bullet" => matches!(block, Block::Bullet { dashed: false, .. }),
        "dashed" => matches!(block, Block::Bullet { dashed: true, .. }),
        "number" => matches!(block, Block::Number { .. }),
        "quote" => matches!(block, Block::Quote { .. }),
        _ => false,
    }
}

fn menu_label_html(key: &str, label: &str, sample_class: &str) -> String {
    match key {
        "bullet" | "dashed" | "number" => {
            let glyph = match key {
                "bullet" => "•",
                "dashed" => "–",
                _ => "1.",
            };
            format!(r#"<span class="fmt-sample {sample_class}"><span class="fmt-glyph">{glyph}</span>{label}</span>"#)
        }
        _ => format!(r#"<span class="fmt-sample {sample_class}">{label}</span>"#),
    }
}

fn format_bar_html(block: &Block, marks: &Marks) -> String {
    let btn = |mark: &str, cls: &str, glyph: &str, title: &str| {
        let on = marks.has(mark);
        format!(
            r#"<button type="button" class="fmt-btn {cls}{on}" data-action="fmt-mark" data-mark="{mark}" aria-label="{title}" aria-pressed="{on_bool}" title="{title}">{glyph}</button>"#,
            on = if on { " is-on" } else { "" },
            on_bool = on,
        )
    };
    let row = [
        btn("b", "fmt-b", "B", "Bold"),
        btn("i", "fmt-i", "I", "Italic"),
        btn("u", "fmt-u", "U", "Underline"),
        btn("s", "fmt-s", "S", "Strikethrough"),
        r#"<span class="fmt-sep"></span>"#.to_string(),
        btn("quote", "fmt-q", "“", "Inline quote"),
        btn("code", "fmt-mono", "&lt;&gt;", "Monospace"),
        r#"<span class="fmt-dot" aria-hidden="true"></span>"#.to_string(),
    ]
    .concat();
    let mut list = String::new();
    for (key, label, sample_class) in MENU {
        if key == "quote" {
            list.push_str(r#"<div class="fmt-divider"></div>"#);
        }
        let (format, level) = menu_action(key);
        let active = menu_active(key, block);
        list.push_str(&format!(
            r#"<button type="button" class="fmt-item{act}" role="menuitemradio" aria-checked="{active}" data-action="fmt-block" data-format="{format}" data-level="{level}"><span class="fmt-tick">{tick}</span>{inner}</button>"#,
            act = if active { " is-active" } else { "" },
            level = level.map(|l| l.to_string()).unwrap_or_default(),
            tick = if active { icon("check", 15, "") } else { String::new() },
            inner = menu_label_html(key, label, sample_class),
        ));
    }
    for (format, label, icon_name) in [("insert", "Text block", "fileText"), ("table", "Table", "table")] {
        list.push_str(&format!(
            r#"<button type="button" class="fmt-item fmt-extra" role="menuitem" data-action="fmt-block" data-format="{format}" data-level=""><span class="fmt-tick"></span><span class="fmt-sample fmt-sample-insert">{icon}{label}</span></button>"#,
            icon = icon(icon_name, 15, ""),
        ));
    }
    format!(r#"<div class="fmt-row">{row}</div><div class="fmt-list" role="menu">{list}</div>"#)
}

fn fmt_is_open() -> bool {
    dom::by_id("fmt-bar").map(|b| !b.has_attribute("hidden")).unwrap_or(false)
}

fn fmt_hide() {
    let Some(bar) = dom::by_id("fmt-bar") else { return };
    if bar.has_attribute("hidden") {
        return;
    }
    let _ = bar.set_attribute("hidden", "");
    dom::body_class_remove("fmt-open");
    DOCK_DIRTY.with(|d| d.set(true));
}

/// Show or refresh the format bar for the current selection. `from_button` is
/// true when the "Aa" dock button opened it (the bar then pins itself below
/// the header); from the selection bubble it floats by the selection.
fn fmt_show(from_button: bool) {
    with_app(|app| fmt_show_in(app, from_button));
}

fn fmt_show_in(app: &mut AppState, from_button: bool) {
    app.settle_pending_text();
    let Some(bar) = dom::by_id("fmt-bar") else { return };
    let Some(sel) = app.rich_sel() else {
        fmt_hide();
        return;
    };
    let blocks = app.format_blocks_view();
    if blocks.is_empty() {
        fmt_hide();
        return;
    }
    let block = blocks.get(sel.anchor_block().min(blocks.len() - 1)).cloned().unwrap_or(Block::Paragraph { text: String::new() });
    let marks = if app.editor.rich { editor::selection_marks(&app.editor.marks, &blocks, &sel) } else { Marks::default() };
    let _ = bar.remove_attribute("hidden");
    let _ = bar.set_attribute("data-pinned", if from_button { "1" } else { "0" });
    dom::set_html(&bar, &format_bar_html(&block, &marks));
    position_format_bar(&bar, from_button);
    if from_button {
        bubble_hide();
    }
    check_panel_close();
    DOCK_DIRTY.with(|d| d.set(true));
}

/// Position the format bar: pinned below the header on the right (from the
/// dock button), otherwise floating near the selection.
fn position_format_bar(bar: &web_sys::Element, pinned: bool) {
    let (vw, vh) = richtext::viewport();
    let header = richtext::header_bottom();
    let (_, _, bw, bh) = richtext::rect_of(bar);
    let w = if bw > 0.0 { bw } else { 292.0 };
    let h = if bh > 0.0 { bh } else { 440.0 };
    let style = dom::style(bar);
    if pinned {
        let x = vw - w - 24.0;
        let y = header + 8.0;
        let _ = style.set_property("left", &format!("{:.0}px", x.max(8.0)));
        let _ = style.set_property("top", &format!("{:.0}px", y));
        let _ = style.set_property("max-height", &format!("{:.0}px", (vh - y - 16.0).max(120.0)));
        return;
    }
    let _ = style.remove_property("max-height");
    match richtext::anchor_position() {
        Some((left, top, bottom)) => {
            let x = (left - 24.0).clamp(8.0, (vw - w - 8.0).max(8.0));
            let below = bottom + 10.0;
            let y = if below + h > vh - 70.0 { (top - h - 10.0).max(header + 6.0) } else { below.max(header + 6.0) };
            let _ = style.set_property("left", &format!("{x:.0}px"));
            let _ = style.set_property("top", &format!("{y:.0}px"));
        }
        None => {
            let _ = style.set_property("left", &format!("{:.0}px", ((vw - w) / 2.0).max(8.0)));
            let _ = style.set_property("top", &format!("{:.0}px", header + 8.0));
        }
    }
}

// ---- selection bubble -------------------------------------------------------------

fn bubble_hide() {
    if let Some(bubble) = dom::by_id("sel-bubble") {
        let _ = bubble.class_list().remove_1("is-open");
    }
}

/// Show the little dark bubble under a text selection inside a formatted
/// note (Bold, Italic, and a Format button that opens the format bar), or
/// hide it.
fn bubble_refresh(app: &AppState) {
    let Some(bubble) = dom::by_id("sel-bubble") else { return };
    if app.editor.note_id.is_none()
        || richtext::root().is_none()
        || dom::window().match_media("(pointer: coarse)").ok().flatten().map(|m| m.matches()).unwrap_or(false)
    {
        bubble_hide();
        return;
    }
    // Read the live DOM selection against the blocks on screen, so selecting
    // text in a not-yet-formatted (plain) note shows the bubble too.
    let blocks = app.display_blocks();
    let show = match richtext::read_sel(&blocks) {
        Some(sel) => matches!(sel, Sel::Range { start, end, .. } if end > start),
        None => false,
    };
    if !show {
        bubble_hide();
        return;
    }
    if bubble.get_attribute("data-ready").as_deref() != Some("1") {
        dom::set_html(
            &bubble,
            &format!(
                r#"<button type="button" class="bubble-btn fmt-b" data-action="fmt-mark" data-mark="b" aria-label="Bold" title="Bold">B</button><button type="button" class="bubble-btn fmt-i" data-action="fmt-mark" data-mark="i" aria-label="Italic" title="Italic">I</button><span class="bubble-sep"></span><button type="button" class="bubble-btn" data-action="fmt-open" aria-label="More formatting" title="Formatting">{icon}<span>Format</span></button>"#,
                icon = icon("sparkles", 14, "")
            ),
        );
        let _ = bubble.set_attribute("data-ready", "1");
    }
    let _ = bubble.class_list().add_1("is-open");
    if let Some((left, _top, bottom)) = richtext::anchor_position() {
        let (vw, _) = richtext::viewport();
        let (_, _, w, _) = richtext::rect_of(&bubble);
        let w = if w > 0.0 { w } else { 150.0 };
        let style = dom::style(&bubble);
        let _ = style.set_property("left", &format!("{:.0}px", (left + 10.0 - w / 2.0).clamp(8.0, (vw - w - 8.0).max(8.0))));
        let _ = style.set_property("top", &format!("{:.0}px", bottom + 8.0));
    }
}

// ---- feature dock (the bottom pill) -------------------------------------------------

/// The bottom feature pill: text formatting, checks, table, attach.
fn dock_html(app: &AppState) -> String {
    if app.selected_note().is_none() {
        return String::new();
    }
    let checks = editor::checklist(&app.check_blocks()).len();
    let fmt_on = fmt_is_open();
    let check_on = check_panel_open();
    format!(
        r#"<button type="button" class="dock-btn dock-format{fmt}" data-action="fmt-open" aria-label="Text formatting" title="Text formatting" aria-pressed="{fmt_bool}"><span class="dock-aa">Aa</span></button>
<span class="dock-sep"></span>
<button type="button" class="dock-btn dock-check{chk}" data-action="toggle-checklist" aria-label="Checklist" title="Checklist" aria-pressed="{chk_bool}">{check_icon}<span class="dock-label">Checks</span>{count}</button>
<button type="button" class="dock-btn" data-action="insert-table" aria-label="Insert table" title="Insert table">{table_icon}<span class="dock-label">Table</span></button>
<button type="button" class="dock-btn dock-clip" data-action="attach" aria-label="Attach" title="Attach a file">{clip}<span class="dock-label">Attach</span></button>"#,
        fmt = if fmt_on { " is-active" } else { "" },
        fmt_bool = fmt_on,
        chk = if check_on { " is-active" } else { "" },
        chk_bool = check_on,
        check_icon = icon("listChecks", 18, ""),
        count = if checks > 0 { format!(r#"<span class="dock-count">{checks}</span>"#) } else { String::new() },
        table_icon = icon("table", 18, ""),
        clip = icon("paperclip", 18, ""),
    )
}

fn dock_update() {
    let Some(dock) = dom::by_id("feature-dock") else { return };
    let Some(html) = with_app_or_skip(|app| dock_html(app)) else {
        DOCK_DIRTY.with(|d| d.set(true));
        return;
    };
    if html.is_empty() {
        let _ = dock.set_attribute("hidden", "");
    } else {
        let _ = dock.remove_attribute("hidden");
    }
    if dock.inner_html() != html {
        dom::set_html(&dock, &html);
    }
}



fn bubble_refresh_with() {
    with_app(|app| bubble_refresh(app));
}

fn place_cell_menu() {
    if let Some((block, cell)) = cell_menu_cell() {
        cell_menu_open(block, cell, None);
    }
}

/// The text a copy/cut of the selection should yield: plain text of the
/// selected blocks, or the browser's own rendering inside one block.
fn selection_text(app: &AppState) -> Option<String> {
    let sel = richtext::read_sel(&app.editor.blocks)?;
    let blocks = &app.editor.blocks;
    match sel {
        Sel::Range { .. } => None,
        Sel::Cross { start_block, start, end_block, end } => {
            let mut parts = Vec::new();
            let first = editor::block_text(blocks.get(start_block)?);
            parts.push(editor::slice(first, start, editor::char_len(first)));
            for i in start_block + 1..end_block {
                parts.push(editor::block_text(&blocks[i]).to_string());
            }
            let last = block_text_safe(blocks, end_block);
            let cut = match end {
                Some(limit) => limit.min(editor::char_len(last)),
                None => editor::char_len(last),
            };
            parts.push(editor::slice(last, 0, cut));
            Some(parts.join("\n"))
        }
        Sel::Blocks { .. } => None,
    }
}

fn block_text_safe(blocks: &[Block], i: usize) -> &str {
    blocks.get(i).map(editor::block_text).unwrap_or("")
}

fn on_copy(event: Event) {
    let text = with_app(|app| {
        if app.editor.rich {
            selection_text(app)
        } else {
            None
        }
    });
    let Some(text) = text else { return };
    let clip = dom::window().navigator().clipboard();
    event.prevent_default();
    let _ = clip.write_text(&text);
}

fn on_cut(event: Event) {
    let cross = with_app(|app| {
        if app.editor.rich {
            selection_text(app).is_some()
        } else {
            false
        }
    });
    if !cross {
        return;
    }
    on_copy(event);
    with_app(|app| {
        let sel = app.rich_sel();
        if let Some(sel) = sel {
            app.delete_selection(&sel);
        }
    });
}

/// Paste as plain text: into a text block it goes through the model (so the
/// caret, marks and block type stay right); into a table cell natively.
/// Right-click inside a table cell opens that cell's menu.
fn on_contextmenu(event: Event) {
    let Some(target) = event.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
    let Some(cell) = target.closest(".rt-cell").ok().flatten() else { return };
    if cell.closest("#rt").ok().flatten().is_none() {
        return;
    }
    event.prevent_default();
    let block = cell.closest("[data-b]").ok().flatten().and_then(|b| b.get_attribute("data-b")).and_then(|v| v.parse::<usize>().ok());
    let cell_idx = cell.get_attribute("data-c").and_then(|v| v.parse::<usize>().ok());
    if let (Some(block), Some(cell_idx)) = (block, cell_idx) {
        with_app(|app| app.settle_pending_text());
        cell_menu_open(block, cell_idx, Some((event.dyn_ref::<web_sys::MouseEvent>().map(|m| m.client_x() as f64).unwrap_or(0.0), event.dyn_ref::<web_sys::MouseEvent>().map(|m| m.client_y() as f64).unwrap_or(0.0))));
    }
}

fn on_paste(event: Event) {
    let Some(target) = event.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
    if target.closest("#rt").ok().flatten().is_none() {
        return;
    }
    let Some(data) = event.dyn_ref::<web_sys::ClipboardEvent>().and_then(|e| e.clipboard_data()) else { return };
    let _ = &data;
    let text = data.get_data("text/plain").unwrap_or_default();
    event.prevent_default();
    if text.is_empty() {
        return;
    }
    with_app(|app| app.paste_text(&text));
}

impl AppState {
    /// Delete the selected text (for cut).
    fn delete_selection(&mut self, sel: &Sel) {
        self.settle_pending_text();
        let blocks_len = self.editor.blocks.len();
        match sel.clone() {
            Sel::Range { block, start, end } => {
                if matches!(self.editor.blocks.get(block), Some(Block::Table { .. })) {
                    return;
                }
                editor::replace_text(&mut self.editor.blocks, &mut self.editor.marks, &Sel::Range { block, start, end }, "");
                self.render_editor_at((block, start));
            }
            Sel::Cross { start_block, start, end_block, end } => {
                if start_block >= blocks_len || end_block >= blocks_len {
                    return;
                }
                let first = editor::slice(editor::block_text(&self.editor.blocks[start_block]), 0, start);
                let last_len = editor::char_len(editor::block_text(&self.editor.blocks[end_block]));
                let cut = match end {
                    Some(limit) => limit.min(last_len),
                    None => last_len,
                };
                let rest = editor::slice(editor::block_text(&self.editor.blocks[end_block]), cut, last_len);
                let merged = format!("{first}{rest}");
                let marks_first: Vec<Marks> = self.editor.marks.0.get(start_block).cloned().unwrap_or_default().into_iter().take(start).collect();
                let mut marks_rest: Vec<Marks> = self.editor.marks.0.get(end_block).cloned().unwrap_or_default().into_iter().skip(cut).collect();
                let mut joined = marks_first;
                joined.append(&mut marks_rest);
                editor::set_text(&mut self.editor.blocks[start_block], merged);
                self.editor.blocks.drain(start_block + 1..=end_block);
                self.editor.marks.0[start_block] = joined;
                self.editor.marks.0.drain(start_block + 1..=end_block);
                self.render_editor_at((start_block, start));
            }
            Sel::Blocks { .. } => {}
        }
        self.editor.dirty = true;
        self.update_editor_chrome();
        self.schedule_save();
    }

    /// Insert pasted plain text at the selection.
    fn paste_text(&mut self, text: &str) {
        self.settle_pending_text();
        let Some(sel) = self.rich_sel() else { return };
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if !self.editor.rich {
            return;
        }
        match sel {
            Sel::Range { block, .. } => {
                if matches!(self.editor.blocks.get(block), Some(Block::Table { .. })) {
                    return;
                }
                let mut lines = text.split('\n');
                let first = lines.next().unwrap_or("");
                let rest: Vec<&str> = lines.collect();
                editor::replace_text(&mut self.editor.blocks, &mut self.editor.marks, &sel, first);
                let mut caret = (block, match sel {
                    Sel::Range { start, .. } => start,
                    _ => 0,
                } + editor::char_len(first));
                if !rest.is_empty() {
                    // Remaining lines become paragraphs after the current block.
                    let mut inserted = Vec::new();
                    for line in &rest {
                        inserted.push(Block::Paragraph { text: line.to_string() });
                    }
                    let n = inserted.len();
                    self.editor.blocks.splice(block + 1..block + 1, inserted);
                    let blanks: Vec<Vec<Marks>> = (0..n).map(|_| Vec::new()).collect();
                    self.editor.marks.0.splice(block + 1..block + 1, blanks);
                    caret = (block + n, editor::char_len(rest.last().unwrap_or(&"")));
                }
                self.render_editor_at(caret);
            }
            _ => return,
        }
        self.editor.dirty = true;
        self.update_editor_chrome();
        self.schedule_save();
    }
}

fn on_selection_change() {
    with_app(|app| {
        if app.editor.note_id.is_none() || !app.editor.rich || richtext::root().is_none() {
            return;
        }
        let in_editor = richtext::selection_in_editor();
        if !in_editor {
            return;
        }
        app.settle_pending_text();
    });
    if fmt_is_open() {
        let pinned = dom::by_id("fmt-bar").map(|b| b.get_attribute("data-pinned") == Some("1".into())).unwrap_or(false);
        if let Some(bar) = dom::by_id("fmt-bar") {
            position_format_bar(&bar, pinned);
        }
    }
    refresh_bars();
}

fn forget_listener<F: FnMut(Event) + 'static>(target: &web_sys::EventTarget, event: &str, f: F) {
    let closure = Closure::wrap(Box::new(f) as Box<dyn FnMut(Event)>);
    let _ = target.add_event_listener_with_callback(event, closure.as_ref().unchecked_ref());
    closure.forget();
}

fn forget_listener_capture<F: FnMut(Event) + 'static>(target: &web_sys::EventTarget, event: &str, f: F) {
    let closure = Closure::wrap(Box::new(f) as Box<dyn FnMut(Event)>);
    let options = web_sys::AddEventListenerOptions::new();
    options.set_capture(true);
    let _ = target.add_event_listener_with_callback_and_add_event_listener_options(event, closure.as_ref().unchecked_ref(), &options);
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

    forget_listener(document_target, "selectionchange", |_| on_selection_change());
    forget_listener(document_target, "mouseup", |_| {
        // Defer until after the browser dispatches the click event. Rebuilding
        // a bar's contents during mouseup detaches the button under the
        // pointer, so the click never reaches it (e.g. Aa or format buttons).
        dom::set_timeout_once(refresh_bars, 0);
    });
    forget_listener(window_target, "resize", |_event: Event| {
        with_app(|app| {
            if fmt_is_open() {
                let pinned = dom::by_id("fmt-bar").map(|b| b.get_attribute("data-pinned") == Some("1".into())).unwrap_or(false);
                if let Some(bar) = dom::by_id("fmt-bar") {
                    position_format_bar(&bar, pinned);
                }
            }
            if check_panel_open() {
                check_panel_refresh(app);
            }
            place_cell_menu();
        });
        bubble_refresh_with();
    });
    forget_listener_capture(window_target, "scroll", |_event: Event| {
        if fmt_is_open() {
            let pinned = dom::by_id("fmt-bar").map(|b| b.get_attribute("data-pinned") == Some("1".into())).unwrap_or(false);
            if !pinned {
                if let Some(bar) = dom::by_id("fmt-bar") {
                    position_format_bar(&bar, false);
                }
            }
        }
    });
    forget_listener(document_target, "visibilitychange", |_| {
        if dom::document().hidden() {
            with_app(|app| app.flush_and_save());
        }
    });
    forget_listener(window_target, "pagehide", |_| {
        with_app(|app| app.flush_and_save());
    });
    // Native edits the input event cannot express (IME composition, drag and drop, cut/paste).
    forget_listener(document_target, "compositionstart", |_| {
        with_app(|app| {
            if app.editor.rich {
                app.editor.suppress_input = true;
            }
        });
    });
    forget_listener(document_target, "compositionend", |_| {
        with_app(|app| {
            if app.editor.rich {
                app.editor.suppress_input = false;
                app.reconcile_dom();
            }
        });
    });
    forget_listener(document_target, "contextmenu", on_contextmenu);
    forget_listener(document_target, "paste", on_paste);
    forget_listener(document_target, "copy", on_copy);
    forget_listener(document_target, "cut", on_cut);
    forget_listener(document_target, "mousedown", |event: Event| {
        // Clicking a bar button or menu item must not steal the editor's selection.
        if let Some(target) = event.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            if target.closest("#fmt-bar, #sel-bubble, #cell-menu, #check-panel, #feature-dock").ok().flatten().is_some() {
                event.prevent_default();
            }
        }
    });
    forget_listener(document_target, "mousedown", |event: Event| {
        if let Some(target) = event.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            let in_menus = target.closest("#fmt-bar, #cell-menu, #check-panel, #sel-bubble, #feature-dock").ok().flatten().is_some();
            if !in_menus && target.closest("#rt").ok().flatten().is_some() {
                // Clicking the text area closes the cell menu (a cell click reopens it below).
            } else if !in_menus {
                cell_menu_close();
                fmt_hide();
                check_panel_close();
            }
        }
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
            blocks: None,
            marks: None,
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
