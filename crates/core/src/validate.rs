//! Validation of incoming operations before they touch a notebook.

use serde_json::{Map, Value};

use crate::model::{Block, MarkRun, Note};
use crate::ops::{is_id, Op, Patch, LIMITS};
use crate::rich;
use crate::time::{format_iso, parse_iso};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpError {
    pub status: u16,
    pub message: String,
}

impl HttpError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        HttpError { status, message: message.into() }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        HttpError::new(400, message)
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpError {}

/// Validate a timestamp field. Missing, null or empty values fall back to
/// `fallback`; anything unparseable is rejected.
fn timestamp(value: Option<&Value>, fallback: Option<&str>) -> Result<String, HttpError> {
    const INVALID: &str = "A timestamp was invalid.";
    match value {
        None | Some(Value::Null) => fallback.map(str::to_string).ok_or_else(|| HttpError::bad_request(INVALID)),
        Some(Value::String(raw)) if raw.is_empty() => {
            fallback.map(str::to_string).ok_or_else(|| HttpError::bad_request(INVALID))
        }
        Some(Value::String(raw)) => parse_iso(raw).map(format_iso).ok_or_else(|| HttpError::bad_request(INVALID)),
        Some(_) => Err(HttpError::bad_request(INVALID)),
    }
}

fn field_text(value: &Value, field: &str, max: usize) -> Result<String, HttpError> {
    let Value::String(text) = value else {
        return Err(HttpError::bad_request(format!("{field} must be text.")));
    };
    if text.chars().count() > max {
        return Err(HttpError::bad_request(format!("{field} is too long (max {max}).")));
    }
    Ok(text.clone())
}

fn optional_text(object: &Map<String, Value>, key: &str) -> Value {
    object.get(key).cloned().unwrap_or(Value::String(String::new()))
}

/// Validate a `blocks` field. Missing is `None`; `null` or an empty array
/// clears formatting; anything else must be a well-formed block list.
fn validate_blocks(value: Option<&Value>) -> Result<Option<Vec<Block>>, HttpError> {
    let Some(value) = value else { return Ok(None) };
    let Value::Array(items) = value else {
        return Err(HttpError::bad_request("Note blocks must be a list."));
    };
    if items.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let cap = rich::MAX_BLOCKS.min(LIMITS.note / 5);
    if items.len() > cap {
        return Err(HttpError::bad_request(format!("Note has too many blocks (max {cap}).")));
    }
    let mut blocks = Vec::with_capacity(items.len());
    for item in items {
        let Ok(block) = serde_json::from_value::<Block>(item.clone()) else {
            return Err(HttpError::bad_request("A note block is invalid."));
        };
        blocks.push(block);
    }
    Ok(Some(rich::normalize_blocks(blocks)))
}

/// Validate an optional `marks` field. Missing is `None`; `null` or an empty
/// array clears inline formatting; otherwise it must be one list of run lists.
fn validate_marks(value: Option<&Value>) -> Result<Option<Vec<Vec<MarkRun>>>, HttpError> {
    let Some(value) = value else { return Ok(None) };
    if value.is_null() {
        return Ok(Some(Vec::new()));
    }
    let Value::Array(block_list) = value else {
        return Err(HttpError::bad_request("Note marks must be a list."));
    };
    if block_list.len() > rich::MAX_BLOCKS {
        return Err(HttpError::bad_request("Note marks are invalid."));
    }
    let mut out = Vec::with_capacity(block_list.len());
    let mut total_runs = 0usize;
    for block in block_list {
        let Value::Array(run_list) = block else {
            return Err(HttpError::bad_request("Note marks are invalid."));
        };
        let mut runs = Vec::with_capacity(run_list.len());
        for run in run_list {
            let Ok(parsed) = serde_json::from_value::<MarkRun>(run.clone()) else {
                return Err(HttpError::bad_request("Note marks are invalid."));
            };
            total_runs += 1;
            if total_runs > rich::MAX_MARK_RUNS {
                return Err(HttpError::bad_request(format!(
                    "Note has too many formatting runs (max {}).",
                    rich::MAX_MARK_RUNS
                )));
            }
            runs.push(parsed);
        }
        out.push(runs);
    }
    Ok(Some(out))
}

