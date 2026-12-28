//! Markdown as a flat, bounded list of blocks, for the rendered preview.
//!
//! The text is untrusted: everything is limited (see the constants), nothing
//! here recurses, and what is left out is said in [`Document::cuts`]. Link and
//! picture targets are only kept here; what may be opened or read is decided
//! by [`super::preview`].

mod autolink;
mod plain;

use std::collections::HashMap;
use std::sync::Arc;

use pulldown_cmark::{
    Alignment, CodeBlockKind, Event, LinkType, MetadataBlockKind, Options, Parser, Tag, TagEnd,
};

use super::preview::{picture_path, visible_target};
use super::syntax::language::language_for_info;
use super::syntax::{Language, LexState, Span, languages};
use super::wrap_chunks;
use crate::CancelToken;
use crate::i18n::{Fill, gettext};

/// The most characters a table column asks room for: enough for a sentence
/// in a wide view, so that it wraps only where the view is narrower.
const COLUMN_CHARS: u16 = 200;
/// Most bytes of a document that are read: the parser keeps a tree of all of
/// it in memory, about 40 bytes a byte of text at worst.
pub const MAX_SOURCE_BYTES: u64 = 4 * 1024 * 1024;
/// Most blocks (rows of the view).
pub const MAX_BLOCKS: usize = 20_000;
/// Most text kept in the blocks (reference links repeat their targets).
const MAX_OUTPUT: usize = 16 * 1024 * 1024;
/// Most containers (quotes, lists) within each other. The parser walks all of
/// them for every line.
pub const MAX_NESTING: usize = 64;
/// Deepest indentation shown.
const MAX_INDENT: u8 = 12;
/// Most columns of a table that are shown.
pub const MAX_COLUMNS: usize = 16;
/// Most cells of all tables.
pub const MAX_CELLS: usize = 20_000;
/// Longest link target; a longer one is no link.
const MAX_TARGET: usize = 2048;
/// Longest text of one block: longer ones continue in the next, as laying out
/// one huge paragraph is slow.
const PIECE_BYTES: usize = 4096;
/// Most differently styled parts, and lines of code, of one block.
const PIECE_RUNS: usize = 256;
const PIECE_LINES: usize = 40;

/// Styles of a [`Run`], combined as bits.
pub mod style {
    pub const EMPHASIS: u8 = 1;
    pub const STRONG: u8 = 2;
    pub const STRIKE: u8 = 4;
    pub const CODE: u8 = 8;
    /// HTML of the document, shown as text.
    pub const HTML: u8 = 16;
    pub const SUPERSCRIPT: u8 = 32;
    /// A note of lcmd (a picture that is not loaded).
    pub const NOTE: u8 = 64;
}

/// A piece of text with one style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub style: u8,
    /// The target of a link, with hidden characters made visible.
    pub link: Option<Arc<str>>,
}

/// The text of a paragraph, heading or cell.
pub type Inline = Vec<Run>;

/// What stands before the first block of a list item or footnote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    Bullet,
    Number(u64),
    Task(bool),
    Footnote(u32),
}

/// How the cells of a column are aligned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
}

/// What the columns of one table share: how wide (in characters, about) and
/// how aligned each is.
#[derive(Debug, PartialEq, Eq)]
pub struct Columns {
    pub widths: Vec<u16>,
    pub aligns: Vec<Align>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Paragraph(Inline),
    Heading {
        level: u8,
        text: Inline,
    },
    Code {
        text: String,
        /// Syntax colours of `text`.
        spans: Vec<Span>,
        /// All of a block that goes over several pieces, as the source has
        /// it: set in the first.
        whole: Option<Arc<str>>,
    },
    Row {
        cells: Vec<Inline>,
        header: bool,
        columns: Arc<Columns>,
    },
    Rule,
    /// A picture that may be read from the document's folder.
    Picture {
        target: String,
        alt: String,
        link: Option<Arc<str>>,
    },
    /// HTML of the document, shown as text.
    Html(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The line of the source (from 0) where it starts.
    pub line: u32,
    /// How many block quotes it is in.
    pub quote: u8,
    /// How many lists (and footnotes) it is in.
    pub indent: u8,
    pub marker: Option<Marker>,
    /// It continues the block before it.
    pub joined: bool,
    /// The next block goes on in the same line of the source.
    pub mid_line: bool,
    pub kind: BlockKind,
}

/// Why a document is not shown in full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// Only the start of the file was read.
    Size,
    /// Too many blocks or too much text.
    Length,
    /// Quotes or lists are nested too deeply: the text ends before that.
    Nesting,
    /// Columns or cells of tables are left out.
    Table,
}

