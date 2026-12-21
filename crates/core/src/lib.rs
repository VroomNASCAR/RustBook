//! Shared RustBook logic: the note/space data model, the operation log that
//! keeps devices in sync, validation of incoming operations, and seeding.
//!
//! This crate is used by both the Rust HTTP server (`rustbook-server`) and the
//! browser app compiled to WebAssembly (`rustbook-web`), so the rules for what
//! a valid operation is and how it is applied exist exactly once.

pub mod migrate;
pub mod model;
pub mod ops;
pub mod seed;
pub mod time;
pub mod validate;

pub use model::{Note, Space};
pub use ops::{apply_op, apply_ops, is_id, Limits, Op, LIMITS};
pub use validate::{normalize_ops, HttpError};
