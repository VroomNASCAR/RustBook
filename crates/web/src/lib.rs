//! RustBook browser app, compiled to WebAssembly and loaded by `index.html`.

mod app;
mod dom;
mod engine;
mod icons;

use wasm_bindgen::prelude::*;

/// Entry point: wasm-bindgen runs this automatically once the module loads.
#[wasm_bindgen(start)]
pub fn main() -> Result<(), JsValue> {
    app::start();
    Ok(())
}
