//! Operations: the small, timestamped edits that devices exchange.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::model::{MarkRun, Note, Space};
use crate::rich;
use crate::time::{normalize, now_iso, parse_iso};

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub title: usize,
    pub note: usize,
    pub ops: usize,
}

pub const LIMITS: Limits = Limits { title: 120, note: 50_000, ops: 100 };

/// A well-formed operation, as validated by [`crate::validate::normalize_ops`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Op {
    #[serde(rename = "note.create", rename_all = "camelCase")]
    NoteCreate {
        at: String,
        note: Note,
    },
    #[serde(rename = "note.update", rename_all = "camelCase")]
    NoteUpdate {
        at: String,
        note_id: String,
        patch: Patch,
    },
    #[serde(rename = "note.delete", rename_all = "camelCase")]
    NoteDelete {
        at: String,
        note_id: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Patch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Rich blocks for the note. `Some(vec![])` clears formatting and turns the
    /// note back into plain text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Vec<crate::model::Block>>,
    /// Inline formatting runs parallel to `blocks`. `Some(vec![])` clears all
    /// inline formatting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marks: Option<Vec<Vec<MarkRun>>>,
}

impl Patch {
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.body.is_none() && self.blocks.is_none() && self.marks.is_none()
    }
}

/// Note and space ids: 6–64 characters of `[A-Za-z0-9_-]`.
pub fn is_id(value: &str) -> bool {
    (6..=64).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Typed operation from a canonical operation value.
pub fn parse_op(value: &Value) -> Option<Op> {
    serde_json::from_value(value.clone()).ok()
}

fn value_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(true)) => "true".to_string(),
        Some(Value::Bool(false)) => "false".to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Array(_)) => String::new(),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// Leniently parse a `blocks` field: an array of recognizable blocks (an empty
/// array clears formatting), or `None` when missing or malformed.
fn blocks_value(value: Option<&Value>) -> Option<Vec<crate::model::Block>> {
    let array = value?.as_array()?;
    let mut blocks = Vec::with_capacity(array.len());
    for item in array {
        blocks.push(serde_json::from_value::<crate::model::Block>(item.clone()).ok()?);
    }
    Some(rich::normalize_blocks(blocks))
}

/// Leniently parse a `marks` field: present `null` or `[]` clears inline
/// formatting, a valid array of run lists is returned, and malformed values
/// reject the operation.
fn marks_value(value: Option<&Value>) -> Result<Option<Vec<Vec<MarkRun>>>, ()> {
    match value {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(Vec::new())),
        Some(Value::Array(blocks)) => {
            let mut out = Vec::with_capacity(blocks.len());
            let mut total = 0usize;
            for block in blocks {
                let Value::Array(runs) = block else { return Err(()) };
                let mut block_runs = Vec::with_capacity(runs.len());
                for run in runs {
                    let Ok(parsed) = serde_json::from_value::<MarkRun>(run.clone()) else { return Err(()) };
                    total += 1;
                    if total > rich::MAX_MARK_RUNS {
                        return Err(());
                    }
                    block_runs.push(parsed);
                }
                out.push(block_runs);
            }
            Ok(Some(out))
        }
        Some(_) => Err(()),
    }
}

/// The timestamp an operation carries, falling back to `fallback` when it is
/// missing or unparseable (mirrors the old browser-side behaviour).
pub fn op_time(op: &Map<String, Value>, fallback: &str) -> String {
    match op.get("at") {
        Some(Value::String(raw)) if parse_iso(raw).is_some() => normalize(raw, fallback),
        _ => fallback.to_string(),
    }
}

