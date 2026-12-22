//! Helpers for rich notes: normalizing blocks, deriving the plain title/body
//! from them (for older clients and previews), and turning an old plain-text
//! note into blocks the first time it is edited with formatting.

use crate::model::{Block, HeadingLevel, Note};
use crate::ops::LIMITS;

/// Upper bound on blocks in one note, to keep a note within the size limits.
pub const MAX_BLOCKS: usize = 2_000;
/// Upper bound on a table's rows or columns.
pub const MAX_TABLE_SIDE: u32 = 50;

/// Coerce blocks to their canonical form. Each block costs at least five
/// characters of its plain-text rendering, so the block count is capped by
/// [`LIMITS::note`].
pub fn normalize_blocks(mut blocks: Vec<Block>) -> Vec<Block> {
    let cap = (LIMITS.note / 5).min(MAX_BLOCKS);
    blocks.truncate(cap);
    for block in &mut blocks {
        match block {
            Block::Paragraph { text }
            | Block::Bullet { text, .. }
            | Block::Number { text, .. }
            | Block::Quote { text }
            | Block::Code { text }
            | Block::Insert { text }
            | Block::Todo { text, .. } => normalize_breaks(text),
            Block::Heading { text, .. } => normalize_breaks(text),
            Block::Table { rows, cols, cells } => {
                *rows = (*rows).clamp(1, MAX_TABLE_SIDE);
                *cols = (*cols).clamp(1, MAX_TABLE_SIDE);
                let len = (*rows * *cols) as usize;
                cells.resize(len, String::new());
                cells.truncate(len);
                for cell in cells.iter_mut() {
                    normalize_breaks(cell);
                }
            }
        }
    }
    blocks
}

/// Collapse `\r\n` / `\r` to `\n`.
fn normalize_breaks(text: &mut String) {
    if text.contains('\r') {
        *text = text.replace("\r\n", "\n").replace('\r', "\n");
    }
}

/// The plain-text title of a rich note: the text of its first block, trimmed.
pub fn derived_title(blocks: &[Block]) -> String {
    let text = blocks.first().map(block_text).unwrap_or_default();
    text.split('\n').next().unwrap_or("").trim().chars().take(LIMITS.title).collect()
}

/// The plain-text body of a rich note, the way plain titles and bodies sit
/// together: (title, body) is the blocks' lines, with the first line as the
/// title and the rest as the body.
pub fn derive_text(blocks: &[Block]) -> (String, String) {
    let lines = block_lines(blocks);
    let (first, rest): (String, &[String]) = match lines.split_first() {
        Some((first, rest)) => (first.clone(), rest),
        None => (String::new(), &[]),
    };
    let title: String = first.trim().chars().take(LIMITS.title).collect();
    let body: String = rest.join("\n").chars().take(LIMITS.note).collect();
    (title, body)
}

fn block_text(block: &Block) -> String {
    match block {
        Block::Paragraph { text }
        | Block::Heading { text, .. }
        | Block::Bullet { text, .. }
        | Block::Number { text, .. }
        | Block::Quote { text }
        | Block::Code { text }
        | Block::Insert { text }
        | Block::Todo { text, .. } => text.clone(),
        Block::Table { rows, cols, cells } => {
            let mut out = Vec::new();
            for row in 0..*rows {
                let mut line = Vec::new();
                for col in 0..*cols {
                    let index = (row * *cols + col) as usize;
                    line.push(cells.get(index).map(String::as_str).unwrap_or(""));
                }
                out.push(line.join(" | "));
            }
            out.join("\n")
        }
    }
}

fn block_lines(blocks: &[Block]) -> Vec<String> {
    let mut lines = Vec::new();
    for block in blocks {
        let text = block_text(block);
        match block {
            Block::Paragraph { .. } | Block::Insert { .. } => {
                for line in text.split('\n') {
                    lines.push(line.to_string());
                }
                lines.push(String::new());
            }
            Block::Heading { .. } | Block::Quote { .. } | Block::Code { .. } => {
                for line in text.split('\n') {
                    lines.push(line.to_string());
                }
            }
            Block::Bullet { dashed, .. } => {
                let marker = if *dashed { "- " } else { "• " };
                lines.push(format!("{marker}{text}"));
            }
            Block::Number { start, .. } => {
                let mut number = *start;
                for line in text.split('\n') {
                    lines.push(format!("{number}. {line}"));
                    number += 1;
                }
            }
            Block::Todo { done, .. } => {
                lines.push(format!("{} {text}", if *done { "☑" } else { "☐" }));
            }
            Block::Table { .. } => {
                for line in text.split('\n') {
                    lines.push(line.to_string());
                }
                lines.push(String::new());
            }
        }
    }
    lines
}

