//! Browser app and asset bytes built into this binary. Disabled unless the
//! desktop entry points call [`crate::use_embedded_assets`], so tests and
//! source checkouts keep serving files straight from disk.

use std::sync::atomic::{AtomicBool, Ordering};

include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

static ENABLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub(crate) fn file(key: &str) -> Option<&'static [u8]> {
    if enabled() {
        bytes(key)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_index_is_embedded() {
        let data = bytes("public/index.html").expect("index embedded");
        assert!(std::str::from_utf8(data).unwrap().contains("RustBook"));
    }

    #[test]
    fn embedded_lookup_has_only_known_files() {
        assert!(bytes("public/index.html").is_some());
        assert!(bytes("public/missing.js").is_none());
        assert!(bytes("../Cargo.toml").is_none());
    }
}
