#!/bin/sh
# Build the RustBook browser app (Rust → WebAssembly) into public/pkg/.
set -eu
cd "$(dirname "$0")/.."

cargo build --release -p rustbook-web --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir public/pkg --out-name rustbook_web \
  target/wasm32-unknown-unknown/release/rustbook_web.wasm
