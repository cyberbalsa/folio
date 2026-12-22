//! Pure-Rust XHTML/HTML parser and rich styled typesetter for EPUB and plain text.
//!
//! Parses semantic blocks (headings, paragraphs, blockquotes, lists, code blocks,
//! horizontal rules) and nested inline styling (bold, italic, bold-italic, inline code),
//! then typesets them into positioned spans supporting left and justified alignment.

use crate::model::{ReaderPrefs, TextAlign};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyledRun {
    pub text: String,
    pub style: InlineStyle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub enum Block {
    Heading { level: u8, runs: Vec<StyledRun> },
    Paragraph { runs: Vec<StyledRun>, indent: bool },
    Blockquote { runs: Vec<StyledRun> },
    ListItem { runs: Vec<StyledRun> },
    CodeBlock { text: String },
    HorizontalRule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Normal,
    Heading(u8),
    Blockquote,
    ListItem,
    Code,
    Rule,
    Blank,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PositionedSpan {
    pub x_offset: f64,
    pub text: String,
    pub style: InlineStyle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypesetLine {
    pub kind: LineKind,
    pub font_size: i32,
    pub spans: Vec<PositionedSpan>,
    pub plain_text: String,
    pub char_offset: usize,
}

impl TypesetLine {
    fn blank(font_size: i32, char_offset: usize) -> Self {
        Self {
            kind: LineKind::Blank,
            font_size,
            spans: Vec::new(),
            plain_text: String::new(),
            char_offset,
        }
    }
}

/// Decode common named and numeric HTML/XHTML entities.
pub fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some(rel_semi) = input[i + 1..].find(';')
            && rel_semi > 0
            && rel_semi <= 16
        {
            let entity = &input[i + 1..i + 1 + rel_semi];
            if let Some(decoded) = decode_entity_body(entity) {
                out.push_str(decoded);
                i += rel_semi + 2;
                continue;
            }
            if let Some(ch) = decode_numeric_entity(entity) {
                out.push(ch);
                i += rel_semi + 2;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_entity_body(entity: &str) -> Option<&'static str> {
    match entity {
        "amp" => Some("&"),
        "lt" => Some("<"),
        "gt" => Some(">"),
        "quot" => Some("\""),
        "apos" => Some("'"),
        "nbsp" | "ensp" | "emsp" | "thinsp" => Some(" "),
        "mdash" => Some("\u{2014}"),
        "ndash" => Some("\u{2013}"),
        "hellip" => Some("\u{2026}"),
        "lsquo" => Some("\u{2018}"),
        "rsquo" => Some("\u{2019}"),
        "ldquo" => Some("\u{201C}"),
        "rdquo" => Some("\u{201D}"),
        "laquo" => Some("\u{00AB}"),
        "raquo" => Some("\u{00BB}"),
        "bull" => Some("\u{2022}"),
        "middot" => Some("\u{00B7}"),
        "copy" => Some("\u{00A9}"),
        "reg" => Some("\u{00AE}"),
        "trade" => Some("\u{2122}"),
        "sect" => Some("\u{00A7}"),
        "para" => Some("\u{00B6}"),
        "deg" => Some("\u{00B0}"),
        "times" => Some("\u{00D7}"),
        "divide" => Some("\u{00F7}"),
        "euro" => Some("\u{20AC}"),
        "pound" => Some("\u{00A3}"),
        "yen" => Some("\u{00A5}"),
        "cent" => Some("\u{00A2}"),
        "shy" => Some(""),
        _ => None,
    }
}

fn decode_numeric_entity(entity: &str) -> Option<char> {
    let rest = entity.strip_prefix('#')?;
    let code = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X')) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        rest.parse::<u32>().ok()?
    };
    if code == 0x00A0 {
        return Some(' ');
    }
    char::from_u32(code)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveContainer {
    None,
    Heading(u8),
    Paragraph,
    Blockquote,
    ListItem,
    Pre,
}

struct ParserState {
    blocks: Vec<Block>,
    container: ActiveContainer,
    runs: Vec<StyledRun>,
    pre_text: String,
    bold_depth: usize,
    italic_depth: usize,
    code_depth: usize,
    blockquote_depth: usize,
    skip_tag: Option<String>,
    skip_depth: usize,
    prev_was_paragraph: bool,
}

impl ParserState {
    fn new() -> Self {
        Self {
            blocks: Vec::new(),
            container: ActiveContainer::None,
            runs: Vec::new(),
            pre_text: String::new(),
            bold_depth: 0,
            italic_depth: 0,
            code_depth: 0,
            blockquote_depth: 0,
            skip_tag: None,
            skip_depth: 0,
            prev_was_paragraph: false,
        }
    }

    fn current_style(&self) -> InlineStyle {
        InlineStyle {
            bold: self.bold_depth > 0,
            italic: self.italic_depth > 0,
            code: self.code_depth > 0,
        }
    }

    fn push_text(&mut self, raw: &str) {
        if self.skip_tag.is_some() {
            return;
        }
        let decoded = decode_entities(raw);
        if decoded.is_empty() {
            return;
        }
        if self.container == ActiveContainer::Pre {
            self.pre_text.push_str(&decoded);
            return;
        }
        let collapsed = collapse_inline_whitespace(&decoded);
        if collapsed.is_empty() {
            return;
        }
        if self.container == ActiveContainer::None {
            if collapsed.trim().is_empty() {
                return;
            }
            self.container = if self.blockquote_depth > 0 {
                ActiveContainer::Blockquote
            } else {
                ActiveContainer::Paragraph
            };
        }
        let style = self.current_style();
        append_styled_run(&mut self.runs, &collapsed, style);
    }

    fn push_line_break(&mut self) {
        if self.skip_tag.is_some() {
            return;
        }
        if self.container == ActiveContainer::Pre {
            self.pre_text.push('\n');
            return;
        }
        if !self.runs.is_empty() {
            let style = self.current_style();
            append_styled_run(&mut self.runs, "\n", style);
        }
    }

    fn flush(&mut self) {
        match self.container {
            ActiveContainer::None => {}
            ActiveContainer::Pre => {
                let trimmed = self.pre_text.trim_matches(['\r', '\n']);
                if !trimmed.is_empty() {
                    self.blocks.push(Block::CodeBlock {
                        text: trimmed.replace("\r\n", "\n"),
                    });
                    self.prev_was_paragraph = false;
                }
                self.pre_text.clear();
            }
            ActiveContainer::Heading(level) => {
                let runs = trim_runs(std::mem::take(&mut self.runs));
                if !runs.is_empty() {
                    self.blocks.push(Block::Heading { level, runs });
                    self.prev_was_paragraph = false;
                }
            }
            ActiveContainer::Paragraph => {
                let runs = trim_runs(std::mem::take(&mut self.runs));
                if !runs.is_empty() {
                    let block = if self.blockquote_depth > 0 {
                        self.prev_was_paragraph = false;
                        Block::Blockquote { runs }
                    } else {
                        let indent = self.prev_was_paragraph;
                        self.prev_was_paragraph = true;
                        Block::Paragraph { runs, indent }
                    };
                    self.blocks.push(block);
                }
            }
            ActiveContainer::Blockquote => {
                let runs = trim_runs(std::mem::take(&mut self.runs));
                if !runs.is_empty() {
                    self.blocks.push(Block::Blockquote { runs });
                    self.prev_was_paragraph = false;
                }
            }
            ActiveContainer::ListItem => {
                let runs = trim_runs(std::mem::take(&mut self.runs));
                if !runs.is_empty() {
                    self.blocks.push(Block::ListItem { runs });
                    self.prev_was_paragraph = false;
                }
            }
        }
        self.container = ActiveContainer::None;
    }

    fn handle_tag(&mut self, raw_tag: &str) {
        let trimmed = raw_tag.trim();
        if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('?') {
            return;
        }
        let closing = trimmed.starts_with('/');
        let self_closing = !closing && trimmed.ends_with('/');
        let body = trimmed.trim_start_matches('/').trim_end_matches('/').trim();
        let name_end = body
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(body.len());
        let name = body[..name_end].to_ascii_lowercase();
        if name.is_empty() {
            return;
        }

        if let Some(skip) = &self.skip_tag {
            if &name == skip {
                if closing {
                    self.skip_depth = self.skip_depth.saturating_sub(1);
                    if self.skip_depth == 0 {
                        self.skip_tag = None;
                    }
                } else if !self_closing {
                    self.skip_depth += 1;
                }
            }
            return;
        }

        if !closing
            && matches!(
                name.as_str(),
                "head" | "style" | "script" | "svg" | "noscript" | "title"
            )
        {
            if !self_closing {
                self.skip_tag = Some(name);
                self.skip_depth = 1;
            }
            return;
        }

        match name.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                if !closing && !self_closing {
                    let level = match name.as_str() {
                        "h1" => 1,
                        "h2" => 2,
                        _ => 3,
                    };
                    self.container = ActiveContainer::Heading(level);
                }
            }
            "p" => {
                self.flush();
                if !closing && !self_closing {
                    self.container = ActiveContainer::Paragraph;
                }
            }
            "div" | "section" | "article" | "header" | "footer" | "figure" | "figcaption"
            | "dt" | "dd" | "tr" | "aside" | "main" => {
                self.flush();
            }
            "blockquote" => {
                self.flush();
                if closing {
                    self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
                } else if !self_closing {
                    self.blockquote_depth += 1;
                    self.container = ActiveContainer::Blockquote;
                }
            }
            "li" => {
                self.flush();
                if !closing && !self_closing {
                    self.container = ActiveContainer::ListItem;
                }
            }
            "ul" | "ol" => {
                self.flush();
                self.prev_was_paragraph = false;
            }
            "pre" => {
                self.flush();
                if !closing && !self_closing {
                    self.container = ActiveContainer::Pre;
                }
            }
            "hr" => {
                self.flush();
                if !closing {
                    self.blocks.push(Block::HorizontalRule);
                    self.prev_was_paragraph = false;
                }
            }
            "br" => {
                if !closing {
                    self.push_line_break();
                }
            }
            "b" | "strong" => {
                if closing {
                    self.bold_depth = self.bold_depth.saturating_sub(1);
                } else if !self_closing {
                    self.bold_depth += 1;
                }
            }
            "i" | "em" | "cite" | "dfn" | "var" => {
                if closing {
                    self.italic_depth = self.italic_depth.saturating_sub(1);
                } else if !self_closing {
                    self.italic_depth += 1;
                }
            }
            "code" | "tt" | "kbd" | "samp" => {
                if closing {
                    self.code_depth = self.code_depth.saturating_sub(1);
                } else if !self_closing {
                    self.code_depth += 1;
                }
            }
            _ => {}
        }
    }
}

fn collapse_inline_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out
}

fn append_styled_run(runs: &mut Vec<StyledRun>, text: &str, style: InlineStyle) {
    if text.is_empty() {
        return;
    }
    if text == " "
        && (runs.is_empty() || runs.last().is_some_and(|r| r.text.ends_with([' ', '\n'])))
    {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.style == style
    {
        if last.text.ends_with(' ') && text.starts_with(' ') {
            last.text.push_str(&text[1..]);
        } else {
            last.text.push_str(text);
        }
        return;
    }
    let clean = if runs.last().is_some_and(|r| r.text.ends_with([' ', '\n'])) {
        text.trim_start_matches(' ')
    } else {
        text
    };
    if !clean.is_empty() {
        runs.push(StyledRun {
            text: clean.to_owned(),
            style,
        });
    }
}

fn trim_runs(mut runs: Vec<StyledRun>) -> Vec<StyledRun> {
    while let Some(first) = runs.first_mut() {
        let trimmed = first.text.trim_start_matches([' ', '\n']);
        if trimmed.is_empty() {
            runs.remove(0);
        } else {
            first.text = trimmed.to_owned();
            break;
        }
    }
    while let Some(last) = runs.last_mut() {
        let trimmed = last.text.trim_end_matches([' ', '\n']);
        if trimmed.is_empty() {
            runs.pop();
        } else {
            last.text = trimmed.to_owned();
            break;
        }
    }
    runs
}

/// Parse an XHTML/HTML chapter into structured styled blocks.
pub fn parse_xhtml(html: &str) -> Vec<Block> {
    let mut state = ParserState::new();
    let bytes = html.as_bytes();
    let mut i = 0;
    let mut text_start = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            if i > text_start {
                state.push_text(&html[text_start..i]);
            }
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    text_start = i;
                    continue;
                } else {
                    text_start = bytes.len();
                    break;
                }
            }
            if let Some(rel_end) = find_tag_end(&html[i + 1..]) {
                let tag = &html[i + 1..i + 1 + rel_end];
                state.handle_tag(tag);
                i += rel_end + 2;
                text_start = i;
            } else {
                // Unclosed '<' treated as literal text
                i += 1;
            }
        } else {
            i += 1;
        }
    }

    if text_start < bytes.len() {
        state.push_text(&html[text_start..]);
    }
    state.flush();
    state.blocks
}