/// Validate a request body (an array of operations, or `{ ops: [...] }`) and
/// return the canonical operations to apply.
pub fn normalize_ops(input: &Value, now: &str) -> Result<Vec<Op>, HttpError> {
    let ops = match input {
        Value::Array(items) => items,
        Value::Object(map) => match map.get("ops") {
            Some(Value::Array(items)) => items,
            _ => return Err(HttpError::bad_request("Expected an array of operations.")),
        },
        _ => return Err(HttpError::bad_request("Expected an array of operations.")),
    };
    if ops.len() > LIMITS.ops {
        return Err(HttpError::bad_request(format!("Too many operations at once (max {}).", LIMITS.ops)));
    }

    ops.iter().enumerate().map(|(index, op)| normalize_op(op, index, now)).collect()
}

fn normalize_op(op: &Value, index: usize, now: &str) -> Result<Op, HttpError> {
    let Value::Object(parts) = op else {
        return Err(HttpError::bad_request(format!("Operation {} is invalid.", index + 1)));
    };
    let at = timestamp(parts.get("at"), Some(now))?;

    match parts.get("type").and_then(Value::as_str) {
        Some("note.create") => {
            let Some(Value::Object(note)) = parts.get("note") else {
                return Err(HttpError::bad_request("note.create needs a note."));
            };
            let id = note.get("id").and_then(Value::as_str).filter(|id| is_id(id));
            let Some(id) = id else {
                return Err(HttpError::bad_request("Note id is invalid."));
            };
            let title = field_text(&optional_text(note, "title"), "Note title", LIMITS.title)?;
            let body = field_text(&optional_text(note, "body"), "Note", LIMITS.note)?;
            let created_at = timestamp(note.get("createdAt"), Some(&at))?;
            let blocks = validate_blocks(note.get("blocks"))?;
            let marks = validate_marks(note.get("marks"))?;
            let marks = rich::normalize_marks(blocks.as_deref().unwrap_or(&[]), marks);
            Ok(Op::NoteCreate {
                at,
                note: Note {
                    id: id.to_string(),
                    title: title.trim().to_string(),
                    body,
                    created_at,
                    updated_at: String::new(),
                    blocks,
                    marks,
                },
            })
        }
        Some("note.update") => {
            let note_id = parts.get("noteId").and_then(Value::as_str).filter(|id| is_id(id));
            let Some(note_id) = note_id else {
                return Err(HttpError::bad_request("Note id is invalid."));
            };
            let Some(Value::Object(patch)) = parts.get("patch") else {
                return Err(HttpError::bad_request("note.update needs a patch."));
            };
            let mut clean = Patch::default();
            if let Some(title) = patch.get("title") {
                clean.title = Some(field_text(title, "Note title", LIMITS.title)?.trim().to_string());
            }
            if let Some(body) = patch.get("body") {
                clean.body = Some(field_text(body, "Note", LIMITS.note)?);
            }
            clean.blocks = validate_blocks(patch.get("blocks"))?;
            clean.marks = validate_marks(patch.get("marks"))?;
            if clean.is_empty() {
                return Err(HttpError::bad_request("note.update changed nothing."));
            }
            Ok(Op::NoteUpdate { at, note_id: note_id.to_string(), patch: clean })
        }
        Some("note.delete") => {
            let note_id = parts.get("noteId").and_then(Value::as_str).filter(|id| is_id(id));
            let Some(note_id) = note_id else {
                return Err(HttpError::bad_request("Note id is invalid."));
            };
            Ok(Op::NoteDelete { at, note_id: note_id.to_string() })
        }
        other => Err(HttpError::bad_request(format!("Unknown operation type: {}", other.unwrap_or("")))),
    }
}