/// Normalize a raw (already validated or untrusted) operation into canonical
/// JSON form, or `None` if it is not a recognizable operation.
pub fn canonical_op(value: &Value, fallback_at: &str) -> Option<Value> {
    let parts = value.as_object()?;
    let at = op_time(parts, fallback_at);
    match parts.get("type").and_then(Value::as_str)? {
        "note.create" => {
            let note = parts.get("note")?.as_object()?;
            let id = note.get("id").and_then(Value::as_str)?;
            if !is_id(id) {
                return None;
            }
            let title: String = value_text(note.get("title")).trim().chars().take(LIMITS.title).collect();
            let body: String = value_text(note.get("body")).chars().take(LIMITS.note).collect();
            let created_at = match note.get("createdAt") {
                Some(Value::String(raw)) if parse_iso(raw).is_some() => normalize(raw, &at),
                _ => at.clone(),
            };
            let blocks = blocks_value(note.get("blocks"));
            let marks = marks_value(note.get("marks")).ok()?;
            let marks = rich::normalize_marks(blocks.as_deref().unwrap_or(&[]), marks);
            serde_json::to_value(Op::NoteCreate {
                at,
                note: Note { id: id.to_string(), title, body, created_at, updated_at: String::new(), blocks, marks },
            })
            .ok()
        }
        "note.update" => {
            let note_id = parts.get("noteId").and_then(Value::as_str)?;
            if !is_id(note_id) {
                return None;
            }
            let patch = parts.get("patch")?.as_object()?;
            let mut clean = Patch::default();
            if let Some(title) = patch.get("title") {
                clean.title = Some(value_text(Some(title)).trim().chars().take(LIMITS.title).collect());
            }
            if let Some(body) = patch.get("body") {
                clean.body = Some(value_text(Some(body)).chars().take(LIMITS.note).collect());
            }
            if let Some(blocks) = blocks_value(patch.get("blocks")) {
                clean.blocks = Some(blocks);
            }
            let marks = marks_value(patch.get("marks")).ok()?;
            clean.marks = marks;
            if clean.is_empty() {
                return None;
            }
            serde_json::to_value(Op::NoteUpdate { at, note_id: note_id.to_string(), patch: clean }).ok()
        }
        "note.delete" => {
            let note_id = parts.get("noteId").and_then(Value::as_str)?;
            if !is_id(note_id) {
                return None;
            }
            serde_json::to_value(Op::NoteDelete { at, note_id: note_id.to_string() }).ok()
        }
        _ => None,
    }
}

/// Apply a single raw operation to `space`. Returns `true` if it changed anything.
/// Operations that are malformed or target missing notes are skipped.
pub fn apply_op(space: &mut Space, op: &Value) -> bool {
    apply_op_at(space, op, &now_iso())
}

pub fn apply_op_at(space: &mut Space, op: &Value, now: &str) -> bool {
    let Some(canonical) = canonical_op(op, now) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_value::<Op>(canonical) else {
        return false;
    };
    match parsed {
        Op::NoteCreate { at, note } => {
            if space.note(&note.id).is_some() {
                return false;
            }
            let blocks = note.blocks;
            let marks = rich::normalize_marks(blocks.as_deref().unwrap_or(&[]), note.marks);
            let mut created = Note {
                id: note.id,
                title: note.title,
                body: note.body,
                created_at: if note.created_at.is_empty() { at.clone() } else { note.created_at },
                updated_at: at.clone(),
                blocks,
                marks,
            };
            rich::sync_plain_text(&mut created);
            space.notes.insert(0, created);
            space.updated_at = at;
            true
        }
        Op::NoteUpdate { at, note_id, patch } => {
            if patch.is_empty() {
                return false;
            }
            let Some(note) = space.note_mut(&note_id) else {
                return false;
            };
            let blocks_changed = patch.blocks.is_some();
            let body_changed = patch.body.is_some();
            if let Some(title) = patch.title {
                note.title = title;
            }
            if let Some(body) = patch.body {
                note.body = body;
                // Plain-text edits (from an older client) replace rich blocks.
                if !blocks_changed {
                    note.blocks = None;
                    note.marks = None;
                }
            }
            if let Some(mut blocks) = patch.blocks {
                if blocks.is_empty() {
                    note.blocks = None;
                    note.marks = None;
                } else {
                    blocks = rich::normalize_blocks(blocks);
                    note.blocks = Some(blocks);
                    rich::sync_plain_text(note);
                }
            }
            if let Some(raw_marks) = patch.marks {
                if note.blocks.is_some() {
                    note.marks = rich::normalize_marks(note.blocks.as_deref().unwrap_or(&[]), Some(raw_marks));
                } else {
                    note.marks = None;
                }
            } else if blocks_changed || body_changed {
                // Blocks sent without marks come from a client that does not
                // store inline formatting; keep the note consistent (plain).
                note.marks = None;
            }
            note.updated_at = at.clone();
            space.updated_at = at;
            true
        }
        Op::NoteDelete { at, note_id } => {
            let before = space.notes.len();
            space.notes.retain(|note| note.id != note_id);
            if space.notes.len() == before {
                return false;
            }
            space.updated_at = at;
            true
        }
    }
}