fn find_tag_end(rest: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in rest.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

/// Flatten parsed blocks into clean searchable plain text.
pub fn blocks_to_plain_text(blocks: &[Block]) -> String {
    let mut out = String::new();
    for block in blocks {
        if !out.is_empty() {
            out.push('\n');
        }
        match block {
            Block::Heading { runs, .. }
            | Block::Paragraph { runs, .. }
            | Block::Blockquote { runs }
            | Block::ListItem { runs } => {
                for r in runs {
                    out.push_str(&r.text);
                }
            }
            Block::CodeBlock { text } => out.push_str(text),
            Block::HorizontalRule => {}
        }
    }
    out
}

/// Convert plain text into structured paragraphs for the unified typesetter.
pub fn parse_plain_text(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut current = String::new();
    let mut prev_was_para = false;
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !current.is_empty() {
                blocks.push(Block::Paragraph {
                    runs: vec![StyledRun {
                        text: std::mem::take(&mut current),
                        style: InlineStyle::default(),
                    }],
                    indent: prev_was_para,
                });
                prev_was_para = true;
            }
        } else {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(trimmed);
        }
    }
    if !current.is_empty() {
        blocks.push(Block::Paragraph {
            runs: vec![StyledRun {
                text: current,
                style: InlineStyle::default(),
            }],
            indent: prev_was_para,
        });
    }
    blocks
}

