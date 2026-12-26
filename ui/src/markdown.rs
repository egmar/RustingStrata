//! A small markdown renderer for chat replies: block structure (paragraphs,
//! bullets, ordered lists, one level of nested list items, blockquotes,
//! headers, code fences, tables) plus inline formatting (bold, italic, strikethrough,
//! code spans, links), mapped to reactor's `RichText` so messages render with
//! wrapping. Deliberately a subset — no images.
//!
//! Block constructs beyond plain paragraphs:
//! - ordered lists (`1. `, `2. ` …): consecutive items are renumbered
//!   sequentially from the first item's source numeral, so a model emitting
//!   `1. 1. 1.` still renders 1, 2, 3; any non-list line (blank lines
//!   included) ends the run and the next run starts from its own source
//!   numeral; numerals are capped at four digits;
//! - nested items: a `- `/`* ` (or `N. `) line indented by two or more
//!   spaces (a tab counts as two) directly under a list item renders as one
//!   indented nesting level; indentation without a list parent stays a
//!   top-level item, and deeper indentation is not tracked (one level only);
//! - blockquotes (`>` lines): consecutive `>` lines merge into one quoted
//!   block whose lines stay separate (LineBreak inlines); the caller renders
//!   it with a left accent border and muted text. Only one `>` level is
//!   stripped — `> > x` keeps the inner `>` literal.
//! - pipe tables (GFM): a header row, a separator row (`|---|---|`, with
//!   optional `:` alignment markers) and body rows parse into
//!   [`Block::Table`] only when the separator row is valid and matches the
//!   header's cell count, so prose containing `a | b` stays a paragraph.
//!   Ragged body rows are padded with empty cells and excess cells dropped
//!   (GFM); `\|` yields a literal pipe, while a pipe inside a code span
//!   still splits the cell unless escaped. The caller renders the table as
//!   a monospace aligned grid (see [`table_grid`]); tables inside
//!   blockquotes or list items are not recognized.
//!
//! Inline styling levers are limited by windows-reactor 0.101: `RichTextRun`
//! exposes only bold/italic (no font family, color, underline, strikethrough
//! or click handlers — verified against the crate source), so:
//! - code spans render **bold with their backticks retained**: no monospace
//!   font override exists, the backticks are the unambiguous "this is code"
//!   signal, and the bold weight keeps a closed span distinct from an
//!   unclosed literal marker;
//! - strikethrough renders each character (spaces included, so multi-word
//!   spans show one continuous line) followed by U+0336 COMBINING LONG STROKE
//!   OVERLAY (present in Segoe UI); copied text carries the marks;
//! - links use `RichTextInline::Hyperlink`, which reactor renders as a native
//!   WinUI `Hyperlink` with `NavigateUri` set: accent-colored, underlined,
//!   and a click opens the URL in the default browser (epic #4 open
//!   question 7, default proposal). Only absolute http(s) URLs with a valid
//!   authority become hyperlinks; anything else stays literal so a malformed
//!   model-emitted URL can never break the rich-text render.
//!
//! Emphasis constructs (`**bold**`, `*italic*`, `_italic_`, `~~strike~~`)
//! nest: their content is scanned recursively and the styles accumulate
//! (bold containing italic renders as a bold+italic run). Candidate closers
//! are tried left to right and the first whose content scans without an
//! unclosed opener of the same delimiter family wins, which resolves common
//! nesting (`**bold *italic***`, `*italic **bold***`) the way CommonMark
//! does. Code spans and link labels are atomic — their content stays
//! literal — and deeply ambiguous nesting degrades to literal text rather
//! than mangled markers. Scanning is bounded (depth, candidates per closer,
//! total steps) so degenerate input cannot hang the UI.

use windows_reactor::{RichText, RichTextHyperlink, RichTextInline, RichTextRun};

use crate::artifacts::{self, Artifact};
// Issue #75 orchestrator ruling A: markdown header sizes are named
// content-typography exceptions (theme::MD_H1/H2/H3), sizes unchanged at
// 20/18/16 — markdown renders user content, not app chrome.
use crate::theme::{MD_H1, MD_H2, MD_H3};

/// Rich text for one block, plus whether any inline is a hyperlink.
///
/// WinUI hyperlinks do not receive clicks while `RichTextBlock` text
/// selection is enabled (microsoft/microsoft-ui-xaml#6215), so the chat view
/// disables selection on blocks where `has_link` is true.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineText {
    pub rich: RichText,
    pub has_link: bool,
}

/// One block of a parsed message.
#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    /// Body text with inline formatting.
    Paragraph(InlineText),
    /// A `- `/`* ` list item; the rich text already carries the `• ` prefix run.
    Bullet(InlineText),
    /// An ordered list item (`1. ` …); the rich text carries the `N. ` prefix
    /// run with the numeral assigned by the parser (see [`parse`]).
    Ordered(InlineText),
    /// One nesting level: an indented list line under a parent list item; the
    /// rich text carries the marker prefix run (`– ` for bullets, the source
    /// `N. ` for ordered) and the caller indents the block.
    NestedBullet(InlineText),
    /// A blockquote: consecutive `>` lines merged into one block, lines kept
    /// separate by `LineBreak` inlines; the caller renders a left accent
    /// border and muted text.
    Quote(InlineText),
    /// A GFM pipe table; the caller renders it as a monospace aligned grid
    /// (see [`table_grid`]).
    Table(Table),
    /// `#`/`##`/`###` header; the f64 is the font size.
    Header(InlineText, f64),
    /// Fenced code block; rendered by the caller as a card with a language
    /// badge and a copy button (issue #58).
    Code(CodeBlock),
    /// A previewable fence (html/htm/svg/xml); rendered as an artifact card
    /// by the caller, inline at the fence's source position.
    Artifact(Artifact),
}

/// One fenced code block that is not previewable: the fence language
/// (lowercased, possibly empty) and the raw block text without the fences.
/// Issue #58: the caller renders this as a card with a language badge and a
/// copy-to-clipboard button, so the language is kept here instead of being
/// discarded like it was when the variant held only the code string.
#[derive(Clone, Debug, PartialEq)]
pub struct CodeBlock {
    pub lang: String,
    pub code: String,
}

impl CodeBlock {
    /// The header badge label: the uppercased language, or a neutral "code"
    /// when the fence had no language (issue #58).
    pub fn badge_label(&self) -> String {
        if self.lang.is_empty() {
            "code".to_string()
        } else {
            self.lang.to_uppercase()
        }
    }
}

/// A GFM pipe table: header cells, per-column alignment from the separator
/// row, and body rows normalized to the header's column count (ragged rows
/// padded with empty cells, excess cells dropped — GFM behavior).
#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub header: Vec<TableCell>,
    pub align: Vec<ColumnAlign>,
    pub rows: Vec<Vec<TableCell>>,
}

/// One table cell: the inline-scanned rich text plus its plain-text
/// flattening (markers resolved, code-span backticks retained, hyperlink
/// labels kept) for renderings without inline styling levers, such as the
/// monospace grid. `RichText`'s fields are crate-private to reactor, so the
/// flattening happens here while the runs are still a plain vector.
#[derive(Clone, Debug, PartialEq)]
pub struct TableCell {
    pub rich: InlineText,
    pub text: String,
}

/// Column alignment from the separator row: `:---` left, `---:` right,
/// `:--:` center, `---` default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnAlign {
    Default,
    Left,
    Center,
    Right,
}

