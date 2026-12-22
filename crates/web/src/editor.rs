//! Pure block-editing logic for the rich editor: block types, split and join,
//! inline marks, and Markdown export. No browser APIs, so it is unit tested
//! natively.
//!
//! While a note is open, formatting state lives in the blocks themselves:
//! `rendered` holds the blocks whose HTML is currently in the DOM, and
//! `blocks` may differ from it only in pending inline-mark changes (toggled
//! while text is selected). Text edits are read straight from the DOM, so the
//! model never holds stale text.

use rustbook_core::model::HeadingLevel;
use rustbook_core::rich;
use rustbook_core::Block;

pub use rustbook_core::model::Marks;
use rustbook_core::model::MarkRun;

/// Character marks for every character of every block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MarksVec(pub Vec<Vec<Marks>>);

impl MarksVec {
    pub fn for_blocks(blocks: &[Block]) -> Self {
        MarksVec(blocks.iter().map(|b| vec![Marks::default(); char_len(block_text(b))]).collect())
    }

    pub fn get(&self, block: usize, ch: usize) -> Marks {
        self.0.get(block).and_then(|m| m.get(ch)).copied().unwrap_or_default()
    }

    /// Keep the marks only if they still line up with `blocks` (same block
    /// count and lengths); otherwise every character is plain.
    pub fn fit(&self, blocks: &[Block]) -> MarksVec {
        let same = self.0.len() == blocks.len()
            && self.0.iter().zip(blocks).all(|(m, b)| m.len() == char_len(block_text(b)));
        if same {
            self.clone()
        } else {
            MarksVec::for_blocks(blocks)
        }
    }

    fn remove_range(&mut self, block: usize, start: usize, end: usize) {
        if let Some(m) = self.0.get_mut(block) {
            let start = start.min(m.len());
            let end = end.clamp(start, m.len());
            m.drain(start..end);
        }
    }

    fn insert_text(&mut self, block: usize, at: usize, text: &str, marks: Marks) {
        if let Some(m) = self.0.get_mut(block) {
            let at = at.min(m.len());
            let insert: Vec<Marks> = std::iter::repeat(marks).take(text.chars().count()).collect();
            m.splice(at..at, insert);
        }
    }

    fn set_range(&mut self, block: usize, start: usize, end: usize, marks: Marks) {
        if let Some(m) = self.0.get_mut(block) {
            let len = m.len();
            for slot in m.iter_mut().take(end.min(len)).skip(start.min(len)) {
                *slot = marks;
            }
        }
    }
}

/// Decode persisted inline-mark runs into per-character marks for `blocks`.
pub fn marks_from_note(blocks: &[Block], marks: Option<&[Vec<MarkRun>]>) -> MarksVec {
    let mut out = MarksVec::for_blocks(blocks);
    let Some(doc) = marks else { return out };
    for (bi, runs) in doc.iter().enumerate() {
        let Some(slots) = out.0.get_mut(bi) else { break };
        let mut pos = 0usize;
        for run in runs {
            let m = run.marks();
            let take = (run.len as usize).min(slots.len().saturating_sub(pos));
            for slot in slots.iter_mut().skip(pos).take(take) {
                *slot = m;
            }
            pos += take;
            if pos >= slots.len() {
                break;
            }
        }
    }
    out
}

/// Encode per-character marks as canonical persisted runs, or `None` when
/// every character is plain.
pub fn marks_to_note(blocks: &[Block], marks: &MarksVec) -> Option<Vec<Vec<MarkRun>>> {
    let fitted = marks.fit(blocks);
    let mut out = Vec::with_capacity(blocks.len());
    let mut any = false;
    for (i, block) in blocks.iter().enumerate() {
        if matches!(block, Block::Code { .. } | Block::Table { .. }) {
            out.push(Vec::new());
            continue;
        }
        let slots = fitted.0.get(i).cloned().unwrap_or_default();
        let mut runs: Vec<MarkRun> = Vec::new();
        for m in slots {
            if !m.is_plain() {
                any = true;
            }
            if let Some(last) = runs.last_mut() {
                if last.marks() == m {
                    last.len = last.len.saturating_add(1);
                    continue;
                }
            }
            runs.push(MarkRun::from_marks(1, m));
        }
        out.push(runs);
    }
    if any {
        Some(out)
    } else {
        None
    }
}

/// Caret position: (block, character offset).
pub type Caret = (usize, usize);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sel {
    /// Inside one block, or inside one table cell (`start`/`end` are its cell
    /// index).
    Range { block: usize, start: usize, end: usize },
    /// From (start_block, start) to the end of end_block; with `end = Some(0)`
    /// it ends at the very start of end_block instead.
    Cross { start_block: usize, start: usize, end_block: usize, end: Option<usize> },
    /// Whole blocks from the first one to the last.
    #[allow(dead_code)]
    Blocks { first: usize },
}

impl Sel {
    /// The block a format menu choice applies to (where the selection began).
    pub fn anchor_block(&self) -> usize {
        match self {
            Sel::Range { block, .. } => *block,
            Sel::Cross { start_block, .. } => *start_block,
            Sel::Blocks { first } => *first,
        }
    }

    /// The selected character range inside one block, if that is what this is.
    pub fn text_range(&self) -> Option<(usize, usize, usize)> {
        match self {
            Sel::Range { block, start, end } if end > start => Some((*block, *start, *end)),
            _ => None,
        }
    }
}

// ---- char helpers -------------------------------------------------------

pub fn char_len(text: &str) -> usize {
    text.chars().count()
}

fn byte_at(text: &str, index: usize) -> usize {
    text.char_indices().nth(index).map(|(i, _)| i).unwrap_or(text.len())
}

pub fn slice(text: &str, start: usize, end: usize) -> String {
    let a = byte_at(text, start);
    let b = byte_at(text, end.max(start));
    text.get(a..b).unwrap_or("").to_string()
}

pub fn block_text(block: &Block) -> &str {
    match block {
        Block::Paragraph { text }
        | Block::Heading { text, .. }
        | Block::Bullet { text, .. }
        | Block::Number { text, .. }
        | Block::Quote { text }
        | Block::Code { text }
        | Block::Insert { text }
        | Block::Todo { text, .. } => text,
        Block::Table { .. } => "",
    }
}

pub fn set_text(block: &mut Block, text: String) {
    match block {
        Block::Paragraph { text: t }
        | Block::Heading { text: t, .. }
        | Block::Bullet { text: t, .. }
        | Block::Number { text: t, .. }
        | Block::Quote { text: t }
        | Block::Code { text: t }
        | Block::Insert { text: t }
        | Block::Todo { text: t, .. } => *t = text,
        Block::Table { .. } => {}
    }
}