#[derive(Clone, Debug)]
struct StyledAtom {
    text: String,
    style: InlineStyle,
    space_before: bool,
    break_before: bool,
    char_offset: usize,
}

fn tokenize_runs(
    runs: &[StyledRun],
    base_offset: usize,
    force_bold: bool,
) -> (Vec<StyledAtom>, usize) {
    let mut atoms = Vec::new();
    let mut offset = base_offset;
    let mut pending_space = false;
    let mut pending_break = false;

    for run in runs {
        let mut style = run.style;
        if force_bold {
            style.bold = true;
        }
        let mut word = String::new();
        let mut word_start = offset;

        for ch in run.text.chars() {
            if ch == '\n' {
                if !word.is_empty() {
                    atoms.push(StyledAtom {
                        text: std::mem::take(&mut word),
                        style,
                        space_before: pending_space && !pending_break,
                        break_before: pending_break,
                        char_offset: word_start,
                    });
                }
                pending_break = true;
                pending_space = false;
            } else if ch.is_whitespace() {
                if !word.is_empty() {
                    atoms.push(StyledAtom {
                        text: std::mem::take(&mut word),
                        style,
                        space_before: pending_space && !pending_break,
                        break_before: pending_break,
                        char_offset: word_start,
                    });
                    pending_break = false;
                }
                pending_space = true;
            } else {
                if word.is_empty() {
                    word_start = offset;
                }
                word.push(ch);
            }
            offset += 1;
        }
        if !word.is_empty() {
            atoms.push(StyledAtom {
                text: word,
                style,
                space_before: pending_space && !pending_break,
                break_before: pending_break,
                char_offset: word_start,
            });
            pending_space = false;
            pending_break = false;
        }
    }

    (atoms, offset + 1)
}