/// Parse markdown text into display blocks in a single pass, keeping fenced
/// code blocks at their source position: previewable fences (html/htm/svg/xml)
/// become [`Block::Artifact`] cards, every other fence a [`Block::Code`].
/// Ordered items are renumbered sequentially within a consecutive run (see
/// the module docs); indented list lines directly under a list item become
/// [`Block::NestedBullet`]; consecutive `>` lines merge into one
/// [`Block::Quote`]; a header line followed by a valid separator row becomes
/// [`Block::Table`]. Pure function: the chat view renders the returned blocks
/// in order.
pub fn parse(md: &str) -> Vec<Block> {
    let lines: Vec<&str> = md.lines().collect();
    let mut blocks = Vec::new();
    let mut paragraph = String::new();
    let mut in_code = false;
    let mut lang = String::new();
    let mut code = String::new();
    // Numeral for the next ordered item in the current run; `None` outside an
    // ordered run. Nested list lines do not break the run.
    let mut ordered_next: Option<u32> = None;
    // Accumulated `>` line contents; consecutive quote lines merge into one
    // Block::Quote, flushed when a non-quote line arrives.
    let mut quote_lines: Vec<String> = Vec::new();

    macro_rules! flush_paragraph {
        () => {
            if !paragraph.trim().is_empty() {
                blocks.push(Block::Paragraph(inline(paragraph.trim())));
            }
            paragraph.clear();
        };
    }
    macro_rules! flush_quote {
        () => {
            if !quote_lines.is_empty() {
                blocks.push(Block::Quote(quote_inline(&quote_lines)));
                quote_lines.clear();
            }
        };
    }

    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("```") {
            if in_code {
                blocks.push(fence_block(
                    std::mem::take(&mut lang),
                    std::mem::take(&mut code),
                ));
                in_code = false;
            } else {
                flush_paragraph!();
                flush_quote!();
                ordered_next = None;
                lang = rest.trim().to_lowercase();
                in_code = true;
            }
            i += 1;
            continue;
        }
        if in_code {
            if !code.is_empty() {
                code.push('\n');
            }
            code.push_str(line);
            i += 1;
            continue;
        }
        if trimmed.is_empty() {
            flush_paragraph!();
            flush_quote!();
            ordered_next = None;
            i += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('>') {
            flush_paragraph!();
            ordered_next = None;
            // One optional space after the `>` marker; only one `>` level is
            // stripped, so `> > x` keeps the inner `>` literal.
            quote_lines
                .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            i += 1;
            continue;
        }
        flush_quote!();
        if let Some(rest) = trimmed.strip_prefix("### ") {
            flush_paragraph!();
            ordered_next = None;
            blocks.push(Block::Header(inline_bold(rest), MD_H3));
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            flush_paragraph!();
            ordered_next = None;
            blocks.push(Block::Header(inline_bold(rest), MD_H2));
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            flush_paragraph!();
            ordered_next = None;
            blocks.push(Block::Header(inline_bold(rest), MD_H1));
        } else if let Some((num, rest)) = ordered_marker(trimmed) {
            flush_paragraph!();
            let (mut runs, has_link) = inline_runs(rest);
            if indent_width(line) >= 2 && last_is_list_item(&blocks) {
                // Nested ordered item: keep the source numeral (numbering
                // across nesting levels is ill-defined, so no renumbering).
                runs.insert(
                    0,
                    RichTextInline::Run(RichTextRun::plain(format!("{num}. "))),
                );
                blocks.push(Block::NestedBullet(InlineText {
                    rich: RichText::single_paragraph(runs),
                    has_link,
                }));
            } else {
                let numeral = ordered_next.unwrap_or(num);
                ordered_next = Some(numeral + 1);
                runs.insert(
                    0,
                    RichTextInline::Run(RichTextRun::plain(format!("{numeral}. "))),
                );
                blocks.push(Block::Ordered(InlineText {
                    rich: RichText::single_paragraph(runs),
                    has_link,
                }));
            }
        } else if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            flush_paragraph!();
            let (mut runs, has_link) = inline_runs(rest);
            if indent_width(line) >= 2 && last_is_list_item(&blocks) {
                runs.insert(0, RichTextInline::Run(RichTextRun::plain("– ")));
                blocks.push(Block::NestedBullet(InlineText {
                    rich: RichText::single_paragraph(runs),
                    has_link,
                }));
            } else {
                ordered_next = None;
                runs.insert(0, RichTextInline::Run(RichTextRun::plain("• ")));
                blocks.push(Block::Bullet(InlineText {
                    rich: RichText::single_paragraph(runs),
                    has_link,
                }));
            }
        } else if let Some((table, consumed)) = try_table(&lines, i) {
            // A valid header + separator pair starts a table; tables can
            // interrupt a paragraph (GFM), so this is checked before the
            // line is accumulated as paragraph text. Header/list/quote
            // lines win over table detection (checked above).
            flush_paragraph!();
            ordered_next = None;
            blocks.push(Block::Table(table));
            i += consumed;
            continue;
        } else {
            ordered_next = None;
            if !paragraph.is_empty() {
                paragraph.push(' ');
            }
            paragraph.push_str(trimmed);
        }
        i += 1;
    }
    if in_code && !code.is_empty() {
        blocks.push(fence_block(lang, code));
    }
    flush_paragraph!();
    flush_quote!();
    blocks
}

/// Leading whitespace width of a raw line; a tab counts as two spaces.
/// Two or more means "indented" for nesting purposes.
fn indent_width(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 2 } else { 1 })
        .sum()
}

/// True when the last emitted block is a list item, i.e. an indented list
/// line here would have a parent to nest under.
fn last_is_list_item(blocks: &[Block]) -> bool {
    matches!(
        blocks.last(),
        Some(Block::Bullet(_) | Block::Ordered(_) | Block::NestedBullet(_))
    )
}

/// `N. ` ordered-list marker on a trimmed line: the source numeral (one to
/// four digits) and the item text. Anything else (no digits, no `. `, more
/// than four digits) is not a marker and stays paragraph text.
fn ordered_marker(trimmed: &str) -> Option<(u32, &str)> {
    let digits = trimmed
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let rest = trimmed[digits..].strip_prefix(". ")?;
    let num = trimmed[..digits].parse().ok()?;
    Some((num, rest))
}

/// Merge accumulated quote lines into one block: lines stay separate via
/// `LineBreak` inlines and each line's content is inline-scanned.
fn quote_inline(lines: &[String]) -> InlineText {
    let mut runs = Vec::new();
    let mut has_link = false;
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            runs.push(RichTextInline::LineBreak);
        }
        let (mut line_runs, line_has_link) = inline_runs(line);
        has_link |= line_has_link;
        runs.append(&mut line_runs);
    }
    InlineText {
        rich: RichText::single_paragraph(runs),
        has_link,
    }
}

/// Plan how one fenced block renders: previewable languages become artifact
/// cards, everything else a plain code block keeping its language for the
/// badge (issue #58).
fn fence_block(lang: String, code: String) -> Block {
    if artifacts::is_previewable(&lang) {
        Block::Artifact(Artifact { lang, code })
    } else {
        Block::Code(CodeBlock { lang, code })
    }
}

// ----- tables -----

/// True when the line contains at least one unescaped pipe. Backslash runs
/// are counted for parity: an odd run escapes the pipe, an even run leaves
/// it a delimiter.
fn has_unescaped_pipe(line: &str) -> bool {
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let mut run = 1usize;
            while chars.peek() == Some(&'\\') {
                chars.next();
                run += 1;
            }
            if run % 2 == 1 && chars.peek() == Some(&'|') {
                chars.next();
            }
            continue;
        }
        if c == '|' {
            return true;
        }
    }
    false
}

/// Split a table row into trimmed cells on unescaped pipes. A leading pipe
/// and an unescaped trailing pipe are row syntax, not empty cells; `\|`
/// yields a literal `|` inside the cell; other backslashes stay literal.
fn split_row(line: &str) -> Vec<String> {
    let mut s = line.trim();
    if let Some(rest) = s.strip_prefix('|') {
        s = rest;
    }
    if s.ends_with('|') {
        let backslashes = s[..s.len() - 1]
            .chars()
            .rev()
            .take_while(|c| *c == '\\')
            .count();
        if backslashes % 2 == 0 {
            s = &s[..s.len() - 1];
        }
    }
    let mut cells: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let mut run = 1usize;
            while chars.peek() == Some(&'\\') {
                chars.next();
                run += 1;
            }
            if run % 2 == 1 && chars.peek() == Some(&'|') {
                cur.push('|');
                chars.next();
            } else {
                for _ in 0..run {
                    cur.push('\\');
                }
            }
        } else if c == '|' {
            cells.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    cells.push(cur);
    cells.into_iter().map(|c| c.trim().to_string()).collect()
}

/// Parse one separator-row cell (`:---`, `---:`, `:--:`, `---`) into its
/// column alignment. Anything else (empty, no hyphen, other characters)
/// returns `None` and invalidates the whole separator row.
fn sep_align(cell: &str) -> Option<ColumnAlign> {
    let c = cell.trim();
    let (left, rest) = match c.strip_prefix(':') {
        Some(r) => (true, r),
        None => (false, c),
    };
    let (right, core) = match rest.strip_suffix(':') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    if core.is_empty() || !core.chars().all(|ch| ch == '-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => ColumnAlign::Center,
        (true, false) => ColumnAlign::Left,
        (false, true) => ColumnAlign::Right,
        (false, false) => ColumnAlign::Default,
    })
}

