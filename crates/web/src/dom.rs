//! Thin helpers over the browser DOM and Web APIs.

use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Document, Element, Headers, HtmlElement, Request, RequestCache, RequestInit, Response, Window};

use rustbook_core::time::parse_iso;

pub fn window() -> Window {
    web_sys::window().expect("a browser window")
}

pub fn document() -> Document {
    window().document().expect("a document")
}

/// HTML-escape text so note content can never inject markup.
pub fn esc(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

pub fn query(selector: &str) -> Option<Element> {
    document().query_selector(selector).ok().flatten()
}

pub fn query_all(selector: &str) -> Vec<Element> {
    let mut result = Vec::new();
    if let Ok(list) = document().query_selector_all(selector) {
        for index in 0..list.length() {
            if let Some(node) = list.item(index) {
                if let Ok(element) = node.dyn_into::<Element>() {
                    result.push(element);
                }
            }
        }
    }
    result
}

pub fn by_id(id: &str) -> Option<Element> {
    document().get_element_by_id(id)
}

pub fn set_html(element: &Element, html: &str) {
    element.set_inner_html(html);
}

pub fn body_class_toggle(class: &str, on: bool) {
    if let Some(body) = document().body() {
        let _ = body.class_list().toggle_with_force(class, on);
    }
}

pub fn body_class_add(class: &str) {
    if let Some(body) = document().body() {
        let _ = body.class_list().add_1(class);
    }
}

pub fn body_class_remove(class: &str) {
    if let Some(body) = document().body() {
        let _ = body.class_list().remove_1(class);
    }
}

pub fn focus_selector(selector: &str) {
    if let Some(element) = query(selector) {
        if let Some(html) = element.dyn_ref::<HtmlElement>() {
            let _ = html.focus();
        }
    }
}

pub fn is_active(element: &Element) -> bool {
    document()
        .active_element()
        .map(|active| active.is_same_node(Some(element)))
        .unwrap_or(false)
}

// ---- localStorage ---------------------------------------------------------

pub fn storage_get(key: &str) -> Option<String> {
    window().local_storage().ok().flatten()?.get_item(key).ok().flatten()
}

pub fn storage_set(key: &str, value: &str) {
    if let Some(storage) = window().local_storage().ok().flatten() {
        let _ = storage.set_item(key, value);
    }
}

pub fn storage_remove(key: &str) {
    if let Some(storage) = window().local_storage().ok().flatten() {
        let _ = storage.remove_item(key);
    }
}

pub fn read_json(key: &str) -> Option<serde_json::Value> {
    let raw = storage_get(key)?;
    serde_json::from_str(&raw).ok()
}

pub fn write_json(key: &str, value: Option<&serde_json::Value>) {
    match value {
        Some(value) => storage_set(key, &serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())),
        None => storage_remove(key),
    }
}

// ---- timers ---------------------------------------------------------------

/// Run `f` once after `ms` milliseconds. Returns the timer handle.
pub fn set_timeout_once<F: FnOnce() + 'static>(f: F, ms: i32) -> i32 {
    let js = Closure::once_into_js(f);
    let func: js_sys::Function = js.unchecked_into();
    window().set_timeout_with_callback_and_timeout_and_arguments_0(&func, ms).unwrap_or(0)
}

pub fn clear_timeout(handle: i32) {
    window().clear_timeout_with_handle(handle);
}

pub fn date_now_ms() -> f64 {
    js_sys::Date::now()
}

// ---- date formatting ------------------------------------------------------

fn options(pairs: &[(&str, JsValue)]) -> JsValue {
    let object = js_sys::Object::new();
    for (key, value) in pairs {
        let _ = js_sys::Reflect::set(&object, &JsValue::from_str(key), value);
    }
    object.into()
}

fn text_option(value: &str) -> JsValue {
    JsValue::from_str(value)
}

fn locale_call(date: &js_sys::Date, method: &str, options: &JsValue) -> Option<String> {
    let function = js_sys::Reflect::get(date.as_ref(), &JsValue::from_str(method)).ok()?.dyn_into::<js_sys::Function>().ok()?;
    let result = function.call2(date.as_ref(), &JsValue::UNDEFINED, options).ok()?;
    result.as_string()
}