#[derive(Clone, Debug)]
struct PlacedWord {
    text: String,
    style: InlineStyle,
    width: f64,
    space_before: bool,
    char_offset: usize,
}

struct WrapConfig {
    kind: LineKind,
    font_size: i32,
    first_x: f64,
    cont_x: f64,
    max_width: f64,
    justify: bool,
    prefix_bullet: Option<f64>,
}

fn wrap_atoms<M>(
    atoms: &[StyledAtom],
    cfg: &WrapConfig,
    measure: &mut M,
    out: &mut Vec<TypesetLine>,
) where
    M: FnMut(&str, InlineStyle, i32) -> f64,
{
    if atoms.is_empty() {
        return;
    }

    let space_w = measure(" ", InlineStyle::default(), cfg.font_size).max(4.0);
    let mut line_words: Vec<PlacedWord> = Vec::new();
    let mut line_idx = 0usize;
    let mut cur_x = cfg.first_x;

    let flush_line = |words: &mut Vec<PlacedWord>,
                      line_index: usize,
                      is_final: bool,
                      out: &mut Vec<TypesetLine>| {
        if words.is_empty() {
            return;
        }
        let line_x = if line_index == 0 {
            cfg.first_x
        } else {
            cfg.cont_x
        };
        let char_offset = words[0].char_offset;
        let mut plain = String::new();
        for (i, w) in words.iter().enumerate() {
            if i > 0 && w.space_before {
                plain.push(' ');
            }
            plain.push_str(&w.text);
        }

        let mut spans = Vec::new();
        if line_index == 0
            && let Some(bullet_x) = cfg.prefix_bullet
        {
            spans.push(PositionedSpan {
                x_offset: bullet_x,
                text: "\u{2022}".to_owned(),
                style: InlineStyle::default(),
            });
        }

        let gap_count = words.iter().skip(1).filter(|w| w.space_before).count();
        let word_sum: f64 = words.iter().map(|w| w.width).sum();
        let avail = (cfg.max_width - line_x).max(1.0);
        let extra = avail - word_sum;
        let use_justify = cfg.justify
            && !is_final
            && gap_count > 0
            && extra > space_w * (gap_count as f64)
            && (extra / gap_count as f64) <= space_w * 3.5;

        if use_justify {
            let gap_w = extra / gap_count as f64;
            let mut x = line_x;
            for (i, w) in words.iter().enumerate() {
                if i > 0 && w.space_before {
                    x += gap_w;
                }
                spans.push(PositionedSpan {
                    x_offset: x,
                    text: w.text.clone(),
                    style: w.style,
                });
                x += w.width;
            }
        } else {
            let mut x = line_x;
            for (i, w) in words.iter().enumerate() {
                if i > 0 && w.space_before {
                    x += space_w;
                }
                // Merge adjacent spans of identical style when left-aligned.
                let can_merge = spans.last().is_some_and(|prev: &PositionedSpan| {
                    prev.style == w.style
                        && !(line_index == 0 && cfg.prefix_bullet.is_some() && spans.len() == 1)
                });
                if can_merge {
                    let prev = spans.last_mut().unwrap();
                    if i > 0 && w.space_before {
                        prev.text.push(' ');
                    }
                    prev.text.push_str(&w.text);
                } else {
                    spans.push(PositionedSpan {
                        x_offset: x,
                        text: w.text.clone(),
                        style: w.style,
                    });
                }
                x += w.width;
            }
        }

        out.push(TypesetLine {
            kind: cfg.kind,
            font_size: cfg.font_size,
            spans,
            plain_text: plain,
            char_offset,
        });
        words.clear();
    };

    for atom in atoms {
        if atom.break_before && !line_words.is_empty() {
            flush_line(&mut line_words, line_idx, true, out);
            line_idx += 1;
            cur_x = cfg.cont_x;
        }

        let w = measure(&atom.text, atom.style, cfg.font_size);
        let add_space = !line_words.is_empty() && atom.space_before;
        let needed = if add_space { space_w + w } else { w };

        if !line_words.is_empty() && cur_x + needed > cfg.max_width {
            flush_line(&mut line_words, line_idx, false, out);
            line_idx += 1;
            cur_x = cfg.cont_x;
        }

        let line_limit = (cfg.max_width - cur_x).max(1.0);
        if w > line_limit && line_words.is_empty() {
            // Break overlong token by characters.
            let mut chunk = String::new();
            let mut chunk_w = 0.0;
            let mut chunk_off = atom.char_offset;
            for (ci, ch) in atom.text.chars().enumerate() {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                let cw = measure(s, atom.style, cfg.font_size);
                if !chunk.is_empty() && cur_x + chunk_w + cw > cfg.max_width {
                    line_words.push(PlacedWord {
                        text: std::mem::take(&mut chunk),
                        style: atom.style,
                        width: chunk_w,
                        space_before: false,
                        char_offset: chunk_off,
                    });
                    flush_line(&mut line_words, line_idx, false, out);
                    line_idx += 1;
                    cur_x = cfg.cont_x;
                    chunk_w = 0.0;
                    chunk_off = atom.char_offset + ci;
                }
                chunk.push(ch);
                chunk_w += cw;
            }
            if !chunk.is_empty() {
                line_words.push(PlacedWord {
                    text: chunk,
                    style: atom.style,
                    width: chunk_w,
                    space_before: false,
                    char_offset: chunk_off,
                });
                cur_x += chunk_w;
            }
        } else {
            let sp = !line_words.is_empty() && atom.space_before;
            if sp {
                cur_x += space_w;
            }
            line_words.push(PlacedWord {
                text: atom.text.clone(),
                style: atom.style,
                width: w,
                space_before: sp,
                char_offset: atom.char_offset,
            });
            cur_x += w;
        }
    }

    flush_line(&mut line_words, line_idx, true, out);
}