/// Scan one cell's text inline, keeping both the rich runs and a plain-text
/// flattening for renderings without inline styling levers.
fn scan_cell(text: &str) -> TableCell {
    let (runs, has_link) = inline_runs(text);
    let mut plain = String::new();
    for inline in &runs {
        match inline {
            RichTextInline::Run(r) => plain.push_str(&r.text),
            RichTextInline::Hyperlink(h) => plain.push_str(&h.text),
            RichTextInline::LineBreak => plain.push(' '),
        }
    }
    TableCell {
        rich: InlineText {
            rich: RichText::single_paragraph(runs),
            has_link,
        },
        text: plain,
    }
}

/// Try to parse a table whose header row is `lines[i]`. Returns the table
/// and the number of lines consumed (header + separator + body rows).
/// Requires a valid separator row on the next line with the same cell count
/// as the header (GFM) — that requirement is what keeps prose containing
/// `a | b` from parsing as a table. Body rows are the following non-blank
/// lines that contain an unescaped pipe and do not open another block
/// construct; ragged rows are padded with empty cells and excess cells
/// dropped (GFM).
fn try_table(lines: &[&str], i: usize) -> Option<(Table, usize)> {
    let header_line = lines.get(i)?.trim();
    let sep_line = lines.get(i + 1)?.trim();
    if header_line.is_empty() || sep_line.is_empty() {
        return None;
    }
    if !has_unescaped_pipe(header_line) || !has_unescaped_pipe(sep_line) {
        return None;
    }
    let header_cells = split_row(header_line);
    let sep_cells = split_row(sep_line);
    if header_cells.is_empty() || header_cells.len() != sep_cells.len() {
        return None;
    }
    let mut align = Vec::with_capacity(sep_cells.len());
    for cell in &sep_cells {
        align.push(sep_align(cell)?);
    }
    let header = header_cells.iter().map(|c| scan_cell(c)).collect();
    let mut rows: Vec<Vec<TableCell>> = Vec::new();
    let mut j = i + 2;
    while j < lines.len() {
        let line = lines[j].trim();
        if line.is_empty() || !has_unescaped_pipe(line) {
            break;
        }
        // Another block construct starts here; GFM breaks the table at the
        // first block-level structure.
        if line.starts_with("```")
            || line.starts_with('>')
            || line.starts_with("### ")
            || line.starts_with("## ")
            || line.starts_with("# ")
            || line.starts_with("- ")
            || line.starts_with("* ")
            || ordered_marker(line).is_some()
        {
            break;
        }
        let mut cells = split_row(line);
        cells.resize_with(header_cells.len(), String::new);
        cells.truncate(header_cells.len());
        rows.push(cells.iter().map(|c| scan_cell(c)).collect());
        j += 1;
    }
    Some((Table { header, align, rows }, j - i))
}

/// The monospace grid rendering of a table: the padded header line, the
/// column rule, and one padded line per body row. Columns are separated by
/// U+2502 and the rule uses U+2500/U+253C (all present in Consolas).
/// Column widths come from the widest cell — display-width aware, so CJK
/// stays aligned — capped at `max(16, 88 / columns)` so one long cell
/// cannot blow out every row; the separator row's alignment is honored via
/// the pad direction. Limitation: a cell wider than the cap overflows its
/// column and its row wraps with misaligned continuation lines in the chat
/// bubble (wrapping is preferred over clipping: the transcript scrolls
/// vertically only).
pub struct TableGrid {
    pub header: String,
    pub rule: String,
    pub rows: Vec<String>,
}

/// Approximate row width (in display cells) that fits the chat bubble at
/// Consolas 12.5, and the minimum column cap.
const GRID_ROW_BUDGET: usize = 88;
const GRID_COL_CAP_MIN: usize = 16;

pub fn table_grid(t: &Table) -> TableGrid {
    let ncols = t.header.len();
    let cap = GRID_COL_CAP_MIN.max(GRID_ROW_BUDGET / ncols.max(1));
    let mut widths = vec![1usize; ncols];
    for (c, w) in widths.iter_mut().enumerate() {
        let mut widest = display_width(&t.header[c].text);
        for row in &t.rows {
            widest = widest.max(display_width(&row[c].text));
        }
        *w = widest.clamp(1, cap);
    }
    let line = |cells: &[TableCell]| -> String {
        cells
            .iter()
            .enumerate()
            .map(|(c, cell)| pad_cell(&cell.text, widths[c], t.align[c]))
            .collect::<Vec<_>>()
            .join(" \u{2502} ")
    };
    // The rule puts U+253C exactly under each U+2502: the first and last
    // segments span their column plus one separator space, middle segments
    // plus two (the spaces on both sides of the pipe).
    let mut rule = String::new();
    for (c, w) in widths.iter().enumerate() {
        if c > 0 {
            rule.push('\u{253c}');
        }
        let seg = if ncols == 1 {
            *w
        } else if c == 0 || c == ncols - 1 {
            w + 1
        } else {
            w + 2
        };
        rule.push_str(&"\u{2500}".repeat(seg));
    }
    TableGrid {
        header: line(&t.header),
        rule,
        rows: t.rows.iter().map(|r| line(r)).collect(),
    }
}

/// Pad a cell to its column width honoring the column alignment: right pads
/// on the left, center splits the padding, left/default pad on the right.
/// Cells already at or over the width pass through unchanged — the column
/// cap lets long cells overflow rather than truncate content.
fn pad_cell(text: &str, width: usize, align: ColumnAlign) -> String {
    let w = display_width(text);
    if w >= width {
        return text.to_string();
    }
    let pad = width - w;
    match align {
        ColumnAlign::Right => format!("{}{text}", " ".repeat(pad)),
        ColumnAlign::Center => {
            let left = pad / 2;
            format!("{}{text}{}", " ".repeat(left), " ".repeat(pad - left))
        }
        ColumnAlign::Default | ColumnAlign::Left => format!("{text}{}", " ".repeat(pad)),
    }
}

/// Approximate display width of a string in a monospace font: combining
/// marks (including the U+0336 strikethrough overlay) count zero, CJK /
/// emoji / fullwidth ranges count two, everything else one. Exotic scripts
/// may be off by a cell.
fn display_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

fn char_width(c: char) -> usize {
    let u = c as u32;
    if (0x0300..=0x036f).contains(&u)
        || (0x1ab0..=0x1aff).contains(&u)
        || (0x1dc0..=0x1dff).contains(&u)
        || (0x20d0..=0x20ff).contains(&u)
        || (0xfe20..=0xfe2f).contains(&u)
    {
        return 0;
    }
    if (0x1100..=0x115f).contains(&u)
        || (0x2e80..=0xa4cf).contains(&u)
        || (0xac00..=0xd7a3).contains(&u)
        || (0xf900..=0xfaff).contains(&u)
        || (0xfe30..=0xfe4f).contains(&u)
        || (0xff00..=0xff60).contains(&u)
        || (0xffe0..=0xffe6).contains(&u)
        || (0x1f300..=0x1faff).contains(&u)
        || (0x20000..=0x3fffd).contains(&u)
    {
        return 2;
    }
    1
}

// ----- inline scanning -----

/// Bounds that keep degenerate input (e.g. thousands of stars) from hanging
/// the UI: nesting depth, closer candidates tried per construct, and a total
/// step budget shared by the whole scan.
const MAX_DEPTH: usize = 8;
const MAX_CANDIDATES: usize = 16;
const STEP_BUDGET: usize = 50_000;

/// Inline style accumulated while scanning nested emphasis.
#[derive(Clone, Copy, Default)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
}

/// Delimiter family; openers only close against closers of the same family.
#[derive(Clone, Copy, PartialEq)]
enum Family {
    Star,
    Underscore,
    Tilde,
}

/// The emphasis constructs.
#[derive(Clone, Copy, PartialEq)]
enum Em {
    Bold,
    ItalicStar,
    ItalicUnderscore,
    Strike,
}