/// Apply a batch of operations in order; returns how many changed the space.
pub fn apply_ops(space: &mut Space, ops: &[Value]) -> usize {
    let now = now_iso();
    let mut applied = 0;
    for op in ops {
        if apply_op_at(space, op, &now) {
            applied += 1;
        }
    }
    applied
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn space() -> Space {
        Space {
            id: "s".into(),
            revision: 0,
            notes: vec![],
            created_at: "2024-01-01T00:00:00.000Z".into(),
            updated_at: "2024-01-01T00:00:00.000Z".into(),
            extra: Map::new(),
        }
    }

    #[test]
    fn is_id_matches_old_rules() {
        assert!(is_id("n_testnote"));
        assert!(!is_id("n_abc"));
        assert!(!is_id("not valid"));
        assert!(!is_id("n_abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz0123456789_x"));
        assert!(is_id(&format!("n_{}", "a".repeat(62))));
        assert!(!is_id(&format!("n_{}", "a".repeat(63))));
    }

    #[test]
    fn creates_are_idempotent() {
        let mut space = space();
        let op = json!({ "type": "note.create", "at": "2024-01-02T00:00:00.000Z", "note": { "id": "n_testnote", "title": "A", "body": "Hello" } });
        assert_eq!(apply_ops(&mut space, &[op.clone()]), 1);
        assert_eq!(apply_ops(&mut space, &[op]), 0);
        assert_eq!(space.notes.len(), 1);
    }

    #[test]
    fn concurrent_updates_merge() {
        let mut space = space();
        space.notes.push(Note {
            id: "n_sharednote".into(),
            title: "A".into(),
            body: "start".into(),
            created_at: "2024-01-01T00:00:00.000Z".into(),
            updated_at: "2024-01-01T00:00:00.000Z".into(),
            blocks: None,
            marks: None,
        });
        apply_ops(&mut space, &[json!({ "type": "note.update", "noteId": "n_sharednote", "at": "2024-01-02T00:00:00.000Z", "patch": { "body": "from device one" } })]);
        apply_ops(&mut space, &[json!({ "type": "note.update", "noteId": "n_sharednote", "at": "2024-01-02T00:00:01.000Z", "patch": { "title": "B" } })]);
        assert_eq!(space.notes[0].body, "from device one");
        assert_eq!(space.notes[0].title, "B");
        assert_eq!(space.notes[0].updated_at, "2024-01-02T00:00:01.000Z");
    }

    #[test]
    fn new_notes_go_to_the_top_and_truncate() {
        let mut space = space();
        let long_title = "x".repeat(200);
        let long_body = "y".repeat(60_000);
        let op = json!({ "type": "note.create", "at": "2024-01-02T00:00:00Z", "note": { "id": "n_firstnote", "title": format!("  {long_title}  "), "body": long_body } });
        assert_eq!(apply_ops(&mut space, &[op]), 1);
        assert_eq!(space.notes[0].title.chars().count(), LIMITS.title);
        assert_eq!(space.notes[0].body.chars().count(), LIMITS.note);
        assert_eq!(space.notes[0].updated_at, "2024-01-02T00:00:00.000Z");
    }

    #[test]
    fn delete_removes_only_matching_note() {
        let mut space = space();
        for id in ["n_aaaaaa", "n_bbbbbb"] {
            apply_ops(&mut space, &[json!({ "type": "note.create", "at": "2024-01-02T00:00:00Z", "note": { "id": id, "title": "", "body": "" } })]);
        }
        assert_eq!(apply_ops(&mut space, &[json!({ "type": "note.delete", "noteId": "n_aaaaaa" })]), 1);
        assert_eq!(space.notes.len(), 1);
        assert_eq!(space.notes[0].id, "n_bbbbbb");
        assert_eq!(apply_ops(&mut space, &[json!({ "type": "note.delete", "noteId": "n_aaaaaa" })]), 0);
    }

    #[test]
    fn inline_marks_are_applied_and_cleared() {
        let mut space = space();
        apply_ops(&mut space, &[json!({ "type": "note.create", "at": "2024-01-02T00:00:00Z", "note": { "id": "n_marknote", "title": "", "body": "old" } })]);
        let update = json!({ "type": "note.update", "noteId": "n_marknote", "at": "2024-01-02T00:00:01Z", "patch": {
            "blocks": [{ "type": "paragraph", "text": "hello world" }],
            "marks": [[{ "len": 5, "i": true }, { "len": 6, "s": true }]],
        } });
        assert_eq!(apply_ops(&mut space, &[update]), 1);
        let marks = space.notes[0].marks.as_ref().unwrap();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0][0].len, 5);
        assert!(marks[0][0].i);
        assert!(marks[0][1].s);

        // Updating marks alone keeps the blocks.
        let marks_only = json!({ "type": "note.update", "noteId": "n_marknote", "at": "2024-01-02T00:00:02Z", "patch": {
            "marks": [[{ "len": 5, "b": true }, { "len": 6, "u": true, "s": true }]],
        } });
        assert_eq!(apply_ops(&mut space, &[marks_only]), 1);
        let marks = space.notes[0].marks.as_ref().unwrap();
        assert!(marks[0][0].b && !marks[0][0].i);
        assert!(marks[0][1].u && marks[0][1].s);

        // A legacy blocks update without marks clears inline formatting.
        let legacy = json!({ "type": "note.update", "noteId": "n_marknote", "at": "2024-01-02T00:00:03Z", "patch": {
            "blocks": [{ "type": "paragraph", "text": "hello world" }],
        } });
        assert_eq!(apply_ops(&mut space, &[legacy]), 1);
        assert!(space.notes[0].marks.is_none());
    }

    #[test]
    fn rich_blocks_update_the_derived_plain_text() {
        let mut space = space();
        apply_ops(&mut space, &[json!({ "type": "note.create", "at": "2024-01-02T00:00:00Z", "note": { "id": "n_richnote", "title": "", "body": "old" } })]);
        let update = json!({ "type": "note.update", "noteId": "n_richnote", "at": "2024-01-02T00:00:01Z", "patch": {
            "blocks": [
                { "type": "heading", "level": "h1", "text": "Trip" },
                { "type": "paragraph", "text": "Packing" },
                { "type": "todo", "text": "Passport", "done": true },
            ]
        } });
        assert_eq!(apply_ops(&mut space, &[update]), 1);
        let note = &space.notes[0];
        assert_eq!(note.title, "Trip");
        assert_eq!(note.body, "Packing\n\n☑ Passport");
        assert_eq!(note.blocks.as_ref().map(Vec::len), Some(3));

        // A plain-text edit from an older client takes over.
        apply_ops(&mut space, &[json!({ "type": "note.update", "noteId": "n_richnote", "patch": { "body": "plain again" } })]);
        assert_eq!(space.notes[0].body, "plain again");
        assert!(space.notes[0].blocks.is_none());

        // An empty block list also clears formatting without touching the text.
        apply_ops(&mut space, &[json!({ "type": "note.update", "noteId": "n_richnote", "patch": { "blocks": [ { "type": "paragraph", "text": "x" } ] } })]);
        apply_ops(&mut space, &[json!({ "type": "note.update", "noteId": "n_richnote", "patch": { "blocks": [] } })]);
        assert!(space.notes[0].blocks.is_none());
        assert_eq!(space.notes[0].title, "x");

        // Malformed blocks are ignored rather than applied.
        assert_eq!(apply_ops(&mut space, &[json!({ "type": "note.update", "noteId": "n_richnote", "patch": { "blocks": [{ "type": "bogus" }] } })]), 0);
    }

    #[test]
    fn junk_operations_are_ignored() {
        let mut space = space();
        let ops = vec![json!(null), json!("x"), json!({ "type": 5 }), json!({ "type": "note.explode" }), json!({ "type": "note.update", "noteId": "n_missing", "patch": { "body": "x" } }), json!({ "type": "note.update", "noteId": "n_aaaaaa", "patch": {} })];
        assert_eq!(apply_ops(&mut space, &ops), 0);
    }

    #[test]
    fn stringify_matches_javascript() {
        assert_eq!(value_text(Some(&json!(42))), "42");
        assert_eq!(value_text(Some(&json!(true))), "true");
        assert_eq!(value_text(Some(&json!({}))), "[object Object]");
        assert_eq!(value_text(None), "");
    }
}