/// Typeset structured blocks into display lines using the provided font width measurer.
pub fn typeset_blocks<M>(blocks: &[Block], prefs: ReaderPrefs, mut measure: M) -> Vec<TypesetLine>
where
    M: FnMut(&str, InlineStyle, i32) -> f64,
{
    let max_w = f64::from(prefs.text_width());
    let base_size = prefs.font_size;
    let justify = prefs.alignment == TextAlign::Justified;
    let mut lines: Vec<TypesetLine> = Vec::new();
    let mut char_offset = 0usize;

    for block in blocks {
        match block {
            Block::Heading { level, runs } => {
                if !lines.is_empty() && lines.last().is_some_and(|l| l.kind != LineKind::Blank) {
                    lines.push(TypesetLine::blank(base_size, char_offset));
                }
                let heading_size = match level {
                    1 => (base_size + 6).min(46),
                    2 => (base_size + 3).min(42),
                    _ => (base_size + 1).min(40),
                };
                let (atoms, next_off) = tokenize_runs(runs, char_offset, true);
                char_offset = next_off;
                let cfg = WrapConfig {
                    kind: LineKind::Heading(*level),
                    font_size: heading_size,
                    first_x: 0.0,
                    cont_x: 0.0,
                    max_width: max_w,
                    justify: false,
                    prefix_bullet: None,
                };
                wrap_atoms(&atoms, &cfg, &mut measure, &mut lines);
                lines.push(TypesetLine::blank(base_size, char_offset));
            }
            Block::Paragraph { runs, indent } => {
                let first_x = if *indent {
                    f64::from(base_size) * 1.15
                } else {
                    0.0
                };
                let (atoms, next_off) = tokenize_runs(runs, char_offset, false);
                char_offset = next_off;
                let cfg = WrapConfig {
                    kind: LineKind::Normal,
                    font_size: base_size,
                    first_x,
                    cont_x: 0.0,
                    max_width: max_w,
                    justify,
                    prefix_bullet: None,
                };
                wrap_atoms(&atoms, &cfg, &mut measure, &mut lines);
            }
            Block::Blockquote { runs } => {
                if !lines.is_empty() && lines.last().is_some_and(|l| l.kind != LineKind::Blank) {
                    lines.push(TypesetLine::blank(base_size, char_offset));
                }
                let (atoms, next_off) = tokenize_runs(runs, char_offset, false);
                char_offset = next_off;
                let cfg = WrapConfig {
                    kind: LineKind::Blockquote,
                    font_size: base_size,
                    first_x: 24.0,
                    cont_x: 24.0,
                    max_width: (max_w - 8.0).max(120.0),
                    justify,
                    prefix_bullet: None,
                };
                wrap_atoms(&atoms, &cfg, &mut measure, &mut lines);
                lines.push(TypesetLine::blank(base_size, char_offset));
            }
            Block::ListItem { runs } => {
                let (atoms, next_off) = tokenize_runs(runs, char_offset, false);
                char_offset = next_off;
                let cfg = WrapConfig {
                    kind: LineKind::ListItem,
                    font_size: base_size,
                    first_x: 28.0,
                    cont_x: 28.0,
                    max_width: max_w,
                    justify,
                    prefix_bullet: Some(10.0),
                };
                wrap_atoms(&atoms, &cfg, &mut measure, &mut lines);
            }
            Block::CodeBlock { text } => {
                if !lines.is_empty() && lines.last().is_some_and(|l| l.kind != LineKind::Blank) {
                    lines.push(TypesetLine::blank(base_size, char_offset));
                }
                let code_size = (base_size - 4).max(14);
                let code_style = InlineStyle {
                    bold: false,
                    italic: false,
                    code: true,
                };
                let code_x = 14.0;
                let code_max = (max_w - code_x).max(100.0);
                for raw_line in text.lines() {
                    if raw_line.is_empty() {
                        lines.push(TypesetLine::blank(code_size, char_offset));
                        char_offset += 1;
                        continue;
                    }
                    let mut chunk = String::new();
                    let mut chunk_w = 0.0;
                    let mut chunk_off = char_offset;
                    for ch in raw_line.chars() {
                        let mut buf = [0u8; 4];
                        let s = ch.encode_utf8(&mut buf);
                        let cw = measure(s, code_style, code_size);
                        if !chunk.is_empty() && chunk_w + cw > code_max {
                            let plain = chunk.clone();
                            lines.push(TypesetLine {
                                kind: LineKind::Code,
                                font_size: code_size,
                                spans: vec![PositionedSpan {
                                    x_offset: code_x,
                                    text: std::mem::take(&mut chunk),
                                    style: code_style,
                                }],
                                plain_text: plain,
                                char_offset: chunk_off,
                            });
                            chunk_w = 0.0;
                            chunk_off = char_offset;
                        }
                        chunk.push(ch);
                        chunk_w += cw;
                        char_offset += 1;
                    }
                    if !chunk.is_empty() {
                        let plain = chunk.clone();
                        lines.push(TypesetLine {
                            kind: LineKind::Code,
                            font_size: code_size,
                            spans: vec![PositionedSpan {
                                x_offset: code_x,
                                text: chunk,
                                style: code_style,
                            }],
                            plain_text: plain,
                            char_offset: chunk_off,
                        });
                    }
                    char_offset += 1;
                }
                lines.push(TypesetLine::blank(base_size, char_offset));
            }
            Block::HorizontalRule => {
                lines.push(TypesetLine {
                    kind: LineKind::Rule,
                    font_size: base_size,
                    spans: Vec::new(),
                    plain_text: String::new(),
                    char_offset,
                });
            }
        }
    }

    while lines.last().is_some_and(|l| l.kind == LineKind::Blank) {
        lines.pop();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FontFamily, LineSpacing, Margin};

    fn mock_measure(text: &str, _style: InlineStyle, font_size: i32) -> f64 {
        text.chars().count() as f64 * (f64::from(font_size) * 0.5)
    }

    #[test]
    fn decodes_named_and_numeric_html_entities() {
        let raw =
            "Fish &amp; Chips &mdash; &ldquo;Good&rdquo; &#8217;19 &#x2026; &lt;ok&gt;&nbsp;!";
        assert_eq!(
            decode_entities(raw),
            "Fish & Chips \u{2014} \u{201C}Good\u{201D} \u{2019}19 \u{2026} <ok> !"
        );
        // Unknown entity stays untouched
        assert_eq!(decode_entities("a &unknown; b"), "a &unknown; b");
    }

    #[test]
    fn parses_xhtml_blocks_inline_styles_and_skips_head_style_script_svg() {
        let html = r#"<?xml version="1.0"?>
        <html>
          <head><title>Hidden Title</title><style>p { color: red; }</style></head>
          <body>
            <script>alert('no');</script>
            <svg><text>ignored svg</text></svg>
            <!-- ignored comment -->
            <h1>Chapter One</h1>
            <p>Hello <b>bold <i>both</i></b> and <em>italic</em> &mdash; world.<br/>Next line.</p>
            <p>Second paragraph gets indent.</p>
            <blockquote>A wise <i>quote</i>.</blockquote>
            <ul><li>First bullet</li><li>Second <code>item</code></li></ul>
            <hr/>
            <pre>let x = 1;
let y = 2;</pre>
          </body>
        </html>"#;

        let blocks = parse_xhtml(html);
        let plain = blocks_to_plain_text(&blocks);
        assert!(!plain.contains("Hidden Title"));
        assert!(!plain.contains("color: red"));
        assert!(!plain.contains("alert"));
        assert!(!plain.contains("ignored svg"));
        assert!(!plain.contains("ignored comment"));

        assert!(matches!(blocks[0], Block::Heading { level: 1, .. }));
        match &blocks[1] {
            Block::Paragraph { runs, indent } => {
                assert!(!indent, "first paragraph after heading should not indent");
                assert!(runs.iter().any(|r| r.style.bold && !r.style.italic));
                assert!(runs.iter().any(|r| r.style.bold && r.style.italic));
                assert!(runs.iter().any(|r| !r.style.bold && r.style.italic));
            }
            other => panic!("expected Paragraph, got {other:?}"),
        }
        assert!(matches!(blocks[2], Block::Paragraph { indent: true, .. }));
        assert!(matches!(blocks[3], Block::Blockquote { .. }));
        assert!(matches!(blocks[4], Block::ListItem { .. }));
        assert!(matches!(blocks[5], Block::ListItem { .. }));
        assert!(matches!(blocks[6], Block::HorizontalRule));
        assert!(matches!(blocks[7], Block::CodeBlock { .. }));
    }

    #[test]
    fn justified_alignment_expands_non_final_lines_and_keeps_final_left() {
        let blocks = vec![Block::Paragraph {
            runs: vec![StyledRun {
                text: "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu".into(),
                style: InlineStyle::default(),
            }],
            indent: false,
        }];
        let prefs = ReaderPrefs {
            font_size: 28,
            margin: Margin::Wide, // text_width = 606
            spacing: LineSpacing::Normal,
            font_family: FontFamily::Serif,
            alignment: TextAlign::Justified,
            night_mode: false,
            pdf_auto_crop: false,
        };
        let lines = typeset_blocks(&blocks, prefs, mock_measure);
        assert!(lines.len() >= 2, "expected multiple wrapped lines");

        // First (non-final) line should stretch to the right margin
        let first = &lines[0];
        let last_span = first.spans.last().unwrap();
        let right_edge =
            last_span.x_offset + mock_measure(&last_span.text, last_span.style, first.font_size);
        let max_w = f64::from(prefs.text_width());
        assert!(
            (right_edge - max_w).abs() < 1.0,
            "expected justified line right edge {right_edge} near {max_w}"
        );

        // Final line should stay left-aligned (merged single span at x = 0)
        let last = lines.last().unwrap();
        assert_eq!(last.spans.len(), 1);
        assert_eq!(last.spans[0].x_offset, 0.0);
    }

    #[test]
    fn typesets_headings_blockquotes_bullets_rules_and_code() {
        let html = "<h2>Title</h2><blockquote>Quoted text</blockquote><ul><li>Item</li></ul><hr/><pre>fn main() {}</pre>";
        let blocks = parse_xhtml(html);
        let prefs = ReaderPrefs::default();
        let lines = typeset_blocks(&blocks, prefs, mock_measure);

        assert!(lines.iter().any(|l| l.kind == LineKind::Heading(2)));
        assert!(lines.iter().any(|l| l.kind == LineKind::Blockquote));
        assert!(lines.iter().any(|l| {
            l.kind == LineKind::ListItem && l.spans.iter().any(|s| s.text == "\u{2022}")
        }));
        assert!(lines.iter().any(|l| l.kind == LineKind::Rule));
        assert!(
            lines
                .iter()
                .any(|l| { l.kind == LineKind::Code && l.spans.iter().all(|s| s.style.code) })
        );
    }
}