fn timestamp_ms(iso: &str) -> Option<f64> {
    parse_iso(iso).map(|at| at.unix_timestamp_nanos() as f64 / 1_000_000.0)
}

/// "just now", "5m ago", "3h ago", a weekday, or a short date.
pub fn time_ago(iso: &str) -> String {
    let Some(then) = timestamp_ms(iso) else {
        return String::new();
    };
    let diff = date_now_ms() - then;
    if diff < 60.0 * 1000.0 {
        return "just now".to_string();
    }
    if diff < 60.0 * 60.0 * 1000.0 {
        return format!("{}m ago", (diff / 60_000.0).floor() as i64);
    }
    if diff < 24.0 * 60.0 * 60.0 * 1000.0 {
        return format!("{}h ago", (diff / 3_600_000.0).floor() as i64);
    }
    let date = js_sys::Date::new(&JsValue::from_f64(then));
    let now = js_sys::Date::new_0();
    if diff < 7.0 * 24.0 * 60.0 * 60.0 * 1000.0 {
        let opts = options(&[("weekday", text_option("long"))]);
        return locale_call(&date, "toLocaleDateString", &opts).unwrap_or_default();
    }
    let same_year = date.get_full_year() == now.get_full_year();
    let opts = if same_year {
        options(&[("month", text_option("short")), ("day", text_option("numeric"))])
    } else {
        options(&[("month", text_option("short")), ("day", text_option("numeric")), ("year", text_option("numeric"))])
    };
    locale_call(&date, "toLocaleDateString", &opts).unwrap_or_default()
}

/// Milliseconds since the epoch for sorting; NaN when unparseable, matching
/// `Date.parse`'s falsy NaN in the old sort comparator.
pub fn sort_time(iso: &str) -> f64 {
    timestamp_ms(iso).unwrap_or(f64::NAN)
}

// ---- fetch ----------------------------------------------------------------

pub struct FetchResponse {
    pub status: u16,
    pub ok: bool,
    pub text: String,
}

/// `fetch()` with an optional JSON body, `cache: 'no-store'` and a timeout.
pub async fn fetch(
    url: &str,
    method: &str,
    content_type: Option<&str>,
    body: Option<String>,
    no_store: bool,
    timeout_ms: Option<u32>,
) -> Result<FetchResponse, JsValue> {
    let init = RequestInit::new();
    init.set_method(method);
    if let Some(content_type) = content_type {
        let headers = Headers::new()?;
        headers.set("Content-Type", content_type)?;
        init.set_headers(headers.as_ref());
    }
    if let Some(body) = body {
        init.set_body(&JsValue::from_str(&body));
    }
    if no_store {
        init.set_cache(RequestCache::NoStore);
    }
    let signal = timeout_ms.map(web_sys::AbortSignal::timeout_with_u32);
    if let Some(signal) = &signal {
        init.set_signal(Some(signal));
    }
    let request = Request::new_with_str_and_init(url, &init)?;
    let promise = window().fetch_with_request(&request);
    let response: Response = JsFuture::from(promise).await?.dyn_into()?;
    let status = response.status();
    let ok = response.ok();
    let text = JsFuture::from(response.text()?).await?.as_string().unwrap_or_default();
    Ok(FetchResponse { status, ok, text })
}

/// Whether a rejected fetch failed because its timeout signal aborted.
pub fn is_abort_error(error: &JsValue) -> bool {
    js_sys::Reflect::get(error, &JsValue::from_str("name"))
        .ok()
        .and_then(|name| name.as_string())
        .map(|name| name == "AbortError")
        .unwrap_or(false)
}

pub fn encode_component(value: &str) -> String {
    js_sys::encode_uri_component(value).into()
}

/// Inline style of an element (elements styled here are always HTML elements;
/// unknown ones get a throwaway declaration).
pub fn style(el: &Element) -> web_sys::CssStyleDeclaration {
    match el.dyn_ref::<HtmlElement>() {
        Some(html) => html.style(),
        None => document().body().map(|b| b.style()).expect("a body"),
    }
}