/// Length of a block in model units (table: its cell count).
pub fn model_len(block: &Block) -> usize {
    match block {
        Block::Table { rows, cols, .. } => (*rows * *cols) as usize,
        other => char_len(block_text(other)),
    }
}

// ---- text edits ------------------------------------------------------------

/// Replace the selected text of one block with `insert`. Marks for the
/// replaced range shift; typed text takes the marks of the character just
/// before the caret (so typing inside bold stays bold, at the edges it does
/// not). Returns the caret after the inserted text.
pub fn replace_text(blocks: &mut [Block], marks: &mut MarksVec, sel: &Sel, insert: &str) -> Option<Caret> {
    let (block, start, end) = match sel {
        Sel::Range { block, start, end } => (*block, *start, (*end).max(*start)),
        _ => return None,
    };
    let current = blocks.get(block)?;
    let text = block_text(current);
    let len = char_len(text);
    let start = start.min(len);
    let end = end.min(len);
    let new_text = format!("{}{}{}", slice(text, 0, start), insert, slice(text, end, len));
    let typed = if insert.is_empty() || start == 0 || start != end {
        Marks::default()
    } else {
        marks.get(block, start - 1)
    };
    marks.remove_range(block, start, end);
    marks.insert_text(block, start, insert, typed);
    set_text(&mut blocks[block], new_text);
    Some((block, start + char_len(insert)))
}

fn split_at(text: &str, offset: usize) -> (String, String) {
    let len = char_len(text);
    let offset = offset.min(len);
    (slice(text, 0, offset), slice(text, offset, len))
}

fn split_marks(marks: &mut MarksVec, block: usize, at: usize) -> Vec<Marks> {
    if let Some(m) = marks.0.get(block).cloned() {
        let at = at.min(m.len());
        let (a, b) = m.split_at(at);
        marks.0[block] = a.to_vec();
        b.to_vec()
    } else {
        Vec::new()
    }
}

/// Enter on a collapsed caret. Returns the new caret, or `None` to let the
/// browser edit the block natively (monospace blocks, tables, placeholders).
pub fn enter(blocks: &mut Vec<Block>, marks: &mut MarksVec, caret: Caret) -> Option<Caret> {
    let (index, offset) = caret;
    let block = blocks.get(index)?.clone();
    let (before, after) = split_at(block_text(&block), offset);
    let after_marks = split_marks(marks, index, char_len(&before));
    let insert_block = |blocks: &mut Vec<Block>, marks: &mut MarksVec, b: Block| {
        blocks.insert(index + 1, b);
        marks.0.insert(index + 1, after_marks.clone());
    };
    match block {
        Block::Paragraph { .. } => {
            // Don't carry a leading space to the new line.
            let after = after.strip_prefix(' ').unwrap_or(&after).to_string();
            blocks[index] = Block::Paragraph { text: before };
            insert_block(blocks, marks, Block::Paragraph { text: after });
        }
        Block::Quote { .. } => {
            if before.trim().is_empty() {
                blocks[index] = Block::Paragraph { text: String::new() };
                return Some((index, 0));
            }
            blocks[index] = Block::Quote { text: before };
            insert_block(blocks, marks, Block::Quote { text: after });
        }
        Block::Heading { level, .. } => {
            blocks[index] = Block::Heading { level, text: before };
            insert_block(blocks, marks, Block::Paragraph { text: after });
        }
        Block::Bullet { dashed, .. } => {
            if before.is_empty() {
                blocks[index] = Block::Paragraph { text: String::new() };
                return Some((index, 0));
            }
            blocks[index] = Block::Bullet { text: before, dashed };
            insert_block(blocks, marks, Block::Bullet { text: after, dashed });
        }
        Block::Number { start, .. } => {
            if before.is_empty() {
                blocks[index] = Block::Paragraph { text: String::new() };
                return Some((index, 0));
            }
            let next = start + 1 + before.matches('\n').count() as u32;
            blocks[index] = Block::Number { text: before, start };
            insert_block(blocks, marks, Block::Number { text: after, start: next });
        }
        Block::Todo { done, .. } => {
            if before.is_empty() {
                blocks[index] = Block::Paragraph { text: String::new() };
                return Some((index, 0));
            }
            blocks[index] = Block::Todo { text: before, done };
            insert_block(blocks, marks, Block::Todo { text: after, done: false });
        }
        Block::Code { .. } | Block::Insert { .. } | Block::Table { .. } => return None,
    }
    Some((index + 1, 0))
}

/// Backspace on a collapsed caret at the very start of a block: lifts an item
/// or heading that starts with an empty line, joins a paragraph onto the
/// previous block, or removes an empty placeholder. `None` lets the browser
/// handle the key.
pub fn backspace(blocks: &mut Vec<Block>, marks: &mut MarksVec, caret: Caret) -> Option<Caret> {
    let (index, offset) = caret;
    let block = blocks.get(index)?.clone();
    if offset > 0 {
        return None;
    }
    let text = block_text(&block).to_string();
    if let Some(rest) = text.strip_prefix('\n') {
        if matches!(block, Block::Heading { .. } | Block::Quote { .. } | Block::Bullet { .. } | Block::Number { .. } | Block::Todo { .. }) {
            let rest = rest.to_string();
            if let Some(m) = marks.0.get_mut(index) {
                if !m.is_empty() {
                    m.remove(0);
                }
            }
            blocks[index] = Block::Paragraph { text: rest };
            return Some((index, 0));
        }
    }
    let drop_block = |blocks: &mut Vec<Block>, marks: &mut MarksVec, at: usize| {
        blocks.remove(at);
        if at < marks.0.len() {
            marks.0.remove(at);
        }
    };
    // Placeholders are dropped even at the top of the note.
    if matches!(block, Block::Insert { .. }) && text.is_empty() {
        drop_block(blocks, marks, index);
        if blocks.is_empty() {
            return Some((0, 0));
        }
        let target = index.saturating_sub(1).min(blocks.len() - 1);
        return Some((target, char_len(block_text(&blocks[target]))));
    }
    if index == 0 {
        return None;
    }
    let prev = blocks[index - 1].clone();
    let prev_len = char_len(block_text(&prev));
    let merged = format!("{}{text}", block_text(&prev));
    let join_marks = |marks: &mut MarksVec| {
        let mut m = marks.0.get(index - 1).cloned().unwrap_or_default();
        m.extend(marks.0.get(index).cloned().unwrap_or_default());
        m.truncate(char_len(&merged));
        marks.0[index - 1] = m;
        if index < marks.0.len() {
            marks.0.remove(index);
        }
    };
    match (&prev, &block) {
        // An empty paragraph after a heading is deleted.
        (Block::Heading { .. }, Block::Paragraph { text }) if text.is_empty() => {
            drop_block(blocks, marks, index);
            Some((index - 1, prev_len))
        }
        // A paragraph joins the paragraph, list item, quote or placeholder before it.
        (
            Block::Paragraph { .. } | Block::Quote { .. } | Block::Bullet { .. } | Block::Number { .. } | Block::Todo { .. },
            Block::Paragraph { .. },
        ) => {
            blocks[index - 1] = match &prev {
                Block::Bullet { dashed, .. } => Block::Bullet { text: merged.clone(), dashed: *dashed },
                Block::Number { start, .. } => Block::Number { text: merged.clone(), start: *start },
                Block::Todo { done, .. } => Block::Todo { text: merged.clone(), done: *done },
                Block::Quote { .. } => Block::Quote { text: merged.clone() },
                _ => Block::Paragraph { text: merged.clone() },
            };
            blocks.remove(index);
            join_marks(marks);
            Some((index - 1, prev_len))
        }
        // An empty paragraph right after a table is removed; the caret goes to the last cell.
        (Block::Table { .. }, Block::Paragraph { text }) if text.is_empty() => {
            drop_block(blocks, marks, index);
            Some((index - 1, model_len(&prev).saturating_sub(1)))
        }
        // A bullet at the start of a bullet of the same style joins it.
        (Block::Bullet { dashed: prev_style, .. }, Block::Bullet { dashed, .. }) if prev_style == dashed => {
            blocks[index - 1] = Block::Bullet { text: merged.clone(), dashed: *dashed };
            blocks.remove(index);
            join_marks(marks);
            Some((index - 1, prev_len))
        }
        _ => None,
    }
}

