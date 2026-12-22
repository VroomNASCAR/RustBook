//! The rich note editor's DOM layer: renders blocks into a contenteditable
//! element, reads the caret/selection and edits back out of the DOM, and maps
//! model positions to DOM positions after a re-render.

use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement, Node, Range, Selection};

use rustbook_core::model::HeadingLevel;
use rustbook_core::{Block, Note};

use crate::dom;
use crate::editor::{self, Caret, Marks, MarksVec, Sel};
use crate::icons::icon;

pub const ROOT_ID: &str = "rt";

/// Rendering options: which block is being typed in (its caret marker), and
/// which table cell is highlighted while its menu is open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderOpts {
    pub focus: Option<usize>,
    pub sel_cell: Option<(usize, usize)>,
}

// ---- DOM basics ----------------------------------------------------------------

pub fn root() -> Option<Element> {
    dom::by_id(ROOT_ID)
}

fn node_element(node: &Node) -> Option<Element> {
    node.dyn_ref::<Element>().cloned().or_else(|| node.parent_element())
}

/// The nearest block element (`[data-b]`) inside the editor.
pub fn block_element(node: &Node) -> Option<Element> {
    let el = node_element(node)?.closest("[data-b]").ok().flatten()?;
    el.closest(&format!("#{ROOT_ID}")).ok().flatten()?;
    Some(el)
}

pub fn block_index(el: &Element) -> Option<usize> {
    el.get_attribute("data-b")?.parse().ok()
}

fn cell_index(el: &Element) -> Option<usize> {
    el.get_attribute("data-c")?.parse().ok()
}

pub fn block_el(index: usize) -> Option<Element> {
    root()?.query_selector(&format!("[data-b=\"{index}\"]")).ok().flatten()
}

pub fn viewport() -> (f64, f64) {
    let win = dom::window();
    let width = win.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(1024.0);
    let height = win.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(768.0);
    (width, height)
}

/// (left, top, width, height) of an element in viewport coordinates.
pub fn rect_of(el: &Element) -> (f64, f64, f64, f64) {
    let r = el.get_bounding_client_rect();
    (r.left(), r.top(), r.width(), r.height())
}

/// Bottom edge of the editor's header.
pub fn header_bottom() -> f64 {
    dom::query(".editor-bar").map(|el| rect_of(&el).1 + rect_of(&el).3).unwrap_or(0.0)
}

pub fn is_focused() -> bool {
    root().map(|r| dom::is_active(&r)).unwrap_or(false)
}

pub fn focus_editor() {
    if let Some(editor) = dom::by_id("editor") {
        if let Some(html) = editor.dyn_ref::<HtmlElement>() {
            let _ = html.focus();
        }
    }
}

// ---- marks in the DOM ------------------------------------------------------------

fn marks_from_attrs(el: &Element) -> Marks {
    Marks {
        b: el.has_attribute("data-b"),
        i: el.has_attribute("data-i"),
        u: el.has_attribute("data-u"),
        s: el.has_attribute("data-s"),
        code: el.has_attribute("data-m"),
        quote: el.has_attribute("data-p"),
    }
}

const SPAN_TAGS: [&str; 6] = ["B", "I", "U", "S", "CODE", "Q"];

/// Marks of the innermost marked span around `node` (none outside a span).
fn span_marks(node: &Node) -> Marks {
    let mut cur = node.dyn_ref::<Element>().cloned().or_else(|| node.parent_element());
    while let Some(el) = cur {
        if el.class_list().contains("rt-block") || el.id() == ROOT_ID || el.has_attribute("data-c") {
            return Marks::default();
        }
        if SPAN_TAGS.contains(&el.tag_name().as_str()) {
            return marks_from_attrs(&el);
        }
        cur = el.parent_element();
    }
    Marks::default()
}

fn open_tag(m: &Marks) -> Vec<&'static str> {
    let mut out = Vec::new();
    if m.b {
        out.push("b");
    }
    if m.i {
        out.push("i");
    }
    if m.u {
        out.push("u");
    }
    if m.s {
        out.push("s");
    }
    if m.code {
        out.push("code");
    }
    if m.quote {
        out.push("quote");
    }
    out
}

