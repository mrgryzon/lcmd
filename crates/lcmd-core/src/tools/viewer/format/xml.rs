//! The XML formatter: a streaming scanner and two passes over the text.
//!
//! Why an own scanner and not `quick-xml`: the formatter has to show a broken
//! or truncated file as far as it goes (a reader stops at the first error),
//! has to hand every construct back byte for byte (comments, CDATA sections,
//! processing instructions, the document type with its internal subset, the
//! attributes of a tag with their own line breaks), and has to work in pieces
//! of a file that is never loaded whole.
//!
//! Only white space *between* markup is changed, and only where it cannot
//! matter. An element is kept exactly as written (its start tag, content and
//! end tag, with everything inside) when it holds text next to other things
//! (mixed content, `<p>a <b>b</b> c</p>`), when it holds nothing but text or
//! is empty, or when it says `xml:space="preserve"`. Every other element has
//! its children on lines of their own, indented.
//!
//! Whether an element is kept needs the end of the element, so the first pass
//! ([`Analysis`]) records one bit per element (in document order) and the
//! second ([`Printer`]) writes. The caller feeds the same text to both.

use super::{INDENT_WIDTH, MAX_INDENT_LEVELS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    StartTag,
    EndTag,
    Comment,
    Cdata,
    Pi,
    /// `<!DOCTYPE …>` and other `<!` declarations.
    Decl,
}