#[derive(Debug, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
    /// Headings and footnotes by name, for `#…` links: the block they start.
    pub anchors: HashMap<String, usize>,
    pub cuts: Vec<Cut>,
}

impl Document {
    /// The block nearest to the source line `line`: the last one that starts
    /// at or before it.
    #[must_use]
    pub fn block_at_line(&self, line: u64) -> usize {
        // Footnotes are moved to the end: the order of blocks is not quite
        // that of lines.
        let mut found = (0, 0);
        for (index, block) in self.blocks.iter().enumerate() {
            if u64::from(block.line) <= line && block.line > found.1 {
                found = (index, block.line);
            }
        }
        found.0
    }
}

/// The offset where the text nests too deeply, when it does.
fn nesting_limit(text: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if nesting(line.as_bytes()) > MAX_NESTING {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// How deeply the start of a line can nest: quote and list markers, and for a
/// list item its indentation.
fn nesting(line: &[u8]) -> usize {
    let rule = line
        .iter()
        .all(|byte| matches!(byte, b'-' | b'*' | b'_' | b' ' | b'\t' | b'\r' | b'\n'));
    if rule && !line.contains(&b'+') {
        // A thematic break, however long, unless it is a nest of list markers.
        let marks = line
            .iter()
            .filter(|byte| matches!(byte, b'-' | b'*' | b'_'))
            .count();
        if marks >= 3 && one_mark_kind(line) {
            return 0;
        }
    }
    let (mut at, mut quotes, mut lists, mut indent) = (0, 0, 0, 0);
    loop {
        match line.get(at) {
            Some(b' ') => {
                indent += usize::from(quotes + lists == 0);
                at += 1;
            }
            Some(b'\t') => {
                indent += 4 * usize::from(quotes + lists == 0);
                at += 1;
            }
            Some(b'>') => {
                quotes += 1;
                at += 1;
            }
            Some(b'-' | b'*' | b'+')
                if matches!(line.get(at + 1), None | Some(b' ' | b'\t' | b'\r' | b'\n')) =>
            {
                lists += 1;
                at += 1;
            }
            Some(b'[') if line.get(at + 1) == Some(&b'^') => {
                let Some(end) = line[at..].iter().take(64).position(|&byte| byte == b']') else {
                    break;
                };
                if line.get(at + end + 1) != Some(&b':') {
                    break;
                }
                lists += 1;
                at += end + 2;
            }
            Some(byte) if byte.is_ascii_digit() => {
                let digits = line[at..]
                    .iter()
                    .take(10)
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                if !matches!(line.get(at + digits), Some(b'.' | b')')) {
                    break;
                }
                lists += 1;
                at += digits + 1;
            }
            _ => break,
        }
    }
    quotes + lists + if lists > 0 { indent / 2 } else { 0 }
}

fn one_mark_kind(line: &[u8]) -> bool {
    let mut marks = line
        .iter()
        .filter(|byte| matches!(byte, b'-' | b'*' | b'_'));
    let first = marks.next();
    marks.all(|mark| Some(mark) == first)
}

/// The name a heading is linked by: lower case, punctuation left out, blanks
/// as hyphens.
fn slug(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' | '_' => Some(c),
            c if c.is_alphanumeric() => Some(c),
            _ => None,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// HTML without its comments.
fn without_comments(html: &str) -> String {
    let mut kept = String::new();
    let mut rest = html;
    while let Some(start) = rest.find("<!--") {
        kept.push_str(&rest[..start]);
        match rest[start + 4..].find("-->") {
            Some(end) => rest = &rest[start + 4 + end + 3..],
            None => rest = "",
        }
    }
    kept.push_str(rest);
    kept
}

enum Container {
    Quote,
    /// The number of the next item of an ordered list.
    List(Option<u64>),
    Item(Option<Marker>),
    Footnote(Option<Marker>),
}

/// The open block of text.
enum Text {
    Paragraph,
    Heading(u8),
    Cell,
}

struct Image {
    target: String,
    alt: String,
}

struct Table {
    aligns: Vec<Align>,
    /// Lines, header flags and cells of the rows.
    rows: Vec<(u32, bool, Vec<Inline>)>,
    cells: Vec<Inline>,
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    footnotes: Vec<Block>,
    anchors: HashMap<String, usize>,
    /// Headings seen by name, for the numbers of repeated ones.
    names: HashMap<String, u32>,
    /// Footnote labels and their numbers.
    labels: HashMap<String, u32>,
    containers: Vec<Container>,
    in_footnote: u32,
    text: Option<(Text, u32, Inline)>,
    /// Depths of emphasis, strong, strikethrough and superscript.
    styles: [u32; 4],
    links: Vec<Option<Arc<str>>>,
    image: Option<Image>,
    image_depth: u32,
    code: Option<(u32, u8, String)>,
    html: Option<(u32, String)>,
    table: Option<Table>,
    cells: usize,
    output: usize,
    cuts: Vec<Cut>,
}

impl Builder {
    fn cut(&mut self, cut: Cut) {
        if !self.cuts.contains(&cut) {
            self.cuts.push(cut);
        }
    }

    fn full(&self) -> bool {
        self.blocks.len() + self.footnotes.len() >= MAX_BLOCKS || self.output >= MAX_OUTPUT
    }

    fn push(&mut self, line: u32, joined: bool, kind: BlockKind) {
        if self.full() {
            self.cut(Cut::Length);
            return;
        }
        let (mut quote, mut indent) = (0_u8, 0_u8);
        for container in &self.containers {
            match container {
                Container::Quote => quote = quote.saturating_add(1),
                Container::Item(_) | Container::Footnote(_) => indent = indent.saturating_add(1),
                Container::List(_) => {}
            }
        }
        let marker = self
            .containers
            .iter_mut()
            .rev()
            .find_map(|container| match container {
                Container::Item(marker) | Container::Footnote(marker) => Some(marker.take()),
                _ => None,
            })
            .flatten();
        let block = Block {
            line,
            quote: quote.min(MAX_INDENT),
            indent: indent.min(MAX_INDENT),
            marker,
            joined,
            mid_line: false,
            kind,
        };
        if self.in_footnote > 0 {
            self.footnotes.push(block);
        } else {
            self.blocks.push(block);
        }
    }

    /// The block just added is cut within a line.
    fn mark_mid_line(&mut self) {
        let blocks = if self.in_footnote > 0 {
            &mut self.footnotes
        } else {
            &mut self.blocks
        };
        if let Some(block) = blocks.last_mut() {
            block.mid_line = true;
        }
    }

    /// Adds text to the open block, opening a paragraph when there is none
    /// (the items of a tight list have their text bare).
    fn add(&mut self, line: u32, text: &str, style: u8) {
        if let Some(image) = &mut self.image {
            if image.alt.len() < MAX_TARGET {
                image.alt.push_str(text);
            }
            return;
        }
        if text.is_empty() || self.output >= MAX_OUTPUT {
            return;
        }
        let [emphasis, strong, strike, superscript] = self.styles;
        let style = style
            | if emphasis > 0 { style::EMPHASIS } else { 0 }
            | if strong > 0 { style::STRONG } else { 0 }
            | if strike > 0 { style::STRIKE } else { 0 }
            | if superscript > 0 {
                style::SUPERSCRIPT
            } else {
                0
            };
        let target = self.links.last().cloned().flatten();
        self.output += text.len();
        let (_, _, runs) = self
            .text
            .get_or_insert_with(|| (Text::Paragraph, line, Vec::new()));
        match runs.last_mut() {
            Some(last)
                if last.style == style
                    && last.link == target
                    && last.text.len() + text.len() <= PIECE_BYTES =>
            {
                last.text.push_str(text);
            }
            _ => {
                self.output += 64 + target.as_ref().map_or(0, |target| target.len());
                runs.push(Run {
                    text: text.to_owned(),
                    style,
                    link: target,
                });
            }
        }
    }

    /// Ends the open paragraph or heading.
    fn flush(&mut self) {
        if matches!(self.text, Some((Text::Cell, ..))) {
            return;
        }
        let Some((kind, line, runs)) = self.text.take() else {
            return;
        };
        if let Text::Heading(_) = kind {
            let name = slug(&runs.iter().map(|run| run.text.as_str()).collect::<String>());
            let seen = self.names.entry(name.clone()).or_insert(0);
            let name = if *seen == 0 {
                name
            } else {
                format!("{name}-{seen}")
            };
            *seen += 1;
            if self.in_footnote == 0 {
                self.anchors.entry(name).or_insert(self.blocks.len());
            }
        }
        let runs = autolink::link_addresses(runs, &mut self.output);
        for (index, piece) in pieces(runs).into_iter().enumerate() {
            let kind = match kind {
                Text::Heading(level) => BlockKind::Heading { level, text: piece },
                _ => BlockKind::Paragraph(piece),
            };
            self.push(line, index > 0, kind);
        }
    }

    fn code_block(&mut self, line: u32, language: Option<&'static Language>, text: &str) {
        let highlighter = language.map(Language::highlighter);
        let mut state = LexState::default();
        let text = text.strip_suffix('\n').unwrap_or(text);
        let mut piece = String::new();
        let mut spans = Vec::new();
        let (mut lines, mut first, mut joined) = (0, line, false);
        let mut found = Vec::new();
        let long = text.len() > PIECE_BYTES || text.split('\n').nth(PIECE_LINES).is_some();
        let mut whole: Option<Arc<str>> = long.then(|| {
            let lines: Vec<&str> = text
                .split('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line))
                .collect();
            lines.join("\n").into()
        });
        self.output += whole.as_ref().map_or(0, |whole| whole.len());
        for (number, source) in text.split('\n').enumerate() {
            if self.full() {
                self.cut(Cut::Length);
                return;
            }
            let source = source.strip_suffix('\r').unwrap_or(source);
            found.clear();
            if let Some(highlighter) = highlighter {
                state = highlighter.lex_line(source, state, &mut found);
            }
            for range in wrap_chunks(source, PIECE_BYTES) {
                if lines > 0 && (lines >= PIECE_LINES || piece.len() + range.len() > PIECE_BYTES) {
                    self.output += piece.len();
                    let kind = BlockKind::Code {
                        text: std::mem::take(&mut piece),
                        spans: std::mem::take(&mut spans),
                        whole: whole.take(),
                    };
                    self.push(first, joined, kind);
                    if range.start > 0 {
                        self.mark_mid_line();
                    }
                    joined = true;
                    lines = 0;
                }
                if lines == 0 {
                    // The line of the fence stands for the first piece.
                    if joined {
                        let number = u32::try_from(number).unwrap_or(u32::MAX);
                        first = line.saturating_add(number).saturating_add(1);
                    }
                } else {
                    piece.push('\n');
                }
                let base = u32::try_from(piece.len()).unwrap_or(u32::MAX);
                spans.extend(
                    super::syntax::spans_in_row(&found, range.clone())
                        .into_iter()
                        .map(|span| Span {
                            start: span.start + base,
                            end: span.end + base,
                            kind: span.kind,
                        }),
                );
                piece.push_str(&source[range]);
                lines += 1;
            }
        }
        self.output += piece.len();
        let kind = BlockKind::Code {
            text: piece,
            spans,
            whole,
        };
        self.push(first, joined, kind);
    }

    fn html_block(&mut self, line: u32, html: &str) {
        let html = without_comments(html);
        let html = html.trim_matches(['\n', '\r']);
        if html.trim().is_empty() {
            return;
        }
        let mut rest = html;
        let mut joined = false;
        while !rest.is_empty() && !self.full() {
            // Only the start is looked at, or one long line would be read
            // once for every piece.
            let mut window = rest.len().min(PIECE_BYTES + 4);
            while !rest.is_char_boundary(window) {
                window -= 1;
            }
            let head = &rest[..window];
            let mut end = head
                .match_indices('\n')
                .nth(PIECE_LINES - 1)
                .map_or(window, |(at, _)| at);
            if end > PIECE_BYTES {
                end = wrap_chunks(head, PIECE_BYTES)[0].end;
            }
            let (piece, after) = rest.split_at(end);
            self.output += piece.len();
            self.push(line, joined, BlockKind::Html(piece.to_owned()));
            if !after.is_empty() && !after.starts_with('\n') {
                self.mark_mid_line();
            }
            joined = true;
            rest = after.strip_prefix('\n').unwrap_or(after);
        }
        if !rest.is_empty() {
            self.cut(Cut::Length);
        }
    }

    fn table_done(&mut self) {
        let Some(table) = self.table.take() else {
            return;
        };
        let count = table.aligns.len().min(MAX_COLUMNS);
        let mut widths = vec![1_u16; count];
        for (_, _, cells) in &table.rows {
            for (width, cell) in widths.iter_mut().zip(cells) {
                let chars: usize = cell
                    .iter()
                    .map(|run| run.text.chars().take(COLUMN_CHARS.into()).count())
                    .sum();
                *width = (*width).max(u16::try_from(chars).unwrap_or(u16::MAX).min(COLUMN_CHARS));
            }
        }
        let columns = Arc::new(Columns {
            widths,
            aligns: table.aligns.into_iter().take(count).collect(),
        });
        for (line, header, mut cells) in table.rows {
            cells.resize(count, Vec::new());
            let columns = columns.clone();
            self.push(
                line,
                false,
                BlockKind::Row {
                    cells,
                    header,
                    columns,
                },
            );
        }
    }

    fn row_done(&mut self, line: u32, header: bool) {
        let Some(table) = &mut self.table else { return };
        let mut cells = std::mem::take(&mut table.cells);
        if cells.len() > MAX_COLUMNS {
            cells.truncate(MAX_COLUMNS);
            self.cut(Cut::Table);
        }
        if self.cells + cells.len() > MAX_CELLS {
            self.cut(Cut::Table);
            return;
        }
        self.cells += cells.len();
        if let Some(table) = &mut self.table {
            table.rows.push((line, header, cells));
        }
    }

    fn footnote_number(&mut self, label: &str) -> u32 {
        let next = u32::try_from(self.labels.len() + 1).unwrap_or(u32::MAX);
        *self.labels.entry(label.to_owned()).or_insert(next)
    }

    fn image_done(&mut self, line: u32) {
        let Some(image) = self.image.take() else {
            return;
        };
        let alt = if image.alt.trim().is_empty() {
            gettext("picture")
        } else {
            image.alt.chars().take(500).collect()
        };
        // A picture takes a block of its own, so not in a heading or cell.
        let own_block = matches!(self.text, None | Some((Text::Paragraph, ..)));
        if own_block && picture_path(&image.target).is_some() {
            self.flush();
            let around = self.links.last().cloned().flatten();
            self.output += image.target.len() + alt.len();
            self.push(
                line,
                false,
                BlockKind::Picture {
                    target: image.target,
                    alt,
                    link: around,
                },
            );
        } else {
            // Translators: shown in a rendered document in place of a picture
            // that is not loaded; {text} is the text the document gives for it.
            let note = gettext("[{text} (picture not loaded)]").fill(&[("text", &alt)]);
            self.add(line, &note, style::NOTE);
        }
    }

    fn start(&mut self, line: u32, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.flush(),
            Tag::Heading { level, .. } => {
                self.flush();
                self.text = Some((Text::Heading(level as u8), line, Vec::new()));
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.containers.push(Container::Quote);
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let language = match kind {
                    CodeBlockKind::Fenced(info) => language_for_info(&info),
                    CodeBlockKind::Indented => 0,
                };
                self.code = Some((line, language, String::new()));
            }
            Tag::MetadataBlock(kind) => {
                let name = match kind {
                    MetadataBlockKind::YamlStyle => "yaml",
                    MetadataBlockKind::PlusesStyle => "toml",
                };
                self.code = Some((line, language_for_info(name), String::new()));
            }
            Tag::HtmlBlock => {
                self.flush();
                self.html = Some((line, String::new()));
            }
            Tag::List(first) => {
                self.flush();
                // An item that starts with a list keeps its marker above it.
                if matches!(self.containers.last(), Some(Container::Item(Some(_)))) {
                    self.push(line, false, BlockKind::Paragraph(Vec::new()));
                }
                self.containers.push(Container::List(first));
            }
            Tag::Item => {
                self.flush();
                let marker = match self.containers.last_mut() {
                    Some(Container::List(Some(number))) => {
                        let marker = Marker::Number(*number);
                        *number = number.saturating_add(1);
                        marker
                    }
                    _ => Marker::Bullet,
                };
                self.containers.push(Container::Item(Some(marker)));
            }
            Tag::FootnoteDefinition(label) => {
                self.flush();
                let number = self.footnote_number(&label);
                self.in_footnote += 1;
                self.containers
                    .push(Container::Footnote(Some(Marker::Footnote(number))));
            }
            Tag::Table(aligns) => {
                self.flush();
                self.table = Some(Table {
                    aligns: aligns
                        .iter()
                        .map(|align| match align {
                            Alignment::Center => Align::Center,
                            Alignment::Right => Align::End,
                            Alignment::None | Alignment::Left => Align::Start,
                        })
                        .collect(),
                    rows: Vec::new(),
                    cells: Vec::new(),
                });
            }
            Tag::TableCell => self.text = Some((Text::Cell, line, Vec::new())),
            Tag::Emphasis => self.styles[0] += 1,
            Tag::Strong => self.styles[1] += 1,
            Tag::Strikethrough => self.styles[2] += 1,
            Tag::Superscript => self.styles[3] += 1,
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => {
                let target = if link_type == LinkType::Email {
                    format!("mailto:{dest_url}")
                } else {
                    dest_url.to_string()
                };
                self.links.push(
                    (!target.is_empty() && target.len() <= MAX_TARGET)
                        .then(|| visible_target(&target).into()),
                );
            }
            Tag::Image { dest_url, .. } => {
                if self.image.is_none() {
                    let target = if dest_url.len() <= MAX_TARGET {
                        dest_url.to_string()
                    } else {
                        String::new()
                    };
                    self.image = Some(Image {
                        target,
                        alt: String::new(),
                    });
                } else {
                    self.image_depth += 1;
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, line: u32, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) => self.flush(),
            TagEnd::BlockQuote(_) | TagEnd::List(_) => {
                self.flush();
                self.containers.pop();
            }
            TagEnd::Item | TagEnd::FootnoteDefinition => {
                self.flush();
                // An item without text still shows its marker.
                if matches!(
                    self.containers.last(),
                    Some(Container::Item(Some(_)) | Container::Footnote(Some(_)))
                ) {
                    self.push(line, false, BlockKind::Paragraph(Vec::new()));
                }
                self.containers.pop();
                if tag == TagEnd::FootnoteDefinition {
                    self.in_footnote = self.in_footnote.saturating_sub(1);
                }
            }
            TagEnd::CodeBlock | TagEnd::MetadataBlock(_) => {
                if let Some((start, language, text)) = self.code.take() {
                    let language = usize::from(language)
                        .checked_sub(1)
                        .and_then(|index| languages().get(index));
                    self.code_block(start, language, &text);
                }
            }
            TagEnd::HtmlBlock => {
                if let Some((start, html)) = self.html.take() {
                    self.html_block(start, &html);
                }
            }
            TagEnd::Table => self.table_done(),
            TagEnd::TableHead => self.row_done(line, true),
            TagEnd::TableRow => self.row_done(line, false),
            TagEnd::TableCell => {
                if let (Some((Text::Cell, _, runs)), Some(table)) =
                    (self.text.take(), &mut self.table)
                {
                    let runs = autolink::link_addresses(runs, &mut self.output);
                    table.cells.push(runs);
                }
            }
            TagEnd::Emphasis => self.styles[0] = self.styles[0].saturating_sub(1),
            TagEnd::Strong => self.styles[1] = self.styles[1].saturating_sub(1),
            TagEnd::Strikethrough => self.styles[2] = self.styles[2].saturating_sub(1),
            TagEnd::Superscript => self.styles[3] = self.styles[3].saturating_sub(1),
            TagEnd::Link => {
                self.links.pop();
            }
            TagEnd::Image => {
                if self.image_depth > 0 {
                    self.image_depth -= 1;
                } else {
                    self.image_done(line);
                }
            }
            _ => {}
        }
    }

    fn event(&mut self, line: u32, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(line, tag),
            Event::End(tag) => self.end(line, tag),
            Event::Text(text) => {
                if let Some((_, _, code)) = &mut self.code {
                    code.push_str(&text);
                } else if let Some((_, html)) = &mut self.html {
                    html.push_str(&text);
                } else {
                    self.add(line, &text, 0);
                }
            }
            Event::Code(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.add(line, &text, style::CODE);
            }
            Event::Html(html) => match &mut self.html {
                Some((_, kept)) => kept.push_str(&html),
                None => self.html_block(line, &html),
            },
            Event::InlineHtml(html) => {
                let html = without_comments(&html);
                self.add(line, &html, style::HTML);
            }
            Event::SoftBreak => self.add(line, " ", 0),
            Event::HardBreak => self.add(line, "\n", 0),
            Event::Rule => {
                self.flush();
                self.push(line, false, BlockKind::Rule);
            }
            Event::TaskListMarker(done) => {
                if let Some(Container::Item(marker)) = self.containers.last_mut() {
                    *marker = Some(Marker::Task(done));
                }
            }
            Event::FootnoteReference(label) => {
                let number = self.footnote_number(&label);
                self.links
                    .push(Some(format!("#{}", footnote_anchor(number)).into()));
                self.add(line, &format!("[{number}]"), style::SUPERSCRIPT);
                self.links.pop();
            }
        }
    }

    fn finish(mut self) -> Document {
        self.flush();
        let mut footnotes = std::mem::take(&mut self.footnotes);
        if !footnotes.is_empty() && !self.blocks.is_empty() {
            footnotes.insert(
                0,
                Block {
                    line: footnotes[0].line,
                    quote: 0,
                    indent: 0,
                    marker: None,
                    joined: false,
                    mid_line: false,
                    kind: BlockKind::Rule,
                },
            );
        }
        for block in footnotes {
            if let Some(Marker::Footnote(number)) = block.marker {
                self.anchors
                    .entry(footnote_anchor(number))
                    .or_insert(self.blocks.len());
            }
            self.blocks.push(block);
        }
        Document {
            blocks: self.blocks,
            anchors: self.anchors,
            cuts: self.cuts,
        }
    }
}

fn footnote_anchor(number: u32) -> String {
    format!("footnote-{number}")
}

/// Splits a long text into pieces of at most [`PIECE_BYTES`] bytes and
/// [`PIECE_RUNS`] runs, after a blank where it can.
fn pieces(runs: Inline) -> Vec<Inline> {
    let mut pieces = Vec::new();
    let mut piece = Inline::new();
    let mut length = 0;
    for run in runs {
        if piece.len() >= PIECE_RUNS || length + run.text.len() > PIECE_BYTES && length > 0 {
            pieces.push(std::mem::take(&mut piece));
            length = 0;
        }
        if run.text.len() <= PIECE_BYTES {
            length += run.text.len();
            piece.push(run);
            continue;
        }
        for range in wrap_chunks(&run.text, PIECE_BYTES) {
            if !piece.is_empty() {
                pieces.push(std::mem::take(&mut piece));
            }
            length = range.len();
            piece.push(Run {
                text: run.text[range].to_owned(),
                style: run.style,
                link: run.link.clone(),
            });
        }
    }
    pieces.push(piece);
    pieces
}

/// Parses `text` (cut to [`MAX_SOURCE_BYTES`] by the caller, which passes
/// `cut` when it did) into blocks.
///
/// Returns `None` when `cancel` is set.
#[must_use]
pub fn parse(text: &str, cut: bool, cancel: &CancelToken) -> Option<Document> {
    let mut builder = Builder::default();
    if cut {
        builder.cut(Cut::Size);
    }
    let text = match nesting_limit(text) {
        Some(end) => {
            builder.cut(Cut::Nesting);
            &text[..end]
        }
        None => text,
    };
    let newlines: Vec<usize> = memchr::memchr_iter(b'\n', text.as_bytes()).collect();
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS;
    if cancel.is_cancelled() {
        return None;
    }
    for (count, (event, range)) in Parser::new_ext(text, options)
        .into_offset_iter()
        .enumerate()
    {
        if count % 256 == 0 && cancel.is_cancelled() {
            return None;
        }
        let line = newlines.partition_point(|&at| at < range.start);
        builder.event(u32::try_from(line).unwrap_or(u32::MAX), event);
        if builder.full() {
            builder.cut(Cut::Length);
            break;
        }
    }
    Some(builder.finish())
}

#[cfg(test)]
mod tests;
