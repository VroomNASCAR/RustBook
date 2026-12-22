//! Reads old notebook files. Version 1 stored notes as `projects` with
//! `ideas`; those are converted into plain notes on load.

use serde_json::{json, Map, Value};

use crate::model::{Note, Space};
use crate::time::{now_iso, parse_iso};

/// Parse a stored notebook file's text, migrating old shapes if needed.
pub fn parse_space(raw: &str) -> Result<Space, serde_json::Error> {
    let value: Value = serde_json::from_str(raw)?;
    if !value.is_object() {
        return Err(serde::de::Error::custom("Notebook file is not an object."));
    }
    serde_json::from_value(migrate_space(value))
}

/// Convert the version-1 `projects`/`ideas` shape into `notes`.
pub fn migrate_space(mut value: Value) -> Value {
    let Some(object) = value.as_object_mut() else {
        return value;
    };
    if object.get("notes").map(Value::is_array).unwrap_or(false) {
        return value;
    }
    let now = now_iso();
    let created_default = object.get("createdAt").and_then(Value::as_str).unwrap_or(&now).to_string();
    let updated_default = object.get("updatedAt").and_then(Value::as_str).unwrap_or(&now).to_string();
    let projects = object.get("projects").and_then(Value::as_array).cloned().unwrap_or_default();

    let notes: Vec<Note> = projects
        .iter()
        .enumerate()
        .map(|(index, project)| {
            let project = project.as_object().cloned().unwrap_or_else(Map::new);
            let text = |key: &str| project.get(key).and_then(Value::as_str).map(str::to_string);
            let mut lines: Vec<String> = Vec::new();
            if let Some(summary) = text("summary").filter(|s| !s.is_empty()) {
                lines.push(summary);
                lines.push(String::new());
            }
            if let Some(ideas) = project.get("ideas").and_then(Value::as_array) {
                for idea in ideas {
                    let Some(idea) = idea.as_object() else { continue };
                    let pinned = idea.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                    let body = idea.get("text").and_then(Value::as_str).unwrap_or("");
                    lines.push(format!("- {}{}", if pinned { "[Pinned] " } else { "" }, body));
                }
            }
            let stamp = |key: &str, fallback: &str| -> String {
                match project.get(key) {
                    Some(Value::String(raw)) if parse_iso(raw).is_some() => raw.clone(),
                    _ => fallback.to_string(),
                }
            };
            Note {
                id: text("id").unwrap_or_else(|| format!("n_migrated{index}")),
                title: text("title").unwrap_or_else(|| "Untitled note".to_string()),
                body: lines.join("\n").trim().to_string(),
                created_at: stamp("createdAt", &created_default),
                updated_at: stamp("updatedAt", &updated_default),
                blocks: None,
                marks: None,
            }
        })
        .collect();

    object.insert("notes".into(), serde_json::to_value(notes).unwrap_or_else(|_| json!([])));
    object.remove("projects");
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_projects_into_notes() {
        let raw = r#"{
            "id": "space123456",
            "revision": 3,
            "createdAt": "2024-01-01T00:00:00.000Z",
            "updatedAt": "2024-01-02T00:00:00.000Z",
            "projects": [
                { "id": "n_oldnote", "title": "Garden", "summary": "Plan", "ideas": [ { "text": "seeds", "pinned": true }, { "text": "soil" } ] }
            ]
        }"#;
        let space = parse_space(raw).unwrap();
        assert_eq!(space.id, "space123456");
        assert_eq!(space.revision, 3);
        assert!(!space.extra.contains_key("projects"));
        assert_eq!(space.notes.len(), 1);
        let note = &space.notes[0];
        assert_eq!(note.id, "n_oldnote");
        assert_eq!(note.title, "Garden");
        assert_eq!(note.body, "Plan\n\n- [Pinned] seeds\n- soil");
        assert_eq!(note.created_at, "2024-01-01T00:00:00.000Z");
    }

    #[test]
    fn keeps_current_shape_untouched() {
        let space = parse_space(r#"{"id":"space123456","revision":1,"notes":[],"createdAt":"a","updatedAt":"b"}"#).unwrap();
        assert_eq!(space.revision, 1);
        assert!(space.notes.is_empty());
    }
}
