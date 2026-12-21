.PHONY: build build-web build-server test start share clean

# Build everything: the WebAssembly app and the native binaries.
build: build-web build-server

# Compile the browser app (Rust → WASM) and generate its JS glue in public/pkg/.
build-web:
	cargo build --release -p rustbook-web --target wasm32-unknown-unknown
	wasm-bindgen --target web --out-dir public/pkg --out-name rustbook_web \
		target/wasm32-unknown-unknown/release/rustbook_web.wasm

build-server:
	cargo build --release -p rustbook-server -p rustbook-share

test:
	cargo test --workspace

start: build-web build-server
	cargo run --release -p rustbook-server

share: build-web build-server
	cargo run --release -p rustbook-share

clean:
	cargo clean
	rm -rf public/pkg