/// What the scanner found. The `Chunk`s of one construct, joined, are its
/// exact text; `Text` is what lies between constructs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Event<'a> {
    Text(&'a str),
    Begin(Kind),
    Chunk(&'a str),
    End { self_closing: bool },
}

#[derive(Clone, Copy, Debug)]
enum State {
    Text,
    /// After `<`; the text so far is in `pending`.
    Lt,
    /// After `<!`, while it is not yet known which construct this is.
    Bang,
    Tag {
        start: bool,
        quote: Option<char>,
        last: char,
    },
    Comment {
        dashes: u8,
    },
    Cdata {
        brackets: u8,
    },
    Pi {
        question: bool,
    },
    Decl {
        quote: Option<char>,
        brackets: u32,
    },
}

pub(super) struct Scanner {
    state: State,
    pending: String,
}

impl Scanner {
    pub(super) fn new() -> Self {
        Self {
            state: State::Text,
            pending: String::new(),
        }
    }

    pub(super) fn feed(&mut self, text: &str, sink: &mut impl FnMut(Event<'_>)) {
        let mut run = 0;
        for (index, c) in text.char_indices() {
            let next = index + c.len_utf8();
            match self.state {
                State::Text => {
                    if c == '<' {
                        if run < index {
                            sink(Event::Text(&text[run..index]));
                        }
                        self.pending.clear();
                        self.pending.push('<');
                        self.state = State::Lt;
                    }
                }
                State::Lt => {
                    if c == '<' {
                        sink(Event::Text("<"));
                    } else if c == '!' {
                        self.pending.push(c);
                        self.state = State::Bang;
                    } else if c.is_whitespace() || c == '>' {
                        self.pending.push(c);
                        sink(Event::Text(&self.pending));
                        self.state = State::Text;
                        run = next;
                    } else {
                        self.pending.push(c);
                        let (kind, state) = match c {
                            '/' => (
                                Kind::EndTag,
                                State::Tag {
                                    start: false,
                                    quote: None,
                                    last: c,
                                },
                            ),
                            '?' => (Kind::Pi, State::Pi { question: false }),
                            _ => (
                                Kind::StartTag,
                                State::Tag {
                                    start: true,
                                    quote: None,
                                    last: c,
                                },
                            ),
                        };
                        sink(Event::Begin(kind));
                        sink(Event::Chunk(&self.pending));
                        self.state = state;
                        run = next;
                    }
                }
                State::Bang => {
                    self.pending.push(c);
                    let pending = self.pending.as_str();
                    let begun = if pending == "<!--" {
                        Some((Kind::Comment, State::Comment { dashes: 0 }))
                    } else if pending == "<![CDATA[" {
                        Some((Kind::Cdata, State::Cdata { brackets: 0 }))
                    } else if "<!--".starts_with(pending) || "<![CDATA[".starts_with(pending) {
                        None
                    } else {
                        let opened = pending.matches('[').count();
                        let closed = pending.matches(']').count();
                        Some((
                            Kind::Decl,
                            State::Decl {
                                quote: None,
                                brackets: u32::try_from(opened.saturating_sub(closed))
                                    .unwrap_or(u32::MAX),
                            },
                        ))
                    };
                    if let Some((kind, state)) = begun {
                        sink(Event::Begin(kind));
                        sink(Event::Chunk(&self.pending));
                        self.state = state;
                        run = next;
                    }
                }
                State::Tag { start, quote, last } => {
                    let mut end = false;
                    let mut quote = quote;
                    let mut last = last;
                    if let Some(open) = quote {
                        if c == open {
                            quote = None;
                        }
                    } else if c == '"' || c == '\'' {
                        quote = Some(c);
                    } else if c == '>' {
                        end = true;
                    } else if !c.is_whitespace() {
                        last = c;
                    }
                    if end {
                        sink(Event::Chunk(&text[run..next]));
                        sink(Event::End {
                            self_closing: start && last == '/',
                        });
                        self.state = State::Text;
                        run = next;
                    } else {
                        self.state = State::Tag { start, quote, last };
                    }
                }
                State::Comment { dashes } => {
                    if c == '>' && dashes >= 2 {
                        self.close(text, &mut run, next, sink);
                    } else {
                        let dashes = if c == '-' { (dashes + 1).min(2) } else { 0 };
                        self.state = State::Comment { dashes };
                    }
                }
                State::Cdata { brackets } => {
                    if c == '>' && brackets >= 2 {
                        self.close(text, &mut run, next, sink);
                    } else {
                        let brackets = if c == ']' { (brackets + 1).min(2) } else { 0 };
                        self.state = State::Cdata { brackets };
                    }
                }
                State::Pi { question } => {
                    if c == '>' && question {
                        self.close(text, &mut run, next, sink);
                    } else {
                        self.state = State::Pi { question: c == '?' };
                    }
                }
                State::Decl { quote, brackets } => {
                    let (mut quote, mut brackets) = (quote, brackets);
                    let mut end = false;
                    if let Some(open) = quote {
                        if c == open {
                            quote = None;
                        }
                    } else {
                        match c {
                            '"' | '\'' => quote = Some(c),
                            '[' => brackets = brackets.saturating_add(1),
                            ']' => brackets = brackets.saturating_sub(1),
                            '>' if brackets == 0 => end = true,
                            _ => {}
                        }
                    }
                    if end {
                        self.close(text, &mut run, next, sink);
                    } else {
                        self.state = State::Decl { quote, brackets };
                    }
                }
            }
        }
        match self.state {
            State::Text => {
                if run < text.len() {
                    sink(Event::Text(&text[run..]));
                }
            }
            State::Lt | State::Bang => {}
            _ => {
                if run < text.len() {
                    sink(Event::Chunk(&text[run..]));
                }
            }
        }
    }

    fn close(
        &mut self,
        text: &str,
        run: &mut usize,
        next: usize,
        sink: &mut impl FnMut(Event<'_>),
    ) {
        sink(Event::Chunk(&text[*run..next]));
        sink(Event::End {
            self_closing: false,
        });
        self.state = State::Text;
        *run = next;
    }

    /// The end of the text: what is open ends where the text ends.
    pub(super) fn finish(&mut self, sink: &mut impl FnMut(Event<'_>)) {
        match self.state {
            State::Text => {}
            State::Lt | State::Bang => {
                // A start that ended with the text is an unfinished
                // declaration, not text (it must not make its element mixed).
                let pending = std::mem::take(&mut self.pending);
                sink(Event::Begin(Kind::Decl));
                sink(Event::Chunk(&pending));
                sink(Event::End {
                    self_closing: false,
                });
            }
            _ => sink(Event::End {
                self_closing: false,
            }),
        }
        self.state = State::Text;
    }
}

fn has_text(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace())
}

/// Whether a start tag carries `xml:space="preserve"`.
fn preserves_space(tag: &str) -> bool {
    tag.find("xml:space")
        .and_then(|at| {
            let rest = tag[at + "xml:space".len()..].trim_start();
            let rest = rest.strip_prefix('=')?.trim_start();
            let rest = rest.strip_prefix(['"', '\''])?;
            Some(rest.starts_with("preserve"))
        })
        .unwrap_or(false)
}

/// The longest start tag looked at for `xml:space`.
const TAG_SCAN_BYTES: usize = 4096;

struct Frame {
    index: usize,
    text: bool,
    child: bool,
    preserve: bool,
}

/// First pass: which elements are kept as written.
pub(super) struct Analysis {
    scanner: Scanner,
    frames: Vec<Frame>,
    count: usize,
    kept: Vec<u64>,
    kind: Option<Kind>,
    tag: String,
}

impl Analysis {
    pub(super) fn new() -> Self {
        Self {
            scanner: Scanner::new(),
            frames: Vec::new(),
            count: 0,
            kept: Vec::new(),
            kind: None,
            tag: String::new(),
        }
    }

    pub(super) fn feed(&mut self, text: &str) {
        let mut scanner = std::mem::replace(&mut self.scanner, Scanner::new());
        scanner.feed(text, &mut |event| self.event(event));
        self.scanner = scanner;
    }

    /// Ends the pass and returns the bits, one per element in document order.
    pub(super) fn finish(mut self) -> Vec<u64> {
        let mut scanner = std::mem::replace(&mut self.scanner, Scanner::new());
        scanner.finish(&mut |event| self.event(event));
        while let Some(frame) = self.frames.pop() {
            self.keep(&frame);
        }
        self.kept
    }

    fn keep(&mut self, frame: &Frame) {
        if frame.text || !frame.child || frame.preserve {
            let (word, bit) = (frame.index / 64, frame.index % 64);
            if self.kept.len() <= word {
                self.kept.resize(word + 1, 0);
            }
            self.kept[word] |= 1 << bit;
        }
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Text(text) => {
                if has_text(text)
                    && let Some(top) = self.frames.last_mut()
                {
                    top.text = true;
                }
            }
            Event::Begin(kind) => {
                self.kind = Some(kind);
                self.tag.clear();
                match kind {
                    Kind::StartTag => {
                        if let Some(top) = self.frames.last_mut() {
                            top.child = true;
                        }
                        self.frames.push(Frame {
                            index: self.count,
                            text: false,
                            child: false,
                            preserve: false,
                        });
                        self.count += 1;
                    }
                    Kind::Comment | Kind::Pi | Kind::Decl => {
                        if let Some(top) = self.frames.last_mut() {
                            top.child = true;
                        }
                    }
                    Kind::Cdata => {
                        if let Some(top) = self.frames.last_mut() {
                            top.text = true;
                        }
                    }
                    Kind::EndTag => {}
                }
            }
            Event::Chunk(chunk) => {
                if self.kind == Some(Kind::StartTag) && self.tag.len() < TAG_SCAN_BYTES {
                    self.tag.push_str(chunk);
                }
            }
            Event::End { self_closing } => match self.kind {
                Some(Kind::StartTag) => {
                    let preserve = preserves_space(&self.tag);
                    if let Some(top) = self.frames.last_mut() {
                        top.preserve = preserve;
                    }
                    if self_closing && let Some(frame) = self.frames.pop() {
                        self.keep(&frame);
                    }
                }
                Some(Kind::EndTag) => {
                    if let Some(frame) = self.frames.pop() {
                        self.keep(&frame);
                    }
                }
                _ => {}
            },
        }
    }
}

/// Second pass: writes the text.
pub(super) struct Printer {
    scanner: Scanner,
    kept: Vec<u64>,
    count: usize,
    depth: usize,
    /// While set, everything is written as it is, up to the end tag that
    /// brings the depth below this value.
    verbatim_from: Option<usize>,
    kind: Option<Kind>,
    element: usize,
    text_open: bool,
    /// White space inside text, written once more text follows.
    spaces: String,
    started: bool,
}

impl Printer {
    pub(super) fn new(kept: Vec<u64>) -> Self {
        Self {
            scanner: Scanner::new(),
            kept,
            count: 0,
            depth: 0,
            verbatim_from: None,
            kind: None,
            element: 0,
            text_open: false,
            spaces: String::new(),
            started: false,
        }
    }

    pub(super) fn feed(&mut self, text: &str, out: &mut String) {
        let mut scanner = std::mem::replace(&mut self.scanner, Scanner::new());
        scanner.feed(text, &mut |event| self.event(event, out));
        self.scanner = scanner;
    }

    pub(super) fn finish(&mut self, out: &mut String) {
        let mut scanner = std::mem::replace(&mut self.scanner, Scanner::new());
        scanner.finish(&mut |event| self.event(event, out));
        if self.started {
            out.push('\n');
        }
    }

    fn lead(&mut self, out: &mut String) {
        if self.started {
            out.push('\n');
            for _ in 0..self.depth.min(MAX_INDENT_LEVELS) * INDENT_WIDTH {
                out.push(' ');
            }
        }
    }

    fn is_kept(&self, element: usize) -> bool {
        self.kept
            .get(element / 64)
            .is_some_and(|word| (word >> (element % 64)) & 1 == 1)
    }

    fn event(&mut self, event: Event<'_>, out: &mut String) {
        match event {
            Event::Text(text) => {
                if self.verbatim_from.is_some() {
                    out.push_str(text);
                    self.started = true;
                } else {
                    for c in text.chars() {
                        if !c.is_whitespace() {
                            if !self.text_open {
                                self.lead(out);
                                self.text_open = true;
                            }
                            out.push_str(&self.spaces);
                            self.spaces.clear();
                            out.push(c);
                            self.started = true;
                        } else if self.text_open {
                            self.spaces.push(c);
                        }
                    }
                }
            }
            Event::Begin(kind) => {
                self.kind = Some(kind);
                self.text_open = false;
                self.spaces.clear();
                let free = self.verbatim_from.is_none();
                match kind {
                    Kind::StartTag => {
                        self.element = self.count;
                        self.count += 1;
                        if free {
                            self.lead(out);
                        }
                    }
                    Kind::EndTag => {
                        if free {
                            self.depth = self.depth.saturating_sub(1);
                            self.lead(out);
                        }
                    }
                    _ => {
                        if free {
                            self.lead(out);
                        }
                    }
                }
            }
            Event::Chunk(chunk) => {
                out.push_str(chunk);
                self.started = true;
            }
            Event::End { self_closing } => match self.kind {
                Some(Kind::StartTag) if !self_closing => {
                    self.depth = self.depth.saturating_add(1);
                    if self.verbatim_from.is_none() && self.is_kept(self.element) {
                        self.verbatim_from = Some(self.depth);
                    }
                }
                Some(Kind::EndTag) => {
                    if let Some(from) = self.verbatim_from {
                        self.depth = self.depth.saturating_sub(1);
                        if self.depth < from {
                            self.verbatim_from = None;
                        }
                    }
                }
                _ => {}
            },
        }
    }
}