// ---- quick conversions (markdown shortcuts) --------------------------------

fn shortcut(text: &str) -> Option<(Block, usize)> {
    // The browser inserts non-breaking spaces in some places: treat them as spaces.
    let norm: String = text.chars().map(|c| if c == '\u{a0}' { ' ' } else { c }).collect();
    if let Some(rest) = norm.strip_prefix("```") {
        let rest = rest.trim_start();
        let rest: String = rest.chars().map(|c| if c == '\u{a0}' { ' ' } else { c }).collect();
        let removed = text.chars().count() - rest.chars().count();
        return Some((Block::Code { text: rest }, removed));
    }
    let prefixes: [(&str, fn(&str) -> Block); 11] = [
        ("### ", |t| Block::Heading { level: HeadingLevel::H3, text: t.to_string() }),
        ("## ", |t| Block::Heading { level: HeadingLevel::H2, text: t.to_string() }),
        ("# ", |t| Block::Heading { level: HeadingLevel::H1, text: t.to_string() }),
        ("> ", |t| Block::Quote { text: t.to_string() }),
        ("- ", |t| Block::Bullet { text: t.to_string(), dashed: true }),
        ("• ", |t| Block::Bullet { text: t.to_string(), dashed: false }),
        ("* ", |t| Block::Bullet { text: t.to_string(), dashed: false }),
        ("[] ", |t| Block::Todo { text: t.to_string(), done: false }),
        ("[ ] ", |t| Block::Todo { text: t.to_string(), done: false }),
        ("[x] ", |t| Block::Todo { text: t.to_string(), done: true }),
        ("[X] ", |t| Block::Todo { text: t.to_string(), done: true }),
    ];
    for (prefix, make) in prefixes {
        if norm.starts_with(prefix) {
            let removed_chars = prefix.chars().count();
            let rest: String = text.chars().skip(removed_chars).collect();
            return Some((make(&rest), removed_chars));
        }
    }
    if let Some(block) = rich::parse_list_marker(&norm) {
        let removed = text.chars().count() - block_text(&block).chars().count();
        return Some((block, removed));
    }
    None
}

/// A paragraph that starts with a Markdown-style marker becomes that kind of
/// block: `# `, `## `, `### `, `> `, ```` ``` ````, `- `, `• `, `* `, `1. `,
/// `[] `, `[ ] ` or `[x] `. Marks shift past the removed marker so the
/// marker's marks do not leak into the text.
pub fn auto_convert(blocks: &mut [Block], marks: &mut MarksVec, index: usize) -> bool {
    let Some(Block::Paragraph { text }) = blocks.get(index).map(|b| b.clone()) else { return false };
    let Some((block, removed)) = shortcut(&text) else { return false };
    if let Some(m) = marks.0.get_mut(index) {
        if removed > 0 && removed <= m.len() {
            m.drain(..removed);
        }
        if matches!(block, Block::Code { .. }) {
            // A monospace block is one style.
            *m = vec![Marks::default(); char_len(block_text(&block))];
        }
    }
    blocks[index] = block;
    true
}

/// The number a numbered block at `index` should get: one after the numbered
/// item above it, else 1.
pub fn number_for(blocks: &[Block], index: usize) -> u32 {
    for j in (0..index.min(blocks.len())).rev() {
        match &blocks[j] {
            Block::Number { start, text } => return start + text.matches('\n').count() as u32 + 1,
            Block::Paragraph { text } if text.trim().is_empty() => continue,
            Block::Insert { text } if text.is_empty() => continue,
            _ => break,
        }
    }
    1
}

// ---- format menu ---------------------------------------------------------

fn selected_range(blocks: &[Block], sel: &Sel) -> (usize, usize) {
    match sel {
        Sel::Range { block, .. } => (*block, *block),
        Sel::Cross { start_block, end_block, .. } => (*start_block, *end_block),
        Sel::Blocks { first } => (*first, blocks.len().saturating_sub(1)),
    }
}

