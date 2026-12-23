.PHONY: build build-web build-server build-desktop test start share desktop clean

# Build everything: the WebAssembly app and the native binaries, including the
# single-file desktop executable (target/release/RustBook, RustBook.exe on Windows).
build: build-web build-server build-desktop

# Compile the browser app (Rust → WASM) and generate its JS glue in public/pkg/.
build-web:
	cargo build --release -p rustbook-web --target wasm32-unknown-unknown
	wasm-bindgen --target web --out-dir public/pkg --out-name rustbook_web \
		target/wasm32-unknown-unknown/release/rustbook_web.wasm

build-server:
	cargo build --release -p rustbook-server -p rustbook-share

# Single-file desktop app: embeds public/ and assets/, so it can be copied
# anywhere (for example the Desktop) and run on its own.
build-desktop: build-web
	cargo build --release -p rustbook

test:
	cargo test --workspace

start: build-web build-server
	cargo run --release -p rustbook-server

share: build-web build-server
	cargo run --release -p rustbook-share

desktop: build-web
	cargo run --release -p rustbook

clean:
	cargo clean
	rm -rf public/pkg
