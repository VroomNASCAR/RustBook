//! RustBook browser app, compiled to WebAssembly and loaded by `index.html`.

mod app;
mod dom;
mod editor;
mod engine;
mod icons;
mod richtext;

use wasm_bindgen::prelude::*;

/// Entry point: wasm-bindgen runs this automatically once the module loads.
#[wasm_bindgen(start)]
pub fn main() -> Result<(), JsValue> {
    // Panics in the app are logged with their message so bugs are diagnosable
    // from the browser console.
    std::panic::set_hook(Box::new(|info| {
        web_sys::console::error_1(&format!("RustBook panic: {info}").into());
    }));
    app::start();
    Ok(())
}