impl Em {
    fn opener(self) -> &'static str {
        match self {
            Em::Bold => "**",
            Em::ItalicStar => "*",
            Em::ItalicUnderscore => "_",
            Em::Strike => "~~",
        }
    }

    fn family(self) -> Family {
        match self {
            Em::Bold | Em::ItalicStar => Family::Star,
            Em::ItalicUnderscore => Family::Underscore,
            Em::Strike => Family::Tilde,
        }
    }

    fn apply(self, s: Style) -> Style {
        match self {
            Em::Bold => Style { bold: true, ..s },
            Em::ItalicStar | Em::ItalicUnderscore => Style { italic: true, ..s },
            Em::Strike => Style { strike: true, ..s },
        }
    }

    /// Opening flanking: `prev` is the char before the opener, `next` the
    /// first char after it.
    fn opener_ok(self, prev: Option<char>, next: Option<char>) -> bool {
        match self {
            Em::Bold | Em::Strike => next.is_some_and(|c| !c.is_whitespace()),
            Em::ItalicStar => next.is_some_and(|c| !c.is_whitespace() && c != '*'),
            Em::ItalicUnderscore => {
                next.is_some_and(|c| !c.is_whitespace() && c != '_')
                    && prev.is_none_or(|p| !p.is_alphanumeric() && p != '_')
            }
        }
    }

    /// Closer flanking at byte index `close` in `text`.
    fn closer_ok(self, text: &str, close: usize) -> bool {
        let prev = text[..close].chars().next_back();
        let next = text[close + self.opener().len()..].chars().next();
        match self {
            Em::Bold | Em::Strike | Em::ItalicStar => prev.is_some_and(|c| !c.is_whitespace()),
            Em::ItalicUnderscore => {
                prev.is_some_and(|c| !c.is_whitespace() && c != '_')
                    && next.is_none_or(|c| !c.is_alphanumeric())
            }
        }
    }
}

/// Outcome of scanning a span of text.
struct Scan {
    runs: Vec<RichTextInline>,
    has_link: bool,
    unclosed_star: bool,
    unclosed_underscore: bool,
    unclosed_tilde: bool,
}

impl Scan {
    fn unclosed(&self, family: Family) -> bool {
        match family {
            Family::Star => self.unclosed_star,
            Family::Underscore => self.unclosed_underscore,
            Family::Tilde => self.unclosed_tilde,
        }
    }

    fn mark_unclosed(&mut self, family: Family) {
        match family {
            Family::Star => self.unclosed_star = true,
            Family::Underscore => self.unclosed_underscore = true,
            Family::Tilde => self.unclosed_tilde = true,
        }
    }

    fn absorb(&mut self, inner: Scan) {
        self.has_link |= inner.has_link;
        self.unclosed_star |= inner.unclosed_star;
        self.unclosed_underscore |= inner.unclosed_underscore;
        self.unclosed_tilde |= inner.unclosed_tilde;
        self.runs.extend(inner.runs);
    }
}

/// Result of trying to match one emphasis construct.
enum EmMatch {
    /// Opener flanking invalid: the marker is ordinary literal text.
    Literal,
    /// Valid opener that found no acceptable closer.
    Unclosed,
    /// Matched: bytes consumed and the content's scan.
    Matched(usize, Scan),
}

/// Build a run carrying the accumulated style. Strikethrough is applied to
/// the text itself because `RichTextRun` has no strike flag.
fn make_run(text: &str, style: Style) -> RichTextInline {
    let text = if style.strike { struck(text) } else { text.to_string() };
    RichTextInline::Run(RichTextRun {
        text,
        is_bold: style.bold,
        is_italic: style.italic,
    })
}

/// Scan `text` left to right into rich-text runs carrying `style`, recursing
/// into emphasis content. Unclosed or invalid markers stay literal,
/// contiguous with the surrounding plain text.
fn scan(text: &str, style: Style, depth: usize, budget: &mut usize) -> Scan {
    let mut out = Scan {
        runs: Vec::new(),
        has_link: false,
        unclosed_star: false,
        unclosed_underscore: false,
        unclosed_tilde: false,
    };
    if depth > MAX_DEPTH || *budget == 0 {
        if !text.is_empty() {
            out.runs.push(make_run(text, style));
        }
        return out;
    }
    let mut plain_start = 0usize;
    let mut i = 0usize;
    while i < text.len() {
        *budget = (*budget).saturating_sub(1);
        if *budget == 0 {
            break;
        }
        let rest = &text[i..];
        let ch = rest.chars().next().unwrap();

        // Atomic constructs first: code spans and links take their content
        // literally (nothing inside them is scanned).
        if ch == '`' {
            if let Some((consumed, content)) = match_code(rest) {
                if i > plain_start {
                    out.runs.push(make_run(&text[plain_start..i], style));
                }
                let code_style = Style {
                    bold: true,
                    italic: style.italic,
                    strike: style.strike,
                };
                out.runs.push(make_run(&format!("`{content}`"), code_style));
                i += consumed;
                plain_start = i;
                continue;
            }
            i += 1;
            continue;
        }
        if ch == '[' {
            if let Some((consumed, label, url)) = match_link(rest) {
                if i > plain_start {
                    out.runs.push(make_run(&text[plain_start..i], style));
                }
                out.runs.push(RichTextInline::Hyperlink(RichTextHyperlink {
                    text: label.to_string(),
                    uri: url.to_string(),
                }));
                out.has_link = true;
                i += consumed;
                plain_start = i;
                continue;
            }
            i += 1;
            continue;
        }

        let em = match ch {
            '*' if rest.starts_with("**") => Some(Em::Bold),
            '*' => Some(Em::ItalicStar),
            '~' if rest.starts_with("~~") => Some(Em::Strike),
            '_' => Some(Em::ItalicUnderscore),
            _ => None,
        };
        if let Some(em) = em {
            match match_emphasis(text, i, em, style, depth, budget) {
                EmMatch::Matched(consumed, inner) => {
                    if i > plain_start {
                        out.runs.push(make_run(&text[plain_start..i], style));
                    }
                    out.absorb(inner);
                    i += consumed;
                    plain_start = i;
                    continue;
                }
                EmMatch::Unclosed => out.mark_unclosed(em.family()),
                EmMatch::Literal => {}
            }
        }
        i += ch.len_utf8();
    }
    if plain_start < text.len() {
        out.runs.push(make_run(&text[plain_start..], style));
    }
    out
}

/// Try to match the emphasis construct `em` opened at byte index `i`.
/// Candidate closers are tried left to right; a candidate is accepted when
/// its content scans without an unclosed opener of the same delimiter family.
/// That is what resolves nested constructs the way CommonMark does (e.g.
/// `**bold *italic***` keeps the italic inside the bold instead of leaving a
/// stray star). Returns `Literal` when the opener's flanking is invalid and
/// `Unclosed` when it is valid but no closer was acceptable.
fn match_emphasis(
    text: &str,
    i: usize,
    em: Em,
    style: Style,
    depth: usize,
    budget: &mut usize,
) -> EmMatch {
    let opener = em.opener();
    let open = opener.len();
    let rest = &text[i..];
    let prev = text[..i].chars().next_back();
    let next = rest[open..].chars().next();
    if !em.opener_ok(prev, next) {
        return EmMatch::Literal;
    }
    let content_start = i + open;
    let mut search = content_start;
    for _ in 0..MAX_CANDIDATES {
        *budget = (*budget).saturating_sub(1);
        if *budget == 0 {
            return EmMatch::Unclosed;
        }
        let Some(rel) = text[search..].find(opener) else {
            return EmMatch::Unclosed;
        };
        let close = search + rel;
        search = close + 1;
        if close == content_start {
            continue;
        }
        if !em.closer_ok(text, close) {
            continue;
        }
        // A single-star closer that is the second half of a `**` pair which
        // itself validly opens bold must not steal the pair's second star.
        if em == Em::ItalicStar && text[..close].chars().next_back() == Some('*') {
            let pair_prev = text[..close].chars().rev().nth(1);
            let pair_next = text[close + 1..].chars().next();
            if Em::Bold.opener_ok(pair_prev, pair_next) {
                continue;
            }
        }
        let inner = scan(&text[content_start..close], em.apply(style), depth + 1, budget);
        if !inner.unclosed(em.family()) {
            return EmMatch::Matched(close + open - i, inner);
        }
    }
    EmMatch::Unclosed
}

/// `` `code` `` — bytes consumed and the inner content (literal).
fn match_code(rest: &str) -> Option<(usize, &str)> {
    let close = rest[1..].find('`')? + 1;
    let content = &rest[1..close];
    if content.is_empty() {
        return None;
    }
    Some((close + 1, content))
}

