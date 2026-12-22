//! The persisted shapes: a note and the space (notebook document) holding them.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: String,
    /// Plain-text title and body, kept for older clients and exports. They are
    /// derived from `blocks` while a note is rich (see [`crate::rich`]).
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
    /// The rich document. Absent on plain-text notes, in which case the title
    /// and body above are the whole note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Vec<Block>>,
    /// Inline formatting runs, parallel to `blocks`. Absent when no text is
    /// bold, italic, underlined, struck through, monospaced or inline-quoted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marks: Option<Vec<Vec<MarkRun>>>,
}

impl Note {
    /// A plain-text note with no rich blocks.
    pub fn plain(id: impl Into<String>, title: impl Into<String>, body: impl Into<String>) -> Self {
        Note { id: id.into(), title: title.into(), body: body.into(), created_at: String::new(), updated_at: String::new(), blocks: None, marks: None }
    }
}

/// Inline character formatting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Marks {
    pub b: bool,
    pub i: bool,
    pub u: bool,
    pub s: bool,
    pub code: bool,
    pub quote: bool,
}

impl Marks {
    pub fn is_plain(&self) -> bool {
        *self == Marks::default()
    }

    pub fn has(&self, mark: &str) -> bool {
        match mark {
            "b" => self.b,
            "i" => self.i,
            "u" => self.u,
            "s" => self.s,
            "code" => self.code,
            "quote" => self.quote,
            _ => false,
        }
    }

    pub fn toggle(&mut self, mark: &str) {
        match mark {
            "b" => self.b = !self.b,
            "i" => self.i = !self.i,
            "u" => self.u = !self.u,
            "s" => self.s = !self.s,
            "code" => self.code = !self.code,
            "quote" => self.quote = !self.quote,
            _ => {}
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A run of consecutive characters with the same inline marks. The runs for
/// one block cover its whole text in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkRun {
    #[serde(default)]
    pub len: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub b: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub i: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub u: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub s: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub code: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub quote: bool,
}

impl MarkRun {
    pub fn plain(len: u32) -> Self {
        MarkRun { len, b: false, i: false, u: false, s: false, code: false, quote: false }
    }

    pub fn from_marks(len: u32, marks: Marks) -> Self {
        MarkRun { len, b: marks.b, i: marks.i, u: marks.u, s: marks.s, code: marks.code, quote: marks.quote }
    }

    pub fn marks(&self) -> Marks {
        Marks { b: self.b, i: self.i, u: self.u, s: self.s, code: self.code, quote: self.quote }
    }
}

/// A rich-text block. Line breaks inside a block are stored as `\n`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Block {
    Paragraph { #[serde(default)] text: String },
    Heading { level: HeadingLevel, #[serde(default)] text: String },
    /// One bullet item; `dashed` marks the dash-style list.
    Bullet { #[serde(default)] text: String, #[serde(default)] dashed: bool },
    /// One numbered item; `start` is its number.
    Number { #[serde(default)] text: String, #[serde(default = "one")] start: u32 },
    Quote { #[serde(default)] text: String },
    Code { #[serde(default)] text: String },
    /// A divider where the writing caret currently sits.
    Insert { #[serde(default)] text: String },
    /// A `rows × cols` table stored row-major.
    Table { rows: u32, cols: u32, #[serde(default)] cells: Vec<String> },
    /// A task-list item; `done` marks it checked.
    Todo { #[serde(default)] text: String, #[serde(default)] done: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeadingLevel {
    H1,
    H2,
    H3,
}

fn one() -> u32 {
    1
}

impl Block {
    /// Human-readable label of the block type, e.g. "Title", "Bulleted list".
    pub fn kind(&self) -> &'static str {
        match self {
            Block::Paragraph { .. } => "Body",
            Block::Heading { level: HeadingLevel::H1, .. } => "Title",
            Block::Heading { level: HeadingLevel::H2, .. } => "Heading",
            Block::Heading { level: HeadingLevel::H3, .. } => "Subheading",
            Block::Bullet { dashed: true, .. } => "Dashed list",
            Block::Bullet { dashed: false, .. } => "Bulleted list",
            Block::Number { .. } => "Numbered list",
            Block::Quote { .. } => "Block quote",
            Block::Code { .. } => "Monostyled",
            Block::Insert { .. } => "Block",
            Block::Table { .. } => "Table",
            Block::Todo { .. } => "Task",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Space {
    #[serde(default)]
    pub id: String,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub revision: u64,
    #[serde(default)]
    pub notes: Vec<Note>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    /// Fields written by older versions (or future ones) are preserved.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Space {
    pub fn note(&self, id: &str) -> Option<&Note> {
        self.notes.iter().find(|note| note.id == id)
    }

    pub fn note_mut(&mut self, id: &str) -> Option<&mut Note> {
        self.notes.iter_mut().find(|note| note.id == id)
    }
}

fn lenient_u64<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Number(number) => number.as_u64().or_else(|| number.as_f64().map(|n| n.max(0.0) as u64)).unwrap_or(0),
        Value::String(text) => text.trim().parse().unwrap_or(0),
        _ => 0,
    })
}