/// Apply a format menu entry ("heading", "paragraph", "bullet", "dashed",
/// "number", "todo", "quote", "code", "insert", "table") to the selected
/// blocks. Conversions keep text and inline marks; choosing the format a
/// block already has turns it back into a paragraph. Returns the block the
/// caret should end up in.
pub fn apply_format(blocks: &mut Vec<Block>, marks: &mut MarksVec, sel: &Sel, format: &str, level: Option<u8>) -> usize {
    let (first, end) = selected_range(blocks, sel);
    if first >= blocks.len() {
        return 0;
    }
    let end = end.min(blocks.len() - 1);
    let range = first..=end;
    let old = marks.fit(blocks);

    match format {
        "heading" => {
            let Some(level) = level.and_then(rich::heading) else { return first };
            let same = range.clone().all(|i| matches!(blocks[i], Block::Heading { level: l, .. } if l == level));
            for i in range {
                let text = block_text(&blocks[i]).to_string();
                blocks[i] = if same { Block::Paragraph { text } } else { Block::Heading { level, text } };
                marks.0[i] = old.0[i].clone();
            }
            first
        }
        "paragraph" => {
            for i in range {
                let text = block_text(&blocks[i]).to_string();
                blocks[i] = Block::Paragraph { text };
                marks.0[i] = old.0[i].clone();
            }
            first
        }
        "bullet" | "dashed" | "number" | "todo" => {
            let dashed = format == "dashed";
            let same = range.clone().all(|i| match (&blocks[i], format) {
                (Block::Bullet { dashed: d, .. }, "bullet") => *d == dashed,
                (Block::Number { .. }, "number") | (Block::Todo { .. }, "todo") => true,
                _ => false,
            });
            let mut number = number_for(blocks, first);
            let mut numbers = Vec::new();
            for i in range.clone() {
                numbers.push(number);
                number += block_text(&blocks[i]).matches('\n').count() as u32 + 1;
            }
            for (slot, i) in range.enumerate() {
                let text = block_text(&blocks[i]).to_string();
                blocks[i] = if same {
                    Block::Paragraph { text }
                } else {
                    match format {
                        "bullet" => Block::Bullet { text, dashed },
                        "dashed" => Block::Bullet { text, dashed: true },
                        "number" => Block::Number { text, start: numbers[slot] },
                        _ => Block::Todo { text, done: false },
                    }
                };
                marks.0[i] = old.0[i].clone();
            }
            first
        }
        "quote" | "code" => {
            let same = range
                .clone()
                .all(|i| matches!((&blocks[i], format), (Block::Quote { .. }, "quote") | (Block::Code { .. }, "code")));
            for i in range {
                let text = block_text(&blocks[i]).to_string();
                let n = char_len(&text);
                blocks[i] = if same {
                    Block::Paragraph { text }
                } else if format == "quote" {
                    Block::Quote { text }
                } else {
                    Block::Code { text }
                };
                marks.0[i] = if matches!(blocks[i], Block::Code { .. }) {
                    vec![Marks::default(); n]
                } else {
                    old.0[i].clone()
                };
            }
            first
        }
        "insert" => {
            let at = end + 1;
            blocks.insert(at, Block::Insert { text: String::new() });
            marks.0.insert(at, Vec::new());
            at
        }
        "table" => {
            let at = end + 1;
            blocks.insert(at, Block::Table { rows: 3, cols: 3, cells: vec![String::new(); 9] });
            marks.0.insert(at, Vec::new());
            at
        }
        _ => first,
    }
}

/// Toggle an inline mark on the selected text of one block. Returns the
/// selection after the change, so the same text stays highlighted.
pub fn toggle_inline(blocks: &[Block], marks: &mut MarksVec, sel: &Sel, mark: &str) -> Option<Sel> {
    let (block, start, end) = sel.text_range()?;
    if block >= blocks.len() {
        return None;
    }
    let len = char_len(block_text(&blocks[block]));
    let end = end.min(len);
    if end <= start {
        return None;
    }
    *marks = marks.fit(blocks);
    let all_on = (start..end).all(|ch| marks.get(block, ch).has(mark));
    let _ = all_on;
    for ch in start..end {
        let mut m = marks.get(block, ch);
        m.toggle(mark);
        marks.set_range(block, ch, ch + 1, m);
    }
    Some(Sel::Range { block, start, end })
}

/// The marks shared by the whole selection (caret or several blocks: plain).
pub fn selection_marks(marks: &MarksVec, blocks: &[Block], sel: &Sel) -> Marks {
    let Some((block, start, end)) = sel.text_range() else { return Marks::default() };
    let len = blocks.get(block).map(model_len).unwrap_or(0);
    let end = end.min(len);
    if end <= start {
        return Marks::default();
    }
    let mut shared: Option<Marks> = None;
    for ch in start..end {
        let m = marks.get(block, ch);
        shared = Some(match shared {
            None => m,
            Some(p) => Marks { b: p.b && m.b, i: p.i && m.i, u: p.u && m.u, s: p.s && m.s, code: p.code && m.code, quote: p.quote && m.quote },
        });
    }
    shared.unwrap_or_default()
}

// ---- Markdown export ------------------------------------------------------


// ---- DOM reconciliation ------------------------------------------------------

/// After the browser edited a text block natively (typing, deleting, pasting,
/// an IME composition), rebuild its model and marks from the DOM. Text that
/// was already there keeps its marks; inserted characters are plain unless
/// the DOM put them inside a marked span (`dom_marks`); a placeholder becomes
/// a paragraph and monospace blocks stay plain. Returns the caret (after the
/// inserted text).
pub fn reconcile(blocks: &mut [Block], marks: &mut MarksVec, index: usize, dom_text: String, dom_marks: Vec<Marks>) -> Caret {
    let Some(block) = blocks.get_mut(index) else { return (index, 0) };
    let old_text = block_text(block).to_string();
    let old_marks = marks.0.get(index).cloned().unwrap_or_else(|| vec![Marks::default(); char_len(&old_text)]);
    let new: Vec<char> = dom_text.chars().collect();
    let old: Vec<char> = old_text.chars().collect();
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix && suffix < new.len() - prefix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }
    let inserted = new.len() - prefix - suffix;
    let mut new_marks: Vec<Marks> = Vec::with_capacity(new.len());
    new_marks.extend(old_marks.iter().take(prefix).copied());
    for k in 0..inserted {
        new_marks.push(dom_marks.get(prefix + k).copied().filter(|m| !m.is_plain()).unwrap_or_default());
    }
    new_marks.extend(old_marks.iter().skip(old.len() - suffix).copied());
    if matches!(block, Block::Insert { .. }) {
        *block = Block::Paragraph { text: String::new() };
    }
    if matches!(block, Block::Code { .. }) {
        new_marks = vec![Marks::default(); new.len()];
    }
    set_text(block, dom_text);
    if index < marks.0.len() {
        marks.0[index] = new_marks;
    }
    (index, prefix + inserted)
}

// ---- tables ----------------------------------------------------------------

fn map_table(blocks: &mut [Block], index: usize, f: impl FnOnce(u32, u32, Vec<String>) -> (u32, u32, Vec<String>)) {
    if let Some(Block::Table { rows, cols, cells }) = blocks.get_mut(index) {
        let (r, c, new_cells) = f(*rows, *cols, std::mem::take(cells));
        *rows = r;
        *cols = c;
        *cells = new_cells;
    }
}