/// Serialize validated operations the way the server broadcasts them.
pub fn ops_to_values(ops: &[Op]) -> Vec<Value> {
    ops.iter().filter_map(|op| serde_json::to_value(op).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: &str = "2025-01-01T00:00:00.000Z";

    #[test]
    fn accepts_wrapped_and_bare_arrays() {
        let op = json!({ "type": "note.delete", "noteId": "n_abcdef" });
        assert_eq!(normalize_ops(&json!([op]), NOW).unwrap().len(), 1);
        assert_eq!(normalize_ops(&json!({ "ops": [op] }), NOW).unwrap().len(), 1);
        assert!(normalize_ops(&json!({}), NOW).is_err());
        assert!(normalize_ops(&json!("nope"), NOW).is_err());
    }

    #[test]
    fn caps_operation_count() {
        let ops: Vec<Value> = (0..101).map(|_| json!({ "type": "note.delete", "noteId": "n_abcdef" })).collect();
        let err = normalize_ops(&json!(ops), NOW).unwrap_err();
        assert_eq!(err.message, "Too many operations at once (max 100).");
    }

    #[test]
    fn rejects_invalid_operations() {
        let cases = [
            (json!([1]), "Operation 1 is invalid."),
            (json!([{ "type": "note.update", "noteId": "not valid", "patch": { "body": "x" } }]), "Note id is invalid."),
            (json!([{ "type": "note.update", "noteId": "n_abcdef", "patch": {} }]), "note.update changed nothing."),
            (json!([{ "type": "note.create", "note": { "id": "n_abcdef", "title": 42 } }]), "Note title must be text."),
            (json!([{ "type": "note.create", "note": { "id": "n_abcdef", "title": "x".repeat(121) } }]), "Note title is too long (max 120)."),
            (json!([{ "type": "note.wat", "noteId": "n_abcdef" }]), "Unknown operation type: note.wat"),
            (json!([{ "type": "note.delete", "noteId": "n_abcdef", "at": "yesterday" }]), "A timestamp was invalid."),
            (json!([{ "type": "note.update", "noteId": "n_abcdef", "patch": { "blocks": "x" } }]), "Note blocks must be a list."),
            (json!([{ "type": "note.update", "noteId": "n_abcdef", "patch": { "blocks": [{ "type": "bogus" }] } }]), "A note block is invalid."),
            (json!([{ "type": "note.update", "noteId": "n_abcdef", "patch": { "blocks": [{ "type": "table", "rows": 2 }] } }]), "A note block is invalid."),
        ];
        for (input, message) in cases {
            let err = normalize_ops(&input, NOW).unwrap_err();
            assert_eq!(err.status, 400);
            assert_eq!(err.message, message);
        }
    }

    #[test]
    fn accepts_blocks() {
        let ops = normalize_ops(
            &json!([{ "type": "note.update", "noteId": "n_abcdef", "patch": { "blocks": [
                { "type": "heading", "level": "h2", "text": "Hi" },
                { "type": "table", "rows": 1, "cols": 2, "cells": ["a"] },
            ] } }]),
            NOW,
        )
        .unwrap();
        match &ops[0] {
            Op::NoteUpdate { patch, .. } => {
                let blocks = patch.blocks.as_ref().unwrap();
                assert_eq!(blocks.len(), 2);
                assert_eq!(blocks[1], Block::Table { rows: 1, cols: 2, cells: vec!["a".into(), String::new()] });
            }
            other => panic!("unexpected {other:?}"),
        }
        let cleared = normalize_ops(&json!([{ "type": "note.update", "noteId": "n_abcdef", "patch": { "blocks": [] } }]), NOW).unwrap();
        assert!(matches!(&cleared[0], Op::NoteUpdate { patch, .. } if patch.blocks == Some(vec![])));
    }

    #[test]
    fn accepts_and_validates_marks() {
        let ops = normalize_ops(
            &json!([{ "type": "note.update", "noteId": "n_abcdef", "patch": {
                "blocks": [{ "type": "paragraph", "text": "hello" }],
                "marks": [[{ "len": 2, "b": true }, { "len": 3, "i": true }]],
            } }]),
            NOW,
        )
        .unwrap();
        match &ops[0] {
            Op::NoteUpdate { patch, .. } => {
                let marks = patch.marks.as_ref().unwrap();
                assert_eq!(marks.len(), 1);
                assert_eq!(marks[0][0], MarkRun { len: 2, b: true, i: false, u: false, s: false, code: false, quote: false });
                assert_eq!(marks[0][1].len, 3);
                assert!(marks[0][1].i);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(normalize_ops(&json!([{ "type": "note.update", "noteId": "n_abcdef", "patch": { "marks": "x" } }]), NOW).is_err());
        assert!(normalize_ops(&json!([{ "type": "note.update", "noteId": "n_abcdef", "patch": { "marks": [[{ "len": "x" }]] } }]), NOW).is_err());
        let cleared = normalize_ops(&json!([{ "type": "note.update", "noteId": "n_abcdef", "patch": { "marks": [] } }]), NOW).unwrap();
        assert!(matches!(&cleared[0], Op::NoteUpdate { patch, .. } if patch.marks == Some(vec![])));
    }

    #[test]
    fn normalizes_fields() {
        let ops = normalize_ops(
            &json!([{ "type": "note.create", "note": { "id": "n_abcdef", "title": "  Hi  " }, "at": "2024-01-02T03:04:05Z" }]),
            NOW,
        )
        .unwrap();
        match &ops[0] {
            Op::NoteCreate { at, note } => {
                assert_eq!(at, "2024-01-02T03:04:05.000Z");
                assert_eq!(note.title, "Hi");
                assert_eq!(note.body, "");
                assert_eq!(note.created_at, "2024-01-02T03:04:05.000Z");
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