/// `[text](url)` — bytes consumed, the label and the URL. The destination
/// scans balanced parentheses (CommonMark behavior), so URLs like
/// `https://en.wikipedia.org/wiki/Foo_(bar)` survive intact. The URL must be
/// openable, otherwise the whole construct stays literal.
fn match_link(rest: &str) -> Option<(usize, &str, &str)> {
    let close_text = rest[1..].find(']')? + 1;
    let label = &rest[1..close_text];
    if label.is_empty() {
        return None;
    }
    let after = rest[close_text + 1..].strip_prefix('(')?;
    let mut depth = 0usize;
    let mut end = None;
    for (off, ch) in after.char_indices() {
        match ch {
            '(' => {
                depth += 1;
                if depth > 32 {
                    return None;
                }
            }
            ')' => {
                if depth == 0 {
                    end = Some(off);
                    break;
                }
                depth -= 1;
            }
            c if c.is_whitespace() || c.is_control() => return None,
            _ => {}
        }
    }
    let close_paren = end?;
    let url = &after[..close_paren];
    if !is_openable_url(url) {
        return None;
    }
    Some((close_text + 1 + 1 + close_paren + 1, label, url))
}

/// True for absolute http(s) URLs the shell can open. Validates the
/// authority (host, optional numeric port, optional userinfo, IPv6 literals)
/// and rejects whitespace, control characters and URI-hostile characters, so
/// a malformed model-emitted URL stays literal instead of making
/// `Uri::CreateUri` fail inside the reactor's render pass.
fn is_openable_url(url: &str) -> bool {
    let rest = match url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        Some(r) => r,
        None => return false,
    };
    if rest
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "<>\"{}|\\^`".contains(c))
    {
        return false;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = if let Some(bracketed) = hostport.strip_prefix('[') {
        let Some(close) = bracketed.find(']') else {
            return false;
        };
        let host = &hostport[..close + 2];
        let port = bracketed[close + 1..].strip_prefix(':');
        (host, port)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        }
    };
    let host_ok = if host.starts_with('[') {
        host.len() > 2 && host.ends_with(']')
    } else {
        !host.is_empty() && host.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
    };
    if !host_ok {
        return false;
    }
    match port {
        Some(p) => !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()),
        None => true,
    }
}

/// Strikethrough workaround: `RichTextRun` has no strikethrough flag, so each
/// character — spaces included, so multi-word spans show one continuous
/// line — is followed by U+0336 COMBINING LONG STROKE OVERLAY (present in
/// Segoe UI). Limitation: copied text carries the combining marks.
fn struck(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    for ch in text.chars() {
        out.push(ch);
        out.push('\u{0336}');
    }
    out
}

/// Parse inline markup into rich-text runs plus whether any hyperlink was
/// emitted. Supported constructs: `` `code` `` (bold, backticks retained),
/// `**bold**`, `*italic*`, `_italic_` (word-flanked so `__init__` and
/// `snake_case` stay literal), `~~strike~~` (U+0336 per char) and
/// `[text](url)` (hyperlink for openable http(s) URLs, else literal).
/// Emphasis nests; code spans and link labels are atomic; unclosed or
/// invalid markers stay literal.
pub fn inline_runs(text: &str) -> (Vec<RichTextInline>, bool) {
    let mut budget = STEP_BUDGET;
    let result = scan(text, Style::default(), 0, &mut budget);
    (result.runs, result.has_link)
}

/// Parse inline spans into a single-paragraph rich text plus the hyperlink
/// flag (see [`InlineText`]).
pub fn inline(text: &str) -> InlineText {
    let (runs, has_link) = inline_runs(text);
    InlineText {
        rich: RichText::single_paragraph(runs),
        has_link,
    }
}

/// Like [`inline`], but every run is bold (headers; RichTextBlock has no
/// font-weight property of its own). Hyperlinks pass through unchanged.
pub fn inline_bold(text: &str) -> InlineText {
    let (runs, has_link) = inline_runs(text);
    let runs = runs
        .into_iter()
        .map(|i| match i {
            RichTextInline::Run(mut r) => {
                r.is_bold = true;
                RichTextInline::Run(r)
            }
            other => other,
        })
        .collect::<Vec<_>>();
    InlineText {
        rich: RichText::single_paragraph(runs),
        has_link,
    }
}