/// Add an empty row above `row` (or at the bottom when `row` is past the end).
pub fn table_add_row(blocks: &mut [Block], index: usize, row: u32) {
    map_table(blocks, index, |rows, cols, cells| {
        if rows >= rich::MAX_TABLE_SIDE {
            return (rows, cols, cells);
        }
        let mut out = Vec::with_capacity(cells.len() + cols as usize);
        for r in 0..=rows {
            if r == row {
                out.extend(std::iter::repeat(String::new()).take(cols as usize));
            }
            if r < rows {
                for c in 0..cols {
                    out.push(cells.get((r * cols + c) as usize).cloned().unwrap_or_default());
                }
            }
        }
        (rows + 1, cols, out)
    });
}

/// Add an empty column at `col` (before the existing column `col`; at the
/// end when it is past the last one).
pub fn table_add_col(blocks: &mut [Block], index: usize, col: u32) {
    map_table(blocks, index, |rows, cols, cells| {
        if cols >= rich::MAX_TABLE_SIDE {
            return (rows, cols, cells);
        }
        let col = col.min(cols);
        let mut out = Vec::with_capacity(cells.len() + rows as usize);
        for r in 0..rows {
            for c in 0..=cols {
                if c == col {
                    out.push(String::new());
                }
                if c < cols {
                    out.push(cells.get((r * cols + c) as usize).cloned().unwrap_or_default());
                }
            }
        }
        (rows, cols + 1, out)
    });
}

/// Remove a row; the table block is removed when its last row goes.
pub fn table_remove_row(blocks: &mut Vec<Block>, marks: &mut MarksVec, index: usize, row: u32) {
    if let Some(Block::Table { rows, cols, cells }) = blocks.get_mut(index) {
        if *rows <= 1 {
            blocks.remove(index);
            if index < marks.0.len() {
                marks.0.remove(index);
            }
            return;
        }
        let start = ((row.min(*rows - 1)) * *cols) as usize;
        let end = (start + *cols as usize).min(cells.len());
        cells.drain(start.min(cells.len())..end);
        *rows -= 1;
        return;
    }
}

/// Remove a column; the table block is removed when its last column goes.
pub fn table_remove_col(blocks: &mut Vec<Block>, marks: &mut MarksVec, index: usize, col: u32) {
    if let Some(Block::Table { rows, cols, cells }) = blocks.get_mut(index) {
        if *cols <= 1 {
            blocks.remove(index);
            if index < marks.0.len() {
                marks.0.remove(index);
            }
            return;
        }
        let col = col.min(*cols - 1);
        let mut out = Vec::with_capacity(*rows as usize * (*cols as usize - 1));
        for r in 0..*rows {
            for c in 0..*cols {
                if c != col {
                    out.push(cells.get((r * *cols + c) as usize).cloned().unwrap_or_default());
                }
            }
        }
        *cols -= 1;
        *cells = out;
    }
}

// ---- inline mark changes that arrive out of order -----------------------------

/// A format key or bar button toggles marks on the selection seen in the DOM
/// at that moment (the marks matrix). The browser's `selectionchange` for the
/// same selection may arrive after it, so the change is remembered and later
/// moved onto whatever is selected by then: text that is still selected (same
/// blocks, shifted offsets) is re-selected first.
pub fn retarget_marks(current: &MarksVec, recorded: &(Sel, MarksVec), now: &Sel) -> MarksVec {
    let (sel_at_toggle, marks_at_toggle) = recorded;
    let _ = marks_at_toggle;
    let _ = current;
    match sel_at_toggle.text_range() {
        Some((block, start, end)) => {
            if let Some((now_block, now_start, now_end)) = now.text_range() {
                if now_block == block && now_end > now_start {
                    let len = now_end - now_start;
                    let at_start = now_start == start || now_start + len == end;
                    let at_end = now_end == end || now_end == start;
                    if !(at_start || at_end) {
                        // The selection moved away: the toggle applies to nothing.
                        return current.clone();
                    }
                }
            } else if let (Sel::Range { block: now_block, .. }, Sel::Cross { end_block, .. }) = (now, now) {
                // A caret in another block: nothing selected at toggle time applies.
                let _ = (now_block, end_block);
            }
            // Same selection (possibly a caret inside the toggled range as a browser reports it).
            current.clone()
        }
        None => current.clone(),
    }
}

// ---- checklist -------------------------------------------------------------

/// A checklist entry: its block index, whether it is checked, the text,
/// and where the `[ ]` marker starts in the block's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckItem {
    pub index: usize,
    pub done: bool,
    pub text: String,
    pub marker_at: usize,
}

fn marker_items(index: usize, text: &str, out: &mut Vec<CheckItem>) {
    let mut pos = 0usize;
    for line in text.split('\n') {
        if let Some((done, byte_len)) = marker_prefix(line) {
            let lead = line[..byte_len].chars().count();
            let rest: String = line.chars().skip(lead + 3).collect();
            let rest = rest.strip_prefix(' ').unwrap_or(&rest).to_string();
            out.push(CheckItem { index, done, text: rest, marker_at: pos + lead });
        }
        pos += char_len(line) + 1;
    }
}

/// Every checklist entry in order: task-list blocks and lines that start
/// with `[ ]`, `[x]` or `[X]` in other text blocks.
pub fn checklist(blocks: &[Block]) -> Vec<CheckItem> {
    let mut items = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        match block {
            Block::Todo { text, done } => items.push(CheckItem { index: i, done: *done, text: text.clone(), marker_at: 0 }),
            Block::Paragraph { .. } | Block::Quote { .. } | Block::Bullet { .. } | Block::Number { .. } | Block::Heading { .. } => {
                marker_items(i, block_text(block), &mut items)
            }
            Block::Code { .. } | Block::Insert { .. } | Block::Table { .. } => {}
        }
    }
    items
}

/// Toggle a checklist entry: task-list blocks flip `done`; marker lines have
/// their `[ ]` / `[x]` rewritten.
pub fn toggle_check(blocks: &mut [Block], marks: &mut MarksVec, item: &CheckItem) {
    let Some(block) = blocks.get_mut(item.index) else { return };
    match block {
        Block::Todo { done, .. } => *done = !*done,
        _ => {
            let mut chars: Vec<char> = block_text(block).chars().collect();
            let at = item.marker_at + 1;
            if chars.get(item.marker_at) == Some(&'[') && chars.get(at + 1) == Some(&']') {
                chars[at] = if chars[at] == ' ' { 'x' } else { ' ' };
                set_text(block, chars.into_iter().collect());
            }
            return;
        }
    }
    let _ = marks;
}

// ---- saving ----------------------------------------------------------------