/// Refresh the derived plain title/body of a note that has blocks.
pub fn sync_plain_text(note: &mut Note) {
    if let Some(blocks) = &note.blocks {
        let (title, body) = derive_text(blocks);
        note.title = title;
        note.body = body;
    }
}

/// The blocks to use when formatting a note. Plain notes become a single
/// body block holding their text.
pub fn blocks_of(note: &Note) -> Vec<Block> {
    match &note.blocks {
        Some(blocks) => blocks.clone(),
        None => {
            let mut text = String::new();
            if !note.body.is_empty() {
                text.push_str(&note.body);
            } else if !note.title.is_empty() {
                text.push_str(&note.title);
            }
            vec![Block::Paragraph { text }]
        }
    }
}

/// Parse text that starts with a Markdown-style list marker into a list block:
/// `- ` dashed item, `• ` / `* ` bullet item, or `1. ` numbered item.
pub fn parse_list_marker(text: &str) -> Option<Block> {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("- ") {
        return Some(Block::Bullet { text: rest.to_string(), dashed: true });
    }
    if let Some(rest) = trimmed.strip_prefix("• ").or_else(|| trimmed.strip_prefix("* ")) {
        return Some(Block::Bullet { text: rest.to_string(), dashed: false });
    }
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() && digits.len() <= 4 {
        if let Some(rest) = trimmed[digits.len()..].strip_prefix(". ") {
            if let Ok(start) = digits.parse::<u32>() {
                return Some(Block::Number { text: rest.to_string(), start });
            }
        }
    }
    None
}

/// The number that follows `block` in a numbered list, if `block` is one.
pub fn next_number(block: &Block) -> Option<u32> {
    match block {
        Block::Number { start, text } => Some(start + text.matches('\n').count() as u32 + 1),
        _ => None,
    }
}

/// Apply the heading of a level to a note's blocks on read; returns `None` if
/// the level is out of range.
pub fn heading(level: u8) -> Option<HeadingLevel> {
    match level {
        1 => Some(HeadingLevel::H1),
        2 => Some(HeadingLevel::H2),
        3 => Some(HeadingLevel::H3),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_title_and_body_like_a_plain_note() {
        let blocks = vec![
            Block::Heading { level: HeadingLevel::H1, text: "Plan".into() },
            Block::Bullet { text: "one".into(), dashed: false },
            Block::Number { text: "two".into(), start: 1 },
            Block::Todo { text: "ship".into(), done: true },
        ];
        let (title, body) = derive_text(&blocks);
        assert_eq!(title, "Plan");
        assert_eq!(body, "• one\n1. two\n☑ ship");
    }

    #[test]
    fn plain_notes_become_one_body_block() {
        let note = Note::plain("n_testnote", "T", "line one\nline two");
        assert_eq!(blocks_of(&note), vec![Block::Paragraph { text: "line one\nline two".into() }]);
        let empty = Note::plain("n_testnote", "Only title", "");
        assert_eq!(blocks_of(&empty), vec![Block::Paragraph { text: "Only title".into() }]);
    }

    #[test]
    fn normalizes_tables_and_blocks() {
        let blocks = normalize_blocks(vec![Block::Table { rows: 2, cols: 2, cells: vec!["a\r\nb".into()] }]);
        let Block::Table { rows, cols, cells } = &blocks[0] else { panic!() };
        assert_eq!((*rows, *cols), (2, 2));
        assert_eq!(cells, &vec!["a\nb".to_string(), String::new(), String::new(), String::new()]);
    }

    #[test]
    fn parses_list_markers() {
        assert_eq!(parse_list_marker("- x"), Some(Block::Bullet { text: "x".into(), dashed: true }));
        assert_eq!(parse_list_marker("• x"), Some(Block::Bullet { text: "x".into(), dashed: false }));
        assert_eq!(parse_list_marker("3. x"), Some(Block::Number { text: "x".into(), start: 3 }));
        assert_eq!(parse_list_marker("plain"), None);
        assert_eq!(parse_list_marker("2024. year"), Some(Block::Number { text: "year".into(), start: 2024 }));
    }
}