fn open_html(name: &str) -> &'static str {
    match name {
        "b" => "<b>",
        "i" => "<i>",
        "u" => "<u>",
        "s" => "<s>",
        "code" => r#"<code class="rt-mono">"#,
        _ => r#"<q class="rt-iquote">"#,
    }
}

fn close_html(name: &str) -> &'static str {
    match name {
        "b" => "</b>",
        "i" => "</i>",
        "u" => "</u>",
        "s" => "</s>",
        "code" => "</code>",
        _ => "</q>",
    }
}

/// Render block text with inline marks and `<br>` line breaks.
pub fn render_text(text: &str, marks: &[Marks]) -> String {
    let mut out = String::new();
    let mut stack: Vec<&'static str> = Vec::new();
    for (i, ch) in text.chars().enumerate() {
        let want = open_tag(marks.get(i).unwrap_or(&Marks::default()));
        while stack.last().map(|n| !want.contains(n)).unwrap_or(false) {
            if let Some(name) = stack.pop() {
                out.push_str(close_html(name));
            }
        }
        for name in want {
            if !stack.contains(&name) {
                out.push_str(open_html(name));
                stack.push(name);
            }
        }
        if ch == '\n' {
            out.push_str("<br>");
        } else {
            out.push_str(&dom::esc(&ch.to_string()));
        }
    }
    while let Some(name) = stack.pop() {
        out.push_str(close_html(name));
    }
    out
}

/// Number shown on a numbered item, continuing the run of items above it.
fn numbering_of(blocks: &[Block], index: usize) -> u32 {
    let Some(Block::Number { start, .. }) = blocks.get(index) else { return 1 };
    for j in (0..index).rev() {
        match &blocks[j] {
            Block::Number { start: ps, text } => return ps + text.matches('\n').count() as u32 + 1,
            Block::Paragraph { text } if text.trim().is_empty() => continue,
            Block::Insert { text } if text.is_empty() => continue,
            _ => break,
        }
    }
    *start
}