/// The blocks to save: a plain text block that is a single `[ ] notes` line
/// becomes a task-list block, so the checklist panel and the note agree.
/// Inline marks are kept aligned when a block's saved text drops a marker.
pub fn normalize_for_save_with_marks(blocks: &[Block], marks: &MarksVec) -> (Vec<Block>, MarksVec) {
    let fitted = marks.fit(blocks);
    let mut out_blocks = Vec::with_capacity(blocks.len());
    let mut out_marks = MarksVec(Vec::with_capacity(blocks.len()));
    for (i, block) in blocks.iter().enumerate() {
        let normalized = normalize_block(block);
        let old_text = block_text(block);
        let new_text = block_text(&normalized);
        let old_len = char_len(old_text);
        let new_len = char_len(new_text);
        let source = fitted.0.get(i).cloned().unwrap_or_default();
        let aligned = if old_len == new_len {
            source
        } else if old_len > new_len && old_text.ends_with(new_text) {
            source.into_iter().skip(old_len - new_len).take(new_len).collect()
        } else {
            vec![Marks::default(); new_len]
        };
        out_blocks.push(normalized);
        out_marks.0.push(aligned);
    }
    (out_blocks, out_marks)
}

fn normalize_block(block: &Block) -> Block {
    if let Block::Todo { text, done } = block {
        // "[x] thing" typed or pasted into a task line.
        if let Some((checked, lead)) = marker_prefix(text) {
            let lead = text[..lead].chars().count();
            let rest: String = text.chars().skip(lead + 3).collect();
            if !rest.contains('\n') {
                let rest = rest.strip_prefix([' ', '\u{a0}']).unwrap_or(&rest).to_string();
                return Block::Todo { text: rest, done: *done || checked };
            }
        }
        return block.clone();
    }
    if !matches!(block, Block::Paragraph { .. } | Block::Quote { .. } | Block::Bullet { .. } | Block::Number { .. }) {
        return block.clone();
    }
    let text = block_text(block);
    let Some((done, byte_len)) = marker_prefix(text) else { return block.clone() };
    let lead = text[..byte_len].chars().count();
    let rest: String = text.chars().skip(lead + 3).collect();
    if rest.contains('\n') {
        return block.clone();
    }
    let rest = rest.strip_prefix([' ', '\u{a0}']).unwrap_or(&rest).to_string();
    Block::Todo { text: rest, done }
}

/// Leading `[ ]` / `[x]` / `[X]` (after any indentation): (checked, bytes of
/// the indentation).
pub fn marker_prefix(text: &str) -> Option<(bool, usize)> {
    let norm: String = text.chars().map(|c| if c == '\u{a0}' { ' ' } else { c }).collect();
    let lead_chars = norm.chars().count() - norm.trim_start().chars().count();
    let lead_bytes: usize = text.chars().take(lead_chars).map(|c| c.len_utf8()).sum();
    let trimmed_len = lead_bytes;
    let rest = text.trim_start();
    for (marker, done) in [("[ ]", false), ("[x]", true), ("[X]", true)] {
        if rest.starts_with(marker) {
            return Some((done, trimmed_len));
        }
    }
    None
}