/// Remove fenced code blocks from text (they render as artifact cards instead).
// Kept for other callers per issue #51: the chat view no longer strips fences
// (`parse` keeps them in place), and the unit test below still exercises this.
#[allow(dead_code)]
pub fn strip_fences(md: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    for line in md.lines() {
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_blocks() {
        let md = "# Title\n\nSome **bold** text.\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 5);
        assert!(matches!(&blocks[0], Block::Header(_, 20.0)));
        assert!(matches!(&blocks[1], Block::Paragraph(_)));
        assert!(matches!(&blocks[2], Block::Bullet(_)));
        assert!(matches!(&blocks[3], Block::Bullet(_)));
        assert!(matches!(&blocks[4], Block::Code(c) if c.code == "fn main() {}" && c.lang == "rust"));
    }

    #[test]
    fn header_levels_map_to_font_sizes() {
        // Issue #67 gap: only `#` was asserted (incidentally, in
        // parses_blocks); pin all three levels, that a deeper `#` run is
        // not a header, and that header text renders fully bold.
        let blocks = parse("# one\n\n## two\n\n### three\n\n#### four");
        assert_eq!(blocks.len(), 4);
        assert!(matches!(&blocks[0], Block::Header(_, 20.0)));
        assert!(matches!(&blocks[1], Block::Header(_, 18.0)));
        assert!(matches!(&blocks[2], Block::Header(_, 16.0)));
        // `####` matches no header prefix — it stays paragraph text.
        assert!(matches!(&blocks[3], Block::Paragraph(_)));
        // Header runs all render bold (inline_bold), markers resolved.
        let blocks = parse("# Title **bold**");
        let Block::Header(t, _) = &blocks[0] else {
            panic!("expected a header, got {:?}", blocks[0])
        };
        let dbg = format!("{t:?}");
        assert!(dbg.contains("text: \"Title \""), "{dbg}");
        assert!(dbg.contains("text: \"bold\""), "{dbg}");
        assert!(!dbg.contains("is_bold: false"), "{dbg}");
    }

    #[test]
    fn inline_bold_and_code_spans() {
        let dbg = format!("{:?}", inline("a **b** c `d` e"));
        assert!(dbg.contains("text: \"a \""), "{dbg}");
        assert!(
            dbg.contains("text: \"b\", is_bold: true, is_italic: false"),
            "{dbg}"
        );
        // Code spans keep their backticks and render bold: RichTextRun has no
        // monospace/font lever, so the backticks are the code signal and the
        // weight separates a closed span from an unclosed literal marker.
        assert!(
            dbg.contains("text: \"`d`\", is_bold: true, is_italic: false"),
            "{dbg}"
        );
        assert!(!dbg.contains("is_italic: true"), "{dbg}");
    }

    #[test]
    fn unclosed_markers_stay_literal() {
        let dbg = format!("{:?}", inline("a **b"));
        assert!(dbg.contains("a **b"), "{dbg}");
        assert!(!dbg.contains("is_bold: true"));
    }

    #[test]
    fn italic_star_and_underscore() {
        let dbg = format!("{:?}", inline("a *i* b _j_ c"));
        assert!(
            dbg.contains("text: \"i\", is_bold: false, is_italic: true"),
            "{dbg}"
        );
        assert!(
            dbg.contains("text: \"j\", is_bold: false, is_italic: true"),
            "{dbg}"
        );
    }

    #[test]
    fn underscore_intraword_stays_literal() {
        let dbg = format!("{:?}", inline("call __init__ and snake_case_name"));
        assert!(!dbg.contains("is_italic: true"), "{dbg}");
        assert!(dbg.contains("__init__"), "{dbg}");
        assert!(dbg.contains("snake_case_name"), "{dbg}");
    }

    #[test]
    fn strikethrough_renders_combining_stroke() {
        let dbg = format!("{:?}", inline("a ~~s~~ b"));
        // U+0336 COMBINING LONG STROKE OVERLAY follows the struck character;
        // Debug escapes it as \u{336}.
        assert!(
            dbg.contains("text: \"s\\u{336}\", is_bold: false, is_italic: false"),
            "{dbg}"
        );
    }

    #[test]
    fn strikethrough_spans_words_with_a_continuous_line() {
        let dbg = format!("{:?}", inline("~~x y~~"));
        // Spaces are stroked too, so a multi-word span shows one line.
        assert!(dbg.contains("x\\u{336} \\u{336}y\\u{336}"), "{dbg}");
    }

    #[test]
    fn links_render_as_hyperlink_inlines() {
        let t = inline("see [docs](https://example.com/x) now");
        let dbg = format!("{t:?}");
        assert!(
            dbg.contains("Hyperlink(RichTextHyperlink { text: \"docs\", uri: \"https://example.com/x\" })"),
            "{dbg}"
        );
        assert!(t.has_link, "{dbg}");
    }

    #[test]
    fn link_destination_balances_parentheses() {
        let t = inline("[t](https://en.wikipedia.org/wiki/Foo_(bar))");
        let dbg = format!("{t:?}");
        assert!(
            dbg.contains("uri: \"https://en.wikipedia.org/wiki/Foo_(bar)\""),
            "{dbg}"
        );
        assert!(!dbg.contains("text: \")\""), "{dbg}");
        assert!(t.has_link, "{dbg}");
    }

    #[test]
    fn non_openable_link_urls_stay_literal() {
        for src in [
            "[t](u)",
            "[t](ftp://example.com)",
            "[t](https://)",
            "[t](https://exa mple.com)",
            "[t](https://example.com:abc)",
        ] {
            let t = inline(src);
            let dbg = format!("{t:?}");
            assert!(!dbg.contains("Hyperlink"), "{src}: {dbg}");
            assert!(!t.has_link, "{src}: {dbg}");
            assert!(dbg.contains(&format!("text: \"{src}\"")), "{src}: {dbg}");
        }
    }

    #[test]
    fn unclosed_new_constructs_stay_literal() {
        let src = "a *b _c ~~d `e [f](https://x";
        let dbg = format!("{:?}", inline(src));
        assert!(dbg.contains(&format!("text: \"{src}\"")), "{dbg}");
        assert!(!dbg.contains("is_bold: true"), "{dbg}");
        assert!(!dbg.contains("is_italic: true"), "{dbg}");
        assert!(!dbg.contains("Hyperlink"), "{dbg}");
    }

    #[test]
    fn all_five_constructs_render_distinctly() {
        let t = inline("*i* **b** ~~s~~ `c` [t](https://example.com)");
        let dbg = format!("{t:?}");
        // *i* — italic
        assert!(
            dbg.contains("text: \"i\", is_bold: false, is_italic: true"),
            "{dbg}"
        );
        // **b** — bold
        assert!(
            dbg.contains("text: \"b\", is_bold: true, is_italic: false"),
            "{dbg}"
        );
        // ~~s~~ — combining stroke, neither bold nor italic
        assert!(dbg.contains("s\\u{336}"), "{dbg}");
        // `c` — bold with retained backticks
        assert!(
            dbg.contains("text: \"`c`\", is_bold: true, is_italic: false"),
            "{dbg}"
        );
        // [t](u) — hyperlink inline
        assert!(
            dbg.contains("Hyperlink(RichTextHyperlink { text: \"t\", uri: \"https://example.com\" })"),
            "{dbg}"
        );
        assert!(t.has_link, "{dbg}");
    }

    #[test]
    fn nested_bold_then_italic() {
        // QA round-1 probe: **bold *italic*** must not leave a stray star.
        let dbg = format!("{:?}", inline("**bold *italic***"));
        assert!(
            dbg.contains("text: \"bold \", is_bold: true, is_italic: false"),
            "{dbg}"
        );
        assert!(
            dbg.contains("text: \"italic\", is_bold: true, is_italic: true"),
            "{dbg}"
        );
        assert!(!dbg.contains("text: \"*\""), "{dbg}");
    }

    #[test]
    fn nested_italic_then_bold() {
        // QA round-1 probe: *italic **bold*** must not leave stray stars.
        let dbg = format!("{:?}", inline("*italic **bold***"));
        assert!(
            dbg.contains("text: \"italic \", is_bold: false, is_italic: true"),
            "{dbg}"
        );
        assert!(
            dbg.contains("text: \"bold\", is_bold: true, is_italic: true"),
            "{dbg}"
        );
        assert!(!dbg.contains("text: \"*\""), "{dbg}");
    }

    #[test]
    fn adjacent_italic_spans() {
        // QA round-1 probe: *i**j* is two italic spans, not one "i**j" run.
        let dbg = format!("{:?}", inline("*i**j*"));
        assert!(
            dbg.contains("text: \"i\", is_bold: false, is_italic: true"),
            "{dbg}"
        );
        assert!(
            dbg.contains("text: \"j\", is_bold: false, is_italic: true"),
            "{dbg}"
        );
    }

    #[test]
    fn multibyte_text_around_markers_does_not_panic() {
        let t = inline("héllo *wörld* and **b** `c` ~~s~~ [t](https://example.com)");
        let dbg = format!("{t:?}");
        assert!(
            dbg.contains("text: \"wörld\", is_bold: false, is_italic: true"),
            "{dbg}"
        );
        assert!(t.has_link, "{dbg}");
    }

    #[test]
    fn degenerate_marker_runs_terminate_within_budget() {
        // Pathological input must not hang the UI: the step budget caps work.
        let _ = inline(&"*".repeat(2000));
        let _ = inline(&format!("{}tail", "~~".repeat(500)));
        let _ = inline(&format!("a{}b", "**".repeat(300)));
    }

    #[test]
    fn bullets_carry_the_prefix_run() {
        let blocks = parse("- item");
        let Block::Bullet(t) = &blocks[0] else { panic!() };
        assert!(format!("{t:?}").contains("• "), "{t:?}");
    }

    #[test]
    fn empty_input_yields_no_blocks() {
        assert!(parse("").is_empty());
        assert!(parse("   \n\n  ").is_empty());
    }

    #[test]
    fn paragraphs_join_wrapped_lines() {
        let blocks = parse("line one\nline two\n\nnext");
        assert_eq!(blocks.len(), 2);
        let Block::Paragraph(p) = &blocks[0] else { panic!() };
        assert!(format!("{p:?}").contains("line one line two"));
    }

    #[test]
    fn unclosed_code_fence_still_yields_code() {
        let blocks = parse("```\npartial code");
        assert!(matches!(&blocks[0], Block::Code(c) if c.code == "partial code" && c.lang.is_empty()));
    }

    #[test]
    fn fences_stay_in_source_order() {
        let md = "prose one\n\n```rust\nfn main() {}\n```\n\nprose two\n\n```html\n<p>x</p>\n```\n\nprose three";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 5);
        assert!(matches!(&blocks[0], Block::Paragraph(_)));
        assert!(matches!(&blocks[1], Block::Code(c) if c.code == "fn main() {}" && c.lang == "rust"));
        assert!(matches!(&blocks[2], Block::Paragraph(_)));
        match &blocks[3] {
            Block::Artifact(a) => {
                assert_eq!(a.lang, "html");
                assert_eq!(a.code, "<p>x</p>");
            }
            other => panic!("expected an artifact card, got {other:?}"),
        }
        assert!(matches!(&blocks[4], Block::Paragraph(_)));
    }

    #[test]
    fn code_block_keeps_lang_and_badge_label() {
        // Issue #58: the badge shows the uppercased fence language, or a
        // neutral "code" when the fence had none.
        let blocks = parse("```rust\nfn main() {}\n```\n\n```\nplain\n```\n\n```Python\nx = 1\n```");
        assert_eq!(blocks.len(), 3);
        let Block::Code(rust) = &blocks[0] else { panic!() };
        assert_eq!(rust.lang, "rust");
        assert_eq!(rust.badge_label(), "RUST");
        let Block::Code(plain) = &blocks[1] else { panic!() };
        assert_eq!(plain.lang, "");
        assert_eq!(plain.badge_label(), "code");
        // The fence language is lowercased at parse time, so a mixed-case
        // fence still badges uppercase.
        let Block::Code(py) = &blocks[2] else { panic!() };
        assert_eq!(py.lang, "python");
        assert_eq!(py.badge_label(), "PYTHON");
    }

    #[test]
    fn code_block_text_is_lines_joined_without_fences() {
        // Issue #58: the copy button writes exactly this text; str::lines
        // strips any \r, so the result is LF-joined with no trailing newline.
        let blocks = parse("```rust\r\nfn main() {\r\n    println!(\"hi\");\r\n}\r\n```");
        let Block::Code(c) = &blocks[0] else { panic!() };
        assert_eq!(c.code, "fn main() {\n    println!(\"hi\");\n}");
    }

    #[test]
    fn strip_fences_removes_code_blocks() {
        let md = "before\n```html\n<p>x</p>\n```\nafter";
        assert_eq!(strip_fences(md), "before\nafter");
        assert_eq!(strip_fences("no fences"), "no fences");
    }

    #[test]
    fn ordered_list_numerals_in_order() {
        let blocks = parse("1. one\n2. two\n3. three");
        assert_eq!(blocks.len(), 3);
        for (i, b) in blocks.iter().enumerate() {
            let Block::Ordered(t) = b else {
                panic!("expected Ordered, got {b:?}")
            };
            let dbg = format!("{t:?}");
            assert!(dbg.contains(&format!("text: \"{}. \"", i + 1)), "{dbg}");
        }
    }

    #[test]
    fn ordered_list_renumbers_repeated_source_numerals() {
        // A model emitting "1. 1. 1." still renders 1, 2, 3.
        let blocks = parse("1. a\n1. b\n1. c");
        assert_eq!(blocks.len(), 3);
        for (i, b) in blocks.iter().enumerate() {
            let Block::Ordered(t) = b else {
                panic!("expected Ordered, got {b:?}")
            };
            let dbg = format!("{t:?}");
            assert!(dbg.contains(&format!("text: \"{}. \"", i + 1)), "{dbg}");
        }
    }

    #[test]
    fn ordered_list_starts_from_source_numeral() {
        let blocks = parse("3. three\n4. four");
        let Block::Ordered(t) = &blocks[0] else {
            panic!()
        };
        assert!(format!("{t:?}").contains("text: \"3. \""));
        let Block::Ordered(t) = &blocks[1] else {
            panic!()
        };
        assert!(format!("{t:?}").contains("text: \"4. \""));
    }

    #[test]
    fn ordered_list_restarts_after_blank_line() {
        let blocks = parse("1. a\n\n1. b");
        assert_eq!(blocks.len(), 2);
        for b in &blocks {
            let Block::Ordered(t) = b else {
                panic!("expected Ordered, got {b:?}")
            };
            assert!(format!("{t:?}").contains("text: \"1. \""), "{t:?}");
        }
    }

    #[test]
    fn ordered_list_continues_past_nested_bullet() {
        let blocks = parse("1. one\n  - sub\n2. two");
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[0], Block::Ordered(_)));
        assert!(matches!(&blocks[1], Block::NestedBullet(_)));
        let Block::Ordered(t) = &blocks[2] else {
            panic!("expected Ordered, got {:?}", blocks[2])
        };
        assert!(format!("{t:?}").contains("text: \"2. \""), "{t:?}");
    }

    #[test]
    fn non_marker_digit_lines_stay_paragraphs() {
        // No ". " after the digits, or more than four digits: not a marker.
        let blocks = parse("1) not a marker\n12345. too many digits");
        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], Block::Paragraph(_)));
    }

    #[test]
    fn nested_bullet_renders_under_parent() {
        let blocks = parse("- parent\n  - child\n  * child2");
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[0], Block::Bullet(_)));
        for b in &blocks[1..] {
            let Block::NestedBullet(t) = b else {
                panic!("expected NestedBullet, got {b:?}")
            };
            assert!(format!("{t:?}").contains("– "), "{t:?}");
        }
    }

    #[test]
    fn nested_ordered_keeps_source_numeral() {
        let blocks = parse("- parent\n  1. sub");
        assert_eq!(blocks.len(), 2);
        let Block::NestedBullet(t) = &blocks[1] else {
            panic!("expected NestedBullet, got {:?}", blocks[1])
        };
        assert!(format!("{t:?}").contains("text: \"1. \""), "{t:?}");
    }

    #[test]
    fn indented_bullet_without_list_parent_stays_top_level() {
        let blocks = parse("  - lonely");
        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], Block::Bullet(_)));
    }

    #[test]
    fn single_space_indent_stays_top_level() {
        let blocks = parse(" - x");
        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], Block::Bullet(_)));
    }

    #[test]
    fn deeper_indentation_is_still_one_level() {
        // Only one nesting level is tracked: a 4-space indent under a nested
        // item renders as another nested item, not a third level.
        let blocks = parse("- a\n  - b\n    - c");
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[2], Block::NestedBullet(_)));
    }

    #[test]
    fn blockquote_single_line() {
        let blocks = parse("> quoted text");
        assert_eq!(blocks.len(), 1);
        let Block::Quote(t) = &blocks[0] else {
            panic!("expected Quote, got {:?}", blocks[0])
        };
        let dbg = format!("{t:?}");
        assert!(dbg.contains("text: \"quoted text\""), "{dbg}");
        assert!(!dbg.contains("text: \"> "), "{dbg}");
    }

    #[test]
    fn blockquote_marker_without_space() {
        let blocks = parse(">quoted");
        let Block::Quote(t) = &blocks[0] else {
            panic!()
        };
        assert!(format!("{t:?}").contains("text: \"quoted\""), "{t:?}");
    }

    #[test]
    fn blockquote_consecutive_lines_merge_with_line_breaks() {
        let blocks = parse("> line one\n> line two");
        assert_eq!(blocks.len(), 1);
        let Block::Quote(t) = &blocks[0] else {
            panic!()
        };
        let dbg = format!("{t:?}");
        assert!(dbg.contains("LineBreak"), "{dbg}");
        assert!(dbg.contains("line one"), "{dbg}");
        assert!(dbg.contains("line two"), "{dbg}");
    }

    #[test]
    fn blockquote_blank_line_splits_quotes() {
        let blocks = parse("> a\n\n> b");
        assert_eq!(blocks.len(), 2);
        assert!(matches!(&blocks[0], Block::Quote(_)));
        assert!(matches!(&blocks[1], Block::Quote(_)));
    }

    #[test]
    fn blockquote_carries_inline_formatting_and_links() {
        let blocks = parse("> see [docs](https://example.com) and **bold**");
        let Block::Quote(t) = &blocks[0] else {
            panic!()
        };
        let dbg = format!("{t:?}");
        assert!(t.has_link, "{dbg}");
        assert!(dbg.contains("Hyperlink"), "{dbg}");
        assert!(dbg.contains("is_bold: true"), "{dbg}");
    }

    #[test]
    fn blockquote_ends_at_non_quote_line() {
        let blocks = parse("> quoted\nplain after");
        assert_eq!(blocks.len(), 2);
        assert!(matches!(&blocks[0], Block::Quote(_)));
        assert!(matches!(&blocks[1], Block::Paragraph(_)));
    }

    // ----- issue #57: tables -----

    #[test]
    fn table_parses_header_align_and_rows() {
        let md = "| Name | Q4 | Q1 |\n|---|---|---|\n| alpha | 12 | 9 |\n| beta | 7 | 15 |";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 1);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        assert_eq!(t.header.len(), 3);
        assert_eq!(t.header[0].text, "Name");
        assert_eq!(t.align, vec![ColumnAlign::Default; 3]);
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.rows[0][1].text, "12");
        assert_eq!(t.rows[1][0].text, "beta");
    }

    #[test]
    fn table_requires_valid_separator_row() {
        // Prose with a pipe and no separator row stays a paragraph.
        let blocks = parse("use a | b to pipe things\nand more prose");
        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], Block::Paragraph(_)));
        // Separator cell count must match the header (GFM).
        let blocks = parse("| a | b |\n|---|---|---|\n| 1 | 2 |");
        assert!(matches!(&blocks[0], Block::Paragraph(_)));
        // A separator cell that is not hyphens with optional colons.
        let blocks = parse("| a | b |\n|---|x|\n| 1 | 2 |");
        assert!(matches!(&blocks[0], Block::Paragraph(_)));
        // No pipe in the separator line at all.
        let blocks = parse("| a | b |\n---\n| 1 | 2 |");
        assert!(matches!(&blocks[0], Block::Paragraph(_)));
        // Single-column tables need pipes: "a" + "---" is ambiguous with a
        // setext heading / thematic break and stays a paragraph.
        let blocks = parse("a\n---");
        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], Block::Paragraph(_)));
    }

    #[test]
    fn table_ragged_rows_pad_and_truncate() {
        let md = "| A | B | C |\n|---|---|---|\n| 1 | 2 |\n| 3 | | 5 |\n| 6 | 7 | 8 | 9 |";
        let blocks = parse(md);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        assert_eq!(t.rows.len(), 3);
        // Fewer cells: padded with empty cells.
        assert_eq!(t.rows[0][2].text, "");
        // An empty middle cell keeps its slot.
        assert_eq!(t.rows[1][1].text, "");
        assert_eq!(t.rows[1][2].text, "5");
        // Excess cells are dropped (GFM).
        assert_eq!(t.rows[2].len(), 3);
        assert_eq!(t.rows[2][2].text, "8");
    }

    #[test]
    fn table_header_without_body_rows() {
        let blocks = parse("| a | b |\n|---|---|");
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        assert!(t.rows.is_empty());
        assert_eq!(table_grid(t).rows.len(), 0);
    }

    #[test]
    fn table_single_column_with_pipes() {
        let blocks = parse("| a |\n|---|\n| 1 |");
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        assert_eq!(t.header.len(), 1);
        assert_eq!(t.rows.len(), 1);
        let grid = table_grid(t);
        assert_eq!(grid.header, "a");
        assert_eq!(grid.rule, "\u{2500}");
        assert_eq!(grid.rows[0], "1");
    }

    #[test]
    fn table_escaped_pipe_is_literal_cell_content() {
        let md = "| Expr | Result |\n|---|---|\n| a \\| b | escaped |";
        let blocks = parse(md);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        assert_eq!(t.rows[0][0].text, "a | b");
        assert_eq!(t.rows[0][1].text, "escaped");
    }

    #[test]
    fn table_pipe_inside_code_span_splits_unless_escaped() {
        // GFM: a pipe inside a code span still splits the cell; escape it.
        let md = "| Expr | Result |\n|---|---|\n| `x | y` | code |";
        let blocks = parse(md);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        assert_eq!(t.rows[0][0].text, "`x");
        assert_eq!(t.rows[0][1].text, "y`");
        let md = "| Expr | Result |\n|---|---|\n| `x \\| y` | code |";
        let blocks = parse(md);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        assert_eq!(t.rows[0][0].text, "`x | y`");
        assert_eq!(t.rows[0][1].text, "code");
    }

    #[test]
    fn table_cells_flatten_inline_markers_but_keep_rich_runs() {
        let md = "| a | b |\n|---|---|\n| **bold** and `code` | [l](https://example.com) |";
        let blocks = parse(md);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        assert_eq!(t.rows[0][0].text, "bold and `code`");
        assert_eq!(t.rows[0][1].text, "l");
        assert!(t.rows[0][1].rich.has_link);
        let dbg = format!("{:?}", t.rows[0][0].rich);
        assert!(dbg.contains("is_bold: true"), "{dbg}");
    }

    #[test]
    fn table_interrupts_paragraph_and_blank_line_ends_it() {
        let md = "intro text\n| a | b |\n|---|---|\n| 1 | 2 |\n\noutro";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[0], Block::Paragraph(_)));
        assert!(matches!(&blocks[1], Block::Table(_)));
        assert!(matches!(&blocks[2], Block::Paragraph(_)));
    }

    #[test]
    fn table_body_ends_at_line_without_pipe() {
        let md = "| a | b |\n|---|---|\n| 1 | 2 |\nno pipe here\n| 3 | 4 |";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 2);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        assert_eq!(t.rows.len(), 1);
        // The trailing lines re-parse on their own and accumulate as one
        // paragraph (no separator row follows them).
        assert!(matches!(&blocks[1], Block::Paragraph(_)));
    }

    #[test]
    fn table_body_ends_at_block_construct() {
        let md = "| a | b |\n|---|---|\n| 1 | 2 |\n- list item\n| 3 | 4 |";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[0], Block::Table(_)));
        assert!(matches!(&blocks[1], Block::Bullet(_)));
        assert!(matches!(&blocks[2], Block::Paragraph(_)));
    }

    #[test]
    fn table_inside_code_fence_is_not_a_table() {
        let md = "```\n| a | b |\n|---|---|\n```";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], Block::Code(_)));
    }

    #[test]
    fn split_row_handles_outer_pipes_and_escapes() {
        assert_eq!(split_row("| a | b |"), vec!["a", "b"]);
        assert_eq!(split_row("a | b"), vec!["a", "b"]);
        assert_eq!(split_row("| a | b"), vec!["a", "b"]);
        assert_eq!(split_row("a | b |"), vec!["a", "b"]);
        assert_eq!(split_row("| a | | b |"), vec!["a", "", "b"]);
        assert_eq!(split_row("|| b |"), vec!["", "b"]);
        assert_eq!(split_row("| a \\| b |"), vec!["a | b"]);
        // An escaped backslash before a pipe leaves the pipe a delimiter.
        assert_eq!(split_row("| a \\\\| b |"), vec!["a \\\\", "b"]);
        assert_eq!(split_row("|"), vec![""]);
    }

    #[test]
    fn sep_align_parses_alignment_markers() {
        assert_eq!(sep_align("---"), Some(ColumnAlign::Default));
        assert_eq!(sep_align(":---"), Some(ColumnAlign::Left));
        assert_eq!(sep_align("---:"), Some(ColumnAlign::Right));
        assert_eq!(sep_align(":--:"), Some(ColumnAlign::Center));
        assert_eq!(sep_align(""), None);
        assert_eq!(sep_align(":"), None);
        assert_eq!(sep_align("-a-"), None);
        assert_eq!(sep_align("--- x"), None);
    }

    #[test]
    fn table_alignment_row_parses() {
        let md = "| a | b | c | d |\n|:---|---:|:--:|---|\n| 1 | 2 | 3 | 4 |";
        let blocks = parse(md);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        assert_eq!(
            t.align,
            vec![
                ColumnAlign::Left,
                ColumnAlign::Right,
                ColumnAlign::Center,
                ColumnAlign::Default
            ]
        );
    }

    #[test]
    fn pad_cell_honors_alignment_without_truncating() {
        assert_eq!(pad_cell("ab", 5, ColumnAlign::Default), "ab   ");
        assert_eq!(pad_cell("ab", 5, ColumnAlign::Left), "ab   ");
        assert_eq!(pad_cell("ab", 5, ColumnAlign::Right), "   ab");
        assert_eq!(pad_cell("ab", 5, ColumnAlign::Center), " ab  ");
        // At or over the width the cell passes through unchanged.
        assert_eq!(pad_cell("abcdef", 5, ColumnAlign::Default), "abcdef");
        // Wide chars count double.
        assert_eq!(pad_cell("\u{65e5}", 3, ColumnAlign::Default), "\u{65e5} ");
        // Combining marks count zero.
        assert_eq!(display_width("s\u{336}"), 1);
    }

    #[test]
    fn table_grid_pads_and_aligns_columns() {
        let md = "| Item | Count |\n|:---|---:|\n| widget | 3 |\n| gadget | 120 |";
        let blocks = parse(md);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        let grid = table_grid(t);
        // Column widths: Item=6 (widget/gadget), Count=5 (Count).
        assert_eq!(grid.header, format!("Item   \u{2502} Count"));
        assert_eq!(
            grid.rule,
            format!("{}\u{253c}{}", "\u{2500}".repeat(7), "\u{2500}".repeat(6))
        );
        assert_eq!(grid.rows[0], format!("widget \u{2502}     3"));
        assert_eq!(grid.rows[1], format!("gadget \u{2502}   120"));
        // Every line of the grid has the same display width.
        for line in [&grid.header, &grid.rule, &grid.rows[0], &grid.rows[1]] {
            assert_eq!(display_width(line), 14, "{line:?}");
        }
    }

    #[test]
    fn table_grid_cjk_stays_aligned() {
        let md = "| Name | Value |\n|---|---|\n| \u{65e5}\u{672c}\u{8a9e} | 12 |\n| ab | 34 |";
        let blocks = parse(md);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        let grid = table_grid(t);
        assert!(grid.rows[0].starts_with("\u{65e5}\u{672c}\u{8a9e} \u{2502} 12"));
        assert!(grid.rows[1].starts_with(&format!("ab{}\u{2502} 34", " ".repeat(5))));
        assert_eq!(display_width(&grid.rows[0]), display_width(&grid.rows[1]));
        assert_eq!(display_width(&grid.header), display_width(&grid.rows[0]));
        assert_eq!(display_width(&grid.rule), display_width(&grid.rows[0]));
    }

    #[test]
    fn table_grid_caps_columns_and_lets_long_cells_overflow() {
        let long = "x".repeat(200);
        let md = format!("| A | B |\n|---|---|\n| 1 | {long} |\n| 2 | short |");
        let blocks = parse(&md);
        let Block::Table(t) = &blocks[0] else {
            panic!("expected Table, got {:?}", blocks[0])
        };
        let grid = table_grid(t);
        // Two columns: cap = max(16, 88/2) = 44. The long cell overflows
        // its column unchanged instead of truncating or widening all rows.
        assert_eq!(display_width(&grid.header), 1 + 3 + 44);
        assert_eq!(display_width(&grid.rule), 1 + 3 + 44);
        assert_eq!(display_width(&grid.rows[1]), 1 + 3 + 44);
        assert!(grid.rows[0].ends_with(&long));
        assert_eq!(display_width(&grid.rows[0]), 1 + 3 + 200);
    }
}