pub fn render_blocks_html(blocks: &[Block], marks: &MarksVec, opts: &RenderOpts) -> String {
    let mut out = String::new();
    for (i, block) in blocks.iter().enumerate() {
        let text = editor::block_text(block);
        let m = marks.0.get(i).cloned().unwrap_or_default();
        let f = if opts.focus == Some(i) { r#" data-focus="1""# } else { "" };
        let inner = render_text(text, &m);
        let html = match block {
            Block::Heading { level, .. } => match level {
                HeadingLevel::H1 => format!(r#"<h1 class="rt-block rt-title" data-b="{i}"{f}>{inner}</h1>"#),
                HeadingLevel::H2 => format!(r#"<h2 class="rt-block rt-heading" data-b="{i}"{f}>{inner}</h2>"#),
                HeadingLevel::H3 => format!(r#"<h3 class="rt-block rt-subheading" data-b="{i}"{f}>{inner}</h3>"#),
            },
            Block::Paragraph { .. } => format!(r#"<p class="rt-block rt-para" data-b="{i}"{f} data-ph="Start writing…">{inner}</p>"#),
            Block::Insert { .. } => {
                format!(r#"<div class="rt-block rt-para rt-insert" data-b="{i}"{f} data-ph="Start writing here…"><br></div>"#)
            }
            Block::Bullet { dashed, .. } => format!(
                r#"<div class="rt-block rt-item {cls}" data-b="{i}"{f}>{inner}</div>"#,
                cls = if *dashed { "rt-dash" } else { "rt-bullet" }
            ),
            Block::Number { .. } => format!(
                r#"<div class="rt-block rt-item rt-number" data-b="{i}"{f} data-n="{}">{inner}</div>"#,
                numbering_of(blocks, i)
            ),
            Block::Todo { done, .. } => format!(
                r#"<div class="rt-block rt-item rt-todo{cls}" data-b="{i}"{f} role="checkbox" aria-checked="{done}" title="Click the box to toggle">{inner}</div>"#,
                cls = if *done { " is-done" } else { "" },
            ),
            Block::Quote { .. } => format!(r#"<blockquote class="rt-block rt-quote" data-b="{i}"{f}>{inner}</blockquote>"#),
            Block::Code { .. } => format!(r#"<div class="rt-block rt-code" data-b="{i}"{f}>{inner}</div>"#),
            Block::Table { rows, cols, cells } => {
                let mut table = String::from(r#"<table class="rt-table"><tbody>"#);
                for r in 0..*rows {
                    table.push_str("<tr>");
                    for c in 0..*cols {
                        let idx = (r * *cols + c) as usize;
                        let cell = cells.get(idx).cloned().unwrap_or_default();
                        let selected = opts.sel_cell == Some((i, idx));
                        table.push_str(&format!(
                            r#"<td class="rt-cell" data-c="{idx}"{sel}>{}</td>"#,
                            dom::esc(&cell).replace('\n', "<br>"),
                            sel = if selected { r#" data-selected="1""# } else { "" }
                        ));
                    }
                    table.push_str("</tr>");
                }
                table.push_str("</tbody></table>");
                format!(
                    r#"<div class="rt-block rt-table-wrap" data-b="{i}"{f}>{table}<div class="rt-table-bar" contenteditable="false"><button type="button" class="rt-chip" data-action="table-row" data-idx="{i}">{plus} Row</button><button type="button" class="rt-chip" data-action="table-col" data-idx="{i}">{plus} Column</button><button type="button" class="rt-chip" data-action="table-remove" data-idx="{i}">Delete table</button></div></div>"#,
                    plus = icon("plus", 12, ""),
                )
            }
        };
        out.push_str(&html);
    }
    out
}

// ---- selection ----------------------------------------------------------------------

pub fn document_selection() -> Option<Selection> {
    dom::window().get_selection().ok().flatten()
}

pub fn current_range() -> Option<Range> {
    let selection = document_selection()?;
    if selection.range_count() == 0 {
        return None;
    }
    selection.get_range_at(0).ok()
}


fn text_len(node: &Node) -> usize {
    if node.node_type() == Node::TEXT_NODE {
        editor::char_len(&node.text_content().unwrap_or_default())
    } else {
        0
    }
}

fn subtree_text(node: &Node) -> usize {
    if node.node_type() == Node::TEXT_NODE {
        return editor::char_len(&node.text_content().unwrap_or_default());
    }
    if let Some(el) = node.dyn_ref::<Element>() {
        if el.class_list().contains("rt-marker") {
            return 0;
        }
        if el.tag_name() == "BR" {
            return 1;
        }
    }
    let children = node.child_nodes();
    let mut total = 0;
    for i in 0..children.length() {
        if let Some(child) = children.item(i) {
            total += subtree_text(&child);
        }
    }
    total
}

/// Characters of text before `node` among its siblings and its ancestors'
/// siblings, up to and excluding the scope's own content.
fn text_before_in_ancestors(node: &Node, scope: &Node) -> usize {
    if node.is_same_node(Some(scope)) {
        return 0;
    }
    let mut total = 0usize;
    let mut current = node.clone();
    while let Some(parent) = current.parent_node() {
        let mut sibling = current.previous_sibling();
        while let Some(s) = sibling {
            total += subtree_text(&s);
            sibling = s.previous_sibling();
        }
        if parent.is_same_node(Some(scope)) {
            break;
        }
        current = parent;
    }
    total
}

/// Text offset (in characters) of the DOM point `(node, offset)` inside
/// `scope` (a block or a table cell).
fn point_to_offset(scope: &Element, node: &Node, offset: u32) -> usize {
    let scope_node: Node = scope.clone().into();
    let mut total = text_before_in_ancestors(node, &scope_node);
    if node.node_type() == Node::TEXT_NODE {
        let text = node.text_content().unwrap_or_default();
        let chars = text.chars().take(offset as usize).count();
        return total + chars;
    }
    // Between the children of an element that is (possibly nested in) scope.
    let children = node.child_nodes();
    for i in 0..offset.min(children.length()) {
        if let Some(child) = children.item(i) {
            total += subtree_text(&child);
        }
    }
    total
}

/// Length of a block in model units (table: its cell count).
pub fn model_len(blocks: &[Block], index: usize) -> usize {
    blocks.get(index).map(editor::model_len).unwrap_or(0)
}

fn scope_of(block_el: &Element, node: &Node) -> Element {
    node.dyn_ref::<Element>()
        .and_then(|e| e.closest("[data-c]").ok().flatten())
        .unwrap_or_else(|| block_el.clone())
}

/// Where a DOM point sits in the model: (block, char or cell index).
fn model_point(blocks: &[Block], node: &Node, offset: u32) -> Option<(usize, usize)> {
    let block_el = block_element(node)?;
    let block = block_index(&block_el)?;
    let scope = scope_of(&block_el, node);
    if scope.has_attribute("data-c") {
        return Some((block, cell_index(&scope)?));
    }
    Some((block, point_to_offset(&scope, node, offset).min(model_len(blocks, block))))
}

/// Resolve the DOM selection to a model selection.
pub fn read_sel(blocks: &[Block]) -> Option<Sel> {
    let range = current_range()?;
    let start_node = range.start_container().ok()?;
    let end_node = range.end_container().ok()?;
    let (start_offset, end_offset) = (range.start_offset().ok()?, range.end_offset().ok()?);
    let (sb, sch) = model_point(blocks, &start_node, start_offset)?;
    let (eb, ech) = model_point(blocks, &end_node, end_offset)?;
    if sb == eb {
        return Some(Sel::Range { block: sb, start: sch, end: ech });
    }
    if range.collapsed() {
        return None;
    }
    // Ending at the end of the previous block counts as a boundary at the start of the next one.
    let end = if ech == 0 && end_offset == 0 && end_node.node_type() == Node::ELEMENT_NODE { Some(0) } else { Some(ech.max(1)) };
    Some(Sel::Cross { start_block: sb, start: sch, end_block: eb, end })
}

// ---- model positions -> DOM positions -------------------------------------------

fn place_point(node: Node, offset: u32) {
    if let Some(selection) = document_selection() {
        let _ = selection.set_position_with_offset(Some(&node), offset);
    }
}

fn set_extent(node: Node, offset: u32, focus_node: Node, focus_offset: u32) {
    if let Some(selection) = document_selection() {
        let _ = selection.set_base_and_extent(&node, offset, &focus_node, focus_offset);
    }
}

/// One piece of a block's text in the DOM: a text node, or a `<br>` line break
/// (stored as the parent element and the break's child index).
#[derive(Clone)]
enum TextItem {
    Text(Node, usize),
    Br(Node, usize),
}

/// All text items under `container`, in document order, with their lengths in
/// characters (`<br>` counts as one newline character).
fn text_items(container: &Node) -> Vec<TextItem> {
    let mut out = Vec::new();
    fn collect(node: &Node, out: &mut Vec<TextItem>) {
        if node.node_type() == Node::TEXT_NODE {
            let len = text_len(node);
            if len > 0 {
                out.push(TextItem::Text(node.clone(), len));
            }
            return;
        }
        if let Some(el) = node.dyn_ref::<Element>() {
            // Markers (bullets, numbers, checkboxes) are UI, not note text.
            if el.class_list().contains("rt-marker") || el.get_attribute("contenteditable").as_deref() == Some("false") {
                return;
            }
            if el.tag_name() == "BR" {
                if let Some(parent) = node.parent_node() {
                    if let Some(index) = child_index(&parent, node) {
                        out.push(TextItem::Br(parent, index));
                    }
                }
                return;
            }
        }
        let list = node.child_nodes();
        for i in 0..list.length() {
            if let Some(child) = list.item(i) {
                collect(&child, out);
            }
        }
    }
    let list = container.child_nodes();
    for i in 0..list.length() {
        if let Some(child) = list.item(i) {
            collect(&child, &mut out);
        }
    }
    out
}

fn child_index(parent: &Node, child: &Node) -> Option<usize> {
    let list = parent.child_nodes();
    for i in 0..list.length() {
        if let Some(item) = list.item(i) {
            if item.is_same_node(Some(child)) {
                return Some(i as usize);
            }
        }
    }
    None
}

fn item_len(item: &TextItem) -> usize {
    match item {
        TextItem::Text(_, len) => *len,
        TextItem::Br(_, _) => 1,
    }
}

/// The DOM point for model offset `ch` inside `container`.
fn point_for(container: &Node, ch: usize) -> Option<(Node, u32)> {
    let items = text_items(container);
    if items.is_empty() {
        return None;
    }
    let mut acc = 0usize;
    for item in &items {
        let len = item_len(item);
        if ch <= acc + len {
            let inside = ch - acc;
            return Some(match item {
                TextItem::Text(node, _) => (node.clone(), text_offset_units(node, inside)),
                TextItem::Br(parent, index) => (parent.clone(), (index + if inside > 0 { 1 } else { 0 }) as u32),
            });
        }
        acc += len;
    }
    Some(match items.last()? {
        TextItem::Text(node, len) => (node.clone(), text_offset_units(node, *len)),
        TextItem::Br(parent, index) => (parent.clone(), (index + 1) as u32),
    })
}

fn text_offset_units(node: &Node, chars: usize) -> u32 {
    let text = node.text_content().unwrap_or_default();
    text.chars().take(chars).map(|c| c.len_utf16()).sum::<usize>() as u32
}

fn text_block_container(block_el: &Element) -> Element {
    block_el.clone()
}

/// Place the caret at a model position. Offsets strictly inside a text run
/// go inside that run's text node; offsets at run boundaries, block edges and
/// in empty blocks are left to the browser (start/end of the block), whose
/// typing behavior there is what people expect.
pub fn place_caret(blocks: &[Block], caret: Caret) {
    let (bi, ch) = caret;
    let Some(el) = block_el(bi) else { return };
    focus_editor();
    if let Some(Block::Table { rows, cols, .. }) = blocks.get(bi) {
        let count = (*rows * *cols) as usize;
        if let Some(cell) = el.query_selector(&format!("[data-c=\"{}\"]", ch.min(count.saturating_sub(1)))).ok().flatten() {
            place_point(cell.into(), 0);
        }
        return;
    }
    let container = text_block_container(&el);
    let container_node: Node = container.clone().into();
    if let Some((node, offset)) = point_for(&container_node, ch) {
        place_point(node, offset);
        return;
    }
    // Empty block: the caret goes after the (non-editable) marker, if any;
    // before the first child would be outside the editable text.
    let after = if container.first_element_child().map(|c| c.class_list().contains("rt-marker")).unwrap_or(false) { 1 } else { 0 };
    place_point(container_node, after);
}


/// Restore a full selection (range or cross-block) after a re-render.
pub fn place_sel(blocks: &[Block], sel: &Sel) {
    focus_editor();
    match sel {
        Sel::Range { block, start, end } => {
            let len = model_len(blocks, *block);
            let start = (*start).min(len);
            let end = (*end).min(len);
            let Some(el) = block_el(*block) else { return };
            if start == end || matches!(blocks.get(*block), Some(Block::Table { .. })) {
                place_caret(blocks, (*block, start));
                return;
            }
            let Some(s) = point_at(&el, blocks, *block, start) else { return };
            let Some(e) = point_at(&el, blocks, *block, end) else { return };
            set_extent(s.0, s.1, e.0, e.1);
        }
        Sel::Cross { start_block, start, end_block, end } => {
            let Some(s_el) = block_el(*start_block) else { return };
            let Some(e_el) = block_el(*end_block) else { return };
            let s_len = model_len(blocks, *start_block);
            let e_len = model_len(blocks, *end_block);
            let target = match end {
                Some(0) => 0,
                Some(limit) => (*limit).min(e_len),
                None => e_len,
            };
            let Some(s) = point_at(&s_el, blocks, *start_block, (*start).min(s_len)) else { return };
            let Some(e) = point_at(&e_el, blocks, *end_block, target) else { return };
            set_extent(s.0, s.1, e.0, e.1);
        }
        Sel::Blocks { first } => {
            place_caret(blocks, (*first, 0));
        }
    }
}

/// A DOM point for a model position (tables: the cell's start).
fn point_at(el: &Element, blocks: &[Block], bi: usize, ch: usize) -> Option<(Node, u32)> {
    if let Some(Block::Table { rows, cols, .. }) = blocks.get(bi) {
        let count = (*rows * *cols) as usize;
        let cell = el.query_selector(&format!("[data-c=\"{}\"]", ch.min(count.saturating_sub(1)))).ok().flatten()?;
        return Some((cell.into(), 0));
    }
    let container = text_block_container(el);
    let container_node: Node = container.into();
    point_for(&container_node, ch)
}

/// The position floating bars anchor to: the selection's start when its
/// rect is usable, else its start line box, else the caret's block.
pub fn anchor_position() -> Option<(f64, f64, f64)> {
    let range = current_range()?;
    let r = range.get_bounding_client_rect();
    if r.width() > 0.0 && r.height() > 0.0 {
        return Some((r.left(), r.top(), r.bottom()));
    }
    let node = range.start_container().ok()?;
    let el = block_element(&node)?;
    let r = el.get_bounding_client_rect();
    if r.height() > 0.0 {
        return Some((r.left(), r.top(), r.bottom()));
    }
    let container = node_element(&node)?;
    let r = container.get_bounding_client_rect();
    Some((r.left(), r.top(), r.bottom()))
}

/// Whether the document's selection is inside the editor.
pub fn selection_in_editor() -> bool {
    let Some(selection) = document_selection() else { return false };
    let Some(node) = selection.focus_node() else { return false };
    let Some(el) = node_element(&node) else { return false };
    el.closest(&format!("#{ROOT_ID}")).ok().flatten().is_some()
}


/// Page-up/down-relative visibility scroll for a position, keeping roughly a
/// third of the block visible.
pub fn scroll_block_into_view(blocks: &[Block], bi: usize) {
    let Some(el) = block_el(bi) else { return };
    let _ = blocks;
    let header = header_bottom();
    let (_, vh) = viewport();
    let r = el.get_bounding_client_rect();
    if r.bottom() > vh - 80.0 {
        dom::window().scroll_by_with_x_and_y(0.0, r.bottom() - vh + 120.0);
    } else if r.top() < header + 10.0 {
        dom::window().scroll_by_with_x_and_y(0.0, r.top() - header - 40.0);
    }
}

// ---- DOM reads ---------------------------------------------------------------------

/// Element text with line breaks as "\n" (table cells).
pub fn cell_text(el: &Element) -> String {
    fn walk(node: &Node, out: &mut String) {
        if node.node_type() == Node::TEXT_NODE {
            out.push_str(&node.text_content().unwrap_or_default());
            return;
        }
        if let Some(el) = node.dyn_ref::<Element>() {
            if el.tag_name() == "BR" {
                out.push('\n');
                return;
            }
        }
        let list = node.child_nodes();
        for i in 0..list.length() {
            if let Some(child) = list.item(i) {
                walk(&child, out);
            }
        }
        if let Some(el) = node.dyn_ref::<Element>() {
            if el.tag_name() == "DIV" || el.tag_name() == "P" {
                out.push('\n');
            }
        }
    }
    let mut out = String::new();
    walk(&el.clone().into(), &mut out);
    out.strip_suffix('\n').filter(|s| !s.is_empty()).unwrap_or(&out).to_string()
}

/// The visible text and per-character marks of a text block: its text with
/// `<br>` as `\n`, and each character's marks from its innermost span.
pub fn read_block_runs(block_el: &Element) -> (String, Vec<Marks>) {
    let container = text_block_container(block_el);
    let mut text = String::new();
    let mut marks = Vec::new();
    fn walk(node: &Node, text: &mut String, marks: &mut Vec<Marks>) {
        if node.node_type() == Node::TEXT_NODE {
            for ch in node.text_content().unwrap_or_default().chars() {
                text.push(ch);
                marks.push(span_marks(node));
            }
            return;
        }
        if let Some(el) = node.dyn_ref::<Element>() {
            if el.tag_name() == "BR" {
                text.push('\n');
                marks.push(span_marks(node));
                return;
            }
            // Markers (bullets, numbers, checkboxes) are UI, not note text.
            if el.class_list().contains("rt-marker") || el.get_attribute("contenteditable").as_deref() == Some("false") {
                return;
            }
        }
        let list = node.child_nodes();
        for i in 0..list.length() {
            if let Some(child) = list.item(i) {
                walk(&child, text, marks);
            }
        }
    }
    let list = container.child_nodes();
    for i in 0..list.length() {
        if let Some(child) = list.item(i) {
            walk(&child, &mut text, &mut marks);
        }
    }
    (text, marks)
}

/// The DOM text of a text block (what the editor shows, line breaks as \n).
pub fn dom_text(block_el: &Element) -> String {
    read_block_runs(block_el).0
}

/// Update every table's cells from the DOM.
pub fn read_tables(blocks: &mut [Block]) {
    for (i, block) in blocks.iter_mut().enumerate() {
        if let Block::Table { cells, .. } = block {
            let Some(el) = block_el(i) else { continue };
            let Ok(nodes) = el.query_selector_all(".rt-cell") else { continue };
            for c in 0..nodes.length() {
                if let Some(node) = nodes.item(c).and_then(|n| n.dyn_ref::<Element>().cloned()) {
                    if let Some(idx) = cell_index(&node) {
                        if let Some(slot) = cells.get_mut(idx) {
                            *slot = cell_text(&node);
                        }
                    }
                }
            }
        }
    }
}

/// Read the whole editor back from the DOM into blocks and marks. Used when
/// the browser edited the block structure natively (cross-block deletes,
/// drags, pastes), where the model's block list no longer lines up.
pub fn dom_blocks() -> Option<(Vec<Block>, MarksVec)> {
    let root = root()?;
    let mut blocks = Vec::new();
    let mut marks = MarksVec(Vec::new());
    let children = root.child_nodes();
    for i in 0..children.length() {
        let Some(node) = children.item(i) else { continue };
        let Ok(el) = node.dyn_into::<Element>() else { continue };
        if !el.class_list().contains("rt-block") {
            continue;
        }
        if el.class_list().contains("rt-table-wrap") {
            blocks.push(read_table_block(&el));
            marks.0.push(Vec::new());
            continue;
        }
        let (text, m) = read_block_runs(&el);
        let classes = el.class_list();
        let block = if classes.contains("rt-title") {
            Block::Heading { level: HeadingLevel::H1, text }
        } else if classes.contains("rt-heading") {
            Block::Heading { level: HeadingLevel::H2, text }
        } else if classes.contains("rt-subheading") {
            Block::Heading { level: HeadingLevel::H3, text }
        } else if classes.contains("rt-bullet") {
            Block::Bullet { text, dashed: false }
        } else if classes.contains("rt-dash") {
            Block::Bullet { text, dashed: true }
        } else if classes.contains("rt-number") {
            let start = el.get_attribute("data-n").and_then(|v| v.parse::<u32>().ok()).unwrap_or(1);
            Block::Number { text, start }
        } else if classes.contains("rt-todo") {
            Block::Todo { text, done: classes.contains("is-done") }
        } else if classes.contains("rt-quote") {
            Block::Quote { text }
        } else if classes.contains("rt-code") {
            Block::Code { text }
        } else {
            Block::Paragraph { text }
        };
        marks.0.push(m);
        blocks.push(block);
    }
    Some((blocks, marks))
}

/// Number of block elements currently in the editor.
pub fn dom_block_count() -> usize {
    root().and_then(|r| r.query_selector_all(":scope > .rt-block").ok()).map(|l| l.length() as usize).unwrap_or(0)
}

fn read_table_block(el: &Element) -> Block {
    let nodes = el.query_selector_all(".rt-cell").ok();
    let mut cells: Vec<String> = Vec::new();
    if let Some(nodes) = nodes {
        for i in 0..nodes.length() {
            if let Some(cell) = nodes.item(i).and_then(|n| n.dyn_into::<Element>().ok()) {
                cells.push(cell_text(&cell));
            }
        }
    }
    // Every rendered table is a full rectangle: (0 rows if anything odd).
    let cols = el.query_selector("tr").ok().flatten().map(|tr| tr.query_selector_all(".rt-cell").map(|l| l.length() as u32).unwrap_or(0)).unwrap_or(0);
    let rows = if cols > 0 { (cells.len() as u32 + cols - 1) / cols } else { 0 };
    Block::Table { rows, cols, cells }
}


/// Replace the editor's HTML; returns false when it already matches.
pub fn set_editor_html(html: &str) -> bool {
    let Some(root) = root() else { return false };
    if root.inner_html() == html {
        return false;
    }
    dom::set_html(&root, html);
    true
}




/// Block data for a plain note converted to blocks when it was formatted.
pub fn plain_to_blocks(note_title: &str, note_body: &str) -> Vec<Block> {
    rustbook_core::rich::blocks_of(&Note::plain("", note_title, note_body))
}