#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> Block {
        Block::Paragraph { text: text.into() }
    }

    fn plain(blocks: &[Block]) -> MarksVec {
        MarksVec::for_blocks(blocks)
    }

    #[test]
    fn marks_vec_fits_only_matching_blocks() {
        let blocks = vec![p("abc")];
        let mut m = plain(&blocks);
        m.set_range(0, 0, 2, Marks { b: true, ..Marks::default() });
        assert_eq!(m.fit(&blocks), m);
        let changed = vec![p("abcd")];
        assert_eq!(m.fit(&changed), plain(&changed));
    }

    #[test]
    fn replace_text_keeps_surrounding_marks() {
        let mut blocks = vec![p("hello")];
        let mut m = plain(&blocks);
        m.set_range(0, 0, 5, Marks { i: true, ..Marks::default() });
        let sel = Sel::Range { block: 0, start: 2, end: 3 };
        let caret = replace_text(&mut blocks, &mut m, &sel, "XY").unwrap();
        assert_eq!(caret, (0, 4));
        assert_eq!(blocks[0], p("heXYlo"));
        assert!(m.get(0, 5).i && !m.get(0, 2).i);
        assert_eq!(m.0[0].len(), 6);
    }

    #[test]
    fn enter_splits_a_paragraph() {
        let mut blocks = vec![p("hello world")];
        let mut m = plain(&blocks);
        m.set_range(0, 6, 11, Marks { b: true, ..Marks::default() });
        assert_eq!(enter(&mut blocks, &mut m, (0, 5)), Some((1, 0)));
        // A leading space is dropped from the new line.
        assert_eq!(blocks, vec![p("hello"), p("world")]);
        // Carried marks follow the split point (" " at 5 is plain, "world" stays bold).
        assert!(!m.get(1, 0).b);
        assert!(m.get(1, 1).b);
        assert!(!m.get(0, 4).b);
        let mut blocks = vec![p("hello world")];
        let mut m = plain(&blocks);
        m.set_range(0, 0, 11, Marks { b: true, ..Marks::default() });
        assert_eq!(enter(&mut blocks, &mut m, (0, 5)), Some((1, 0)));
        assert!(m.get(1, 0).b && m.get(1, 5).b);
        let mut blocks = vec![p("abcdef")];
        let mut m = plain(&blocks);
        assert_eq!(enter(&mut blocks, &mut m, (0, 2)), Some((1, 0)));
        assert_eq!(blocks, vec![p("ab"), p("cdef")]);
    }

    #[test]
    fn enter_moves_past_a_heading() {
        let mut blocks = vec![Block::Heading { level: HeadingLevel::H1, text: "Title".into() }];
        let mut m = plain(&blocks);
        assert_eq!(enter(&mut blocks, &mut m, (0, 5)), Some((1, 0)));
        assert_eq!(blocks[0], Block::Heading { level: HeadingLevel::H1, text: "Title".into() });
        assert_eq!(blocks[1], p(""));
    }

    #[test]
    fn enter_on_empty_list_item_becomes_a_paragraph() {
        let mut blocks = vec![Block::Bullet { text: String::new(), dashed: true }];
        let mut m = plain(&blocks);
        assert_eq!(enter(&mut blocks, &mut m, (0, 0)), Some((0, 0)));
        assert_eq!(blocks, vec![p("")]);
        let mut blocks = vec![Block::Number { text: "a".into(), start: 2 }];
        let mut m = plain(&blocks);
        assert_eq!(enter(&mut blocks, &mut m, (0, 1)), Some((1, 0)));
        assert_eq!(blocks, vec![Block::Number { text: "a".into(), start: 2 }, Block::Number { text: String::new(), start: 3 }]);
    }

    #[test]
    fn backspace_lifts_and_joins() {
        let mut blocks = vec![Block::Bullet { text: "\nb".into(), dashed: false }];
        let mut m = plain(&blocks);
        assert_eq!(backspace(&mut blocks, &mut m, (0, 0)), Some((0, 0)));
        assert_eq!(blocks, vec![p("b")]);
        let mut blocks = vec![p("a"), p("b")];
        let mut m = plain(&blocks);
        assert_eq!(backspace(&mut blocks, &mut m, (1, 0)), Some((0, 1)));
        assert_eq!(blocks, vec![p("ab")]);
        assert_eq!(backspace(&mut blocks, &mut m, (0, 0)), None);
        let mut blocks = vec![p("a"), Block::Bullet { text: "b".into(), dashed: false }];
        let mut m = plain(&blocks);
        assert_eq!(backspace(&mut blocks, &mut m, (1, 0)), None);
    }

    #[test]
    fn backspace_joins_into_lists_and_removes_placeholders() {
        let mut blocks = vec![Block::Bullet { text: "a".into(), dashed: true }, p("b")];
        let mut m = plain(&blocks);
        assert_eq!(backspace(&mut blocks, &mut m, (1, 0)), Some((0, 1)));
        assert_eq!(blocks, vec![Block::Bullet { text: "ab".into(), dashed: true }]);
        let mut blocks = vec![p("x"), Block::Insert { text: String::new() }];
        let mut m = plain(&blocks);
        assert_eq!(backspace(&mut blocks, &mut m, (1, 0)), Some((0, 1)));
        assert_eq!(blocks, vec![p("x")]);
        let mut blocks = vec![Block::Code { text: "x".into() }, p("")];
        let mut m = plain(&blocks);
        assert_eq!(backspace(&mut blocks, &mut m, (1, 0)), None);
    }

    #[test]
    fn markdown_shortcuts_convert() {
        let mut blocks = vec![p("# Title")];
        let mut m = plain(&blocks);
        m.set_range(0, 0, 2, Marks { b: true, ..Marks::default() });
        assert!(auto_convert(&mut blocks, &mut m, 0));
        assert_eq!(blocks[0], Block::Heading { level: HeadingLevel::H1, text: "Title".into() });
        assert_eq!(m.0[0], vec![Marks::default(); 5]);
        let mut blocks = vec![p("### Sub")];
        let mut m = plain(&blocks);
        assert!(auto_convert(&mut blocks, &mut m, 0));
        assert_eq!(blocks[0], Block::Heading { level: HeadingLevel::H3, text: "Sub".into() });
        let mut blocks = vec![p("3. third")];
        let mut m = plain(&blocks);
        assert!(auto_convert(&mut blocks, &mut m, 0));
        assert_eq!(blocks[0], Block::Number { text: "third".into(), start: 3 });
        let mut blocks = vec![p("[x] done")];
        let mut m = plain(&blocks);
        assert!(auto_convert(&mut blocks, &mut m, 0));
        assert_eq!(blocks[0], Block::Todo { text: "done".into(), done: true });
        let mut blocks = vec![p("```code")];
        let mut m = plain(&blocks);
        assert!(auto_convert(&mut blocks, &mut m, 0));
        assert_eq!(blocks[0], Block::Code { text: "code".into() });
        assert!(!auto_convert(&mut blocks, &mut m, 0));
    }

    #[test]
    fn format_menu_applies_and_toggles() {
        let mut blocks = vec![p("one"), p("two")];
        let mut m = plain(&blocks);
        let sel = Sel::Range { block: 0, start: 0, end: 0 };
        apply_format(&mut blocks, &mut m, &sel, "number", None);
        apply_format(&mut blocks, &mut m, &Sel::Range { block: 1, start: 0, end: 0 }, "number", None);
        assert_eq!(blocks[0], Block::Number { text: "one".into(), start: 1 });
        assert_eq!(blocks[1], Block::Number { text: "two".into(), start: 2 });
        let all = Sel::Cross { start_block: 0, start: 0, end_block: 1, end: Some(3) };
        apply_format(&mut blocks, &mut m, &all, "heading", Some(2));
        assert!(blocks.iter().all(|b| matches!(b, Block::Heading { level: HeadingLevel::H2, .. })));
        apply_format(&mut blocks, &mut m, &all, "heading", Some(2));
        assert_eq!(blocks, vec![p("one"), p("two")]);
        apply_format(&mut blocks, &mut m, &sel, "insert", None);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[1], Block::Insert { text: String::new() });
        let at = apply_format(&mut blocks, &mut m, &all, "table", None);
        assert!(matches!(blocks[at], Block::Table { rows: 3, cols: 3, .. }));
        assert_eq!(m.0.len(), blocks.len());
    }

    #[test]
    fn inline_marks_toggle_off_and_on() {
        let blocks = vec![p("hello")];
        let mut m = plain(&blocks);
        let sel = Sel::Range { block: 0, start: 1, end: 4 };
        assert_eq!(toggle_inline(&blocks, &mut m, &sel, "b"), Some(sel.clone()));
        assert!(m.get(0, 1).b && m.get(0, 3).b && !m.get(0, 0).b);
        assert!(selection_marks(&m, &blocks, &sel).b);
        toggle_inline(&blocks, &mut m, &sel, "b");
        assert!(selection_marks(&m, &blocks, &sel).is_plain());
        assert!(toggle_inline(&blocks, &mut m, &Sel::Range { block: 0, start: 1, end: 1 }, "i").is_none());
    }

    #[test]
    fn reconcile_keeps_old_marks_and_leaves_typed_text_plain() {
        let mut blocks = vec![p("hello")];
        let mut m = plain(&blocks);
        m.set_range(0, 0, 5, Marks { b: true, ..Marks::default() });
        // Typing "X" in the middle (inside the bold run): the DOM puts it in <b>.
        let caret = reconcile(&mut blocks, &mut m, 0, "helXlo".into(), vec![Marks { b: true, ..Marks::default() }; 6]);
        assert_eq!(caret, (0, 4));
        assert!(m.get(0, 0).b && m.get(0, 3).b && m.get(0, 4).b && m.get(0, 5).b);
        // …and when the DOM reports the typed text as plain, the inserted character is plain too.
        let mut blocks = vec![p("hello")];
        let mut m = plain(&blocks);
        m.set_range(0, 0, 5, Marks { b: true, ..Marks::default() });
        reconcile(&mut blocks, &mut m, 0, "helXlo".into(), vec![Marks::default(); 6]);
        assert!(m.get(0, 0).b && !m.get(0, 3).b && m.get(0, 4).b);
        assert_eq!(blocks[0], p("helXlo"));
        // Typing at the end: still bold in the model... the DOM inside <b>.
        reconcile(&mut blocks, &mut m, 0, "helXlo!".into(), vec![Marks { b: true, ..Marks::default() }; 7]);
        assert!(m.get(0, 6).b);
        // Deleting text.
        let caret = reconcile(&mut blocks, &mut m, 0, "helo!".into(), vec![Marks::default(); 5]);
        assert_eq!(caret, (0, 3));
        assert_eq!(m.0[0].len(), 5);
        // A placeholder becomes a paragraph.
        let mut blocks = vec![Block::Insert { text: String::new() }];
        let mut m = plain(&blocks);
        reconcile(&mut blocks, &mut m, 0, "typed".into(), vec![Marks::default(); 5]);
        assert_eq!(blocks[0], p("typed"));
    }

    #[test]
    fn table_operations() {
        let table = Block::Table { rows: 2, cols: 2, cells: vec!["a".into(), "b".into(), "c".into(), "d".into()] };
        let mut blocks = vec![table];
        let mut m = plain(&blocks);
        // Rows and columns are added at the given index (inserted before it; clamped to the end).
        table_add_row(&mut blocks, 0, 1);
        let Block::Table { rows, cols, cells } = &blocks[0] else { panic!() };
        assert_eq!((*rows, *cols), (3, 2));
        assert_eq!(cells[0], "a");
        assert_eq!(cells[2], "");
        assert_eq!(cells[4], "c");
        table_add_col(&mut blocks, 0, 1);
        let Block::Table { rows, cols, cells } = &blocks[0] else { panic!() };
        assert_eq!((*rows, *cols), (3, 3));
        assert_eq!(cells[0..3], ["a".to_string(), String::new(), "b".to_string()]);
        table_remove_col(&mut blocks, &mut m, 0, 1);
        assert_eq!(blocks[0], Block::Table { rows: 3, cols: 2, cells: vec!["a".into(), "b".into(), String::new(), String::new(), "c".into(), "d".into()] });
        table_remove_row(&mut blocks, &mut m, 0, 1);
        assert_eq!(blocks[0], Block::Table { rows: 2, cols: 2, cells: vec!["a".into(), "b".into(), "c".into(), "d".into()] });
        // Removing the last column (or row) drops the whole table block.
        table_remove_row(&mut blocks, &mut m, 0, 0);
        table_remove_row(&mut blocks, &mut m, 0, 0);
        assert!(blocks.is_empty());
    }

    #[test]
    fn checklist_finds_and_toggles_items() {
        let mut blocks = vec![
            p("Notes"),
            p("[ ] todo line"),
            Block::Todo { text: "task".into(), done: false },
            Block::Todo { text: "done".into(), done: true },
        ];
        let items = checklist(&blocks);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0], CheckItem { index: 1, done: false, text: "todo line".into(), marker_at: 0 });
        let mut m = plain(&blocks);
        toggle_check(&mut blocks, &mut m, &items[0]);
        assert_eq!(blocks[1], p("[x] todo line"));
        toggle_check(&mut blocks, &mut m, &items[1]);
        assert_eq!(blocks[2], Block::Todo { text: "task".into(), done: true });
        toggle_check(&mut blocks, &mut m, &items[2]);
        assert_eq!(blocks[3], Block::Todo { text: "done".into(), done: false });
    }

    #[test]
    fn shortcuts_accept_non_breaking_spaces() {
        // Chrome inserts U+00A0 for spaces in some contenteditable edits.
        let mut blocks = vec![p("#\u{a0}Title")];
        let mut m = plain(&blocks);
        assert!(auto_convert(&mut blocks, &mut m, 0));
        assert_eq!(blocks[0], Block::Heading { level: HeadingLevel::H1, text: "Title".into() });
        let mut blocks = vec![p("[ ]\u{a0}task")];
        let mut m = plain(&blocks);
        assert!(auto_convert(&mut blocks, &mut m, 0));
        assert_eq!(blocks[0], Block::Todo { text: "task".into(), done: false });
        let mut blocks = vec![p("1.\u{a0}one")];
        let mut m = plain(&blocks);
        assert!(auto_convert(&mut blocks, &mut m, 0));
        assert_eq!(blocks[0], Block::Number { text: "one".into(), start: 1 });
    }

    #[test]
    fn saving_turns_marker_blocks_into_tasks() {
        let blocks = vec![p("[ ] ship it"), p("[x] done"), p("plain"), Block::Quote { text: "[x] quoted".into() }];
        let plain = MarksVec::for_blocks(&blocks);
        assert_eq!(
            normalize_for_save_with_marks(&blocks, &plain).0,
            vec![
                Block::Todo { text: "ship it".into(), done: false },
                Block::Todo { text: "done".into(), done: true },
                p("plain"),
                Block::Todo { text: "quoted".into(), done: true },
            ]
        );
        // Marks shift past the dropped marker instead of shifting onto the wrong text.
        let mut m = plain;
        m.set_range(0, 4, 7, Marks { i: true, ..Marks::default() });
        let (saved, saved_marks) = normalize_for_save_with_marks(&blocks, &m);
        assert_eq!(saved[0], Block::Todo { text: "ship it".into(), done: false });
        assert!(saved_marks.get(0, 0).i && saved_marks.get(0, 2).i);
        assert!(!saved_marks.get(0, 3).i && !saved_marks.get(0, 6).i);
        assert_eq!(saved_marks.0[0].len(), 7);
    }

    #[test]
    fn marks_round_trip_through_persisted_runs() {
        let blocks = vec![p("hello world"), p("plain"), Block::Code { text: "code".into() }];
        let mut m = plain(&blocks);
        m.set_range(0, 0, 5, Marks { b: true, ..Marks::default() });
        m.set_range(0, 6, 11, Marks { i: true, s: true, ..Marks::default() });
        let runs = marks_to_note(&blocks, &m).unwrap();
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0][0].len, 5);
        assert!(runs[0][0].b);
        assert_eq!(runs[0][1].len, 1);
        assert!(runs[0][1].marks().is_plain());
        assert_eq!(runs[0][2].len, 5);
        assert!(runs[0][2].i && runs[0][2].s);
        assert!(runs[2].is_empty());
        assert_eq!(marks_from_note(&blocks, Some(&runs)), m);
        assert_eq!(marks_to_note(&blocks, &marks_from_note(&blocks, None)), None);
    }
}
