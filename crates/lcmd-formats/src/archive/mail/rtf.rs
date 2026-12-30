//! Texts as Outlook keeps them in RTF: the compression (MS-OXRTFCP), the web page or
//! plain text that such an RTF often only wraps (MS-OXRTFEX), and the text of one that
//! was written as RTF.
//!
//! Everything is read in one pass, byte by byte, with fixed memory: groups inside each
//! other are a stack of at most [`MAX_GROUPS`]. What is unknown or damaged is skipped.

use std::collections::HashMap;
use std::io::{self, BufReader, Read};

use super::compound::u32_at;
use crate::charset::{Charset, CharsetDecoder};

/// Groups inside each other whose settings are kept; deeper ones share those of the
/// last.
const MAX_GROUPS: usize = 500;
/// The most fonts whose character set is remembered.
const MAX_FONTS: usize = 4096;
/// The longest name of a control word.
const MAX_WORD: usize = 32;
/// How much is written before a read returns.
const PIECE: usize = 16 * 1024;
/// How much of an RTF is looked at to see what it wraps.
pub(super) const HEAD: usize = 4096;

/// What the dictionary of the decompressor starts with.
const DICTIONARY: &[u8] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \
\\fmodern \\fscript \\fdecor MS Sans SerifSymbolArialTimes New RomanCourier{\\colortbl\\red0\\green0\\blue0\
\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";
const DICTIONARY_SIZE: usize = 4096;

/// Decompresses the property `PidTagRtfCompressed`. Gives at most 17 bytes for two.
pub(super) struct Decompressor<R> {
    input: BufReader<io::Take<R>>,
    /// `None`: stored without compression.
    dictionary: Option<Box<[u8; DICTIONARY_SIZE]>>,
    /// Where the next byte goes in the dictionary.
    at: usize,
    out: Vec<u8>,
    given: usize,
    ended: bool,
}

impl<R: Read> Decompressor<R> {
    /// `None` when `input` does not start like a compressed RTF.
    pub(super) fn new(mut input: R) -> io::Result<Option<Self>> {
        let mut header = Vec::with_capacity(16);
        (&mut input).take(16).read_to_end(&mut header)?;
        if header.len() < 16 {
            return Ok(None);
        }
        let (dictionary, size) = match &header[8..12] {
            b"LZFu" => {
                let mut dictionary = Box::new([b' '; DICTIONARY_SIZE]);
                dictionary[..DICTIONARY.len()].copy_from_slice(DICTIONARY);
                // Counted from behind its own field.
                (Some(dictionary), u32_at(&header, 0).saturating_sub(12))
            }
            b"MELA" => (None, u32_at(&header, 4)),
            _ => return Ok(None),
        };
        Ok(Some(Self {
            input: BufReader::new(input.take(u64::from(size))),
            dictionary,
            at: DICTIONARY.len(),
            out: Vec::new(),
            given: 0,
            ended: false,
        }))
    }

    fn byte(&mut self) -> io::Result<Option<u8>> {
        next_byte(&mut self.input)
    }

    /// Decompresses up to eight pieces.
    fn run(&mut self) -> io::Result<()> {
        let Some(control) = self.byte()? else {
            self.ended = true;
            return Ok(());
        };
        for bit in 0..8 {
            let Some(first) = self.byte()? else {
                self.ended = true;
                return Ok(());
            };
            if control & (1 << bit) == 0 {
                self.put(first);
                continue;
            }
            let Some(second) = self.byte()? else {
                self.ended = true;
                return Ok(());
            };
            let from = usize::from(first) << 4 | usize::from(second >> 4);
            // A piece that starts where the next byte goes is the end.
            if from == self.at {
                self.ended = true;
                return Ok(());
            }
            for offset in 0..usize::from(second & 0xF) + 2 {
                let byte = self
                    .dictionary
                    .as_ref()
                    .map_or(0, |known| known[(from + offset) % DICTIONARY_SIZE]);
                self.put(byte);
            }
        }
        Ok(())
    }

    fn put(&mut self, byte: u8) {
        self.out.push(byte);
        if let Some(dictionary) = &mut self.dictionary {
            dictionary[self.at] = byte;
            self.at = (self.at + 1) % DICTIONARY_SIZE;
        }
    }
}

impl<R: Read> Read for Decompressor<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.dictionary.is_none() {
            return self.input.read(buffer);
        }
        if self.given == self.out.len() {
            self.out.clear();
            self.given = 0;
            while !self.ended && self.out.len() < PIECE {
                self.run()?;
            }
        }
        Ok(give(&self.out, &mut self.given, buffer))
    }
}

fn next_byte(input: &mut impl io::BufRead) -> io::Result<Option<u8>> {
    let byte = input.fill_buf()?.first().copied();
    if byte.is_some() {
        input.consume(1);
    }
    Ok(byte)
}

/// Copies what is in `from` after `given` bytes.
pub(super) fn give(from: &[u8], given: &mut usize, to: &mut [u8]) -> usize {
    let rest = &from[*given..];
    let count = rest.len().min(to.len());
    to[..count].copy_from_slice(&rest[..count]);
    *given += count;
    count
}

/// What an RTF is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wraps {
    /// A web page is inside.
    Html,
    /// A plain text is inside.
    Text,
    Nothing,
}

impl Wraps {
    /// By the start of the RTF: it is said before the table of fonts.
    pub(super) fn of(head: &[u8]) -> Self {
        let end = memchr::memmem::find(head, b"\\fonttbl").unwrap_or(head.len());
        let has = |word: &[u8]| memchr::memmem::find(&head[..end], word).is_some();
        if has(b"\\fromhtml1") {
            Self::Html
        } else if has(b"\\fromtext") {
            Self::Text
        } else {
            Self::Nothing
        }
    }
}

/// The settings that end with a group.
#[derive(Clone, Copy)]
struct Group {
    /// Nothing in it is text.
    skipped: bool,
    /// The table of fonts.
    fonts: bool,
    /// A piece of the wrapped web page itself.
    tag: bool,
    /// Between `\htmlrtf` and `\htmlrtf0`: only for programs that show the RTF.
    only_rtf: bool,
    font: i32,
    /// How many characters stand after `\u` for programs that do not know it.
    fallback: usize,
}

/// The web page or the text in an RTF, in UTF-8.
pub(super) struct RtfReader<R> {
    input: BufReader<R>,
    /// Read, but not used yet.
    back: Option<u8>,
    html: bool,
    /// The current group last.
    groups: Vec<Group>,
    /// Groups inside the last of `groups`.
    deeper: u64,
    /// After `{`, and after `{\*`.
    opened: bool,
    starred: bool,
    page: Option<Charset>,
    default_font: i32,
    fonts: HashMap<i32, Option<Charset>>,
    /// Characters still to be left out after `\u`.
    left_out: usize,
    /// The first half of a character of two UTF-16 units.
    high: Option<u16>,
    /// Bytes of text in one character set, and what decodes them.
    raw: Vec<u8>,
    decoder: Option<(Charset, CharsetDecoder)>,
    out: String,
    given: usize,
    ended: bool,
}

enum Token {
    Open,
    Close,
    Word(String, Option<i32>),
    /// `\` and a character that is no letter.
    Symbol(u8),
    /// A byte of text, and whether it was written as `\'xx`.
    Byte(u8),
    End,
}

impl<R: Read> RtfReader<R> {
    pub(super) fn new(input: R, html: bool) -> Self {
        Self {
            input: BufReader::new(input),
            back: None,
            html,
            groups: vec![Group {
                skipped: false,
                fonts: false,
                tag: false,
                only_rtf: false,
                font: 0,
                fallback: 1,
            }],
            deeper: 0,
            opened: false,
            starred: false,
            page: None,
            default_font: 0,
            fonts: HashMap::new(),
            left_out: 0,
            high: None,
            raw: Vec::new(),
            decoder: None,
            out: String::new(),
            given: 0,
            ended: false,
        }
    }

    fn byte(&mut self) -> io::Result<Option<u8>> {
        match self.back.take() {
            Some(byte) => Ok(Some(byte)),
            None => next_byte(&mut self.input),
        }
    }

    fn token(&mut self) -> io::Result<Token> {
        loop {
            return Ok(match self.byte()? {
                None => Token::End,
                Some(b'{') => Token::Open,
                Some(b'}') => Token::Close,
                Some(b'\r' | b'\n' | 0) => continue,
                Some(b'\\') => match self.byte()? {
                    None => Token::End,
                    Some(byte) if byte.is_ascii_alphabetic() => self.word(byte)?,
                    Some(b'\'') => {
                        let mut value = 0;
                        for _ in 0..2 {
                            let digit = self.byte()?;
                            let Some(number) = digit
                                .and_then(|digit| char::from(digit).to_digit(16))
                                .and_then(|digit| u8::try_from(digit).ok())
                            else {
                                self.back = digit;
                                break;
                            };
                            value = value << 4 | number;
                        }
                        Token::Byte(value)
                    }
                    Some(byte @ (b'\\' | b'{' | b'}')) => Token::Byte(byte),
                    Some(byte) => Token::Symbol(byte),
                },
                Some(byte) => Token::Byte(byte),
            });
        }
    }

    fn word(&mut self, first: u8) -> io::Result<Token> {
        let mut word = String::from(char::from(first));
        let mut next = self.byte()?;
        while let Some(byte) = next.filter(u8::is_ascii_alphabetic) {
            if word.len() < MAX_WORD {
                word.push(char::from(byte));
            }
            next = self.byte()?;
        }
        let negative = next == Some(b'-');
        if negative {
            next = self.byte()?;
        }
        let mut number: Option<i32> = None;
        while let Some(byte) = next.filter(u8::is_ascii_digit) {
            let digit = i32::from(byte - b'0');
            number = Some(number.unwrap_or(0).saturating_mul(10).saturating_add(digit));
            next = self.byte()?;
        }
        // A space ends the word and is a part of it.
        if next != Some(b' ') {
            self.back = next;
        }
        Ok(Token::Word(
            word,
            number.map(|number| if negative { -number } else { number }),
        ))
    }

    fn group(&mut self) -> &mut Group {
        // The first one is never taken away.
        let last = self.groups.len() - 1;
        &mut self.groups[last]
    }

    /// Whether what comes now is text of the message.
    fn is_shown(&mut self) -> bool {
        let group = self.group();
        !group.skipped && !group.fonts && !group.only_rtf
    }

    /// Handles the next token.
    fn step(&mut self) -> io::Result<()> {
        let token = self.token()?;
        let opened = std::mem::take(&mut self.opened);
        let starred = std::mem::take(&mut self.starred);
        match token {
            Token::End => {
                self.flush();
                self.ended = true;
            }
            Token::Open => {
                self.flush();
                self.left_out = 0;
                self.opened = true;
                if self.groups.len() < MAX_GROUPS {
                    let group = *self.group();
                    self.groups.push(group);
                } else {
                    self.deeper += 1;
                }
            }
            Token::Close => {
                self.flush();
                self.left_out = 0;
                if self.deeper > 0 {
                    self.deeper -= 1;
                } else if self.groups.len() > 1 {
                    self.groups.pop();
                }
            }
            Token::Byte(byte) => {
                if self.left_out > 0 {
                    self.left_out -= 1;
                } else if self.is_shown() {
                    self.text(byte);
                }
            }
            Token::Symbol(symbol) => self.symbol(symbol, opened),
            Token::Word(word, number) => self.control(&word, number, opened, starred)?,
        }
        Ok(())
    }

    /// The character set of text here.
    fn charset(&mut self) -> Charset {
        let group = *self.group();
        let of_font = if group.tag {
            None
        } else {
            self.fonts.get(&group.font).copied().flatten()
        };
        of_font.or(self.page).unwrap_or(Charset::Guess)
    }

    fn text(&mut self, byte: u8) {
        self.high = None;
        self.raw.push(byte);
        if self.raw.len() >= PIECE {
            self.decode();
        }
    }

    /// Decodes the bytes read so far; a character may go on after them.
    fn decode(&mut self) {
        if self.raw.is_empty() {
            return;
        }
        let charset = self.charset();
        let decoder = match &mut self.decoder {
            Some((known, decoder)) if *known == charset => decoder,
            other => {
                if let Some((_, mut before)) = other.take() {
                    before.finish(&mut self.out);
                }
                &mut other.insert((charset, CharsetDecoder::new(charset))).1
            }
        };
        decoder.feed(&self.raw, &mut self.out);
        self.raw.clear();
    }

    /// The end of a run of text.
    fn flush(&mut self) {
        self.decode();
        if let Some((_, mut decoder)) = self.decoder.take() {
            decoder.finish(&mut self.out);
        }
    }

    fn put(&mut self, text: &str) {
        self.flush();
        if self.is_shown() {
            self.out.push_str(text);
        }
    }

    fn symbol(&mut self, symbol: u8, opened: bool) {
        match symbol {
            b'*' => {
                self.opened = opened;
                self.starred = opened;
            }
            _ if self.left_out > 0 => self.left_out -= 1,
            b'~' => self.put("\u{a0}"),
            b'_' => self.put("\u{2011}"),
            b'\r' | b'\n' => self.put("\r\n"),
            b'\t' => self.put("\t"),
            _ => {}
        }
    }

    fn control(
        &mut self,
        word: &str,
        number: Option<i32>,
        opened: bool,
        starred: bool,
    ) -> io::Result<()> {
        self.flush();
        if word == "bin" {
            // Bytes that are no RTF.
            for _ in 0..number.unwrap_or(0) {
                if self.byte()?.is_none() {
                    break;
                }
            }
            return Ok(());
        }
        if starred {
            if self.html && word == "htmltag" {
                self.group().tag = true;
            } else {
                self.group().skipped = true;
            }
            return Ok(());
        }
        match word {
            "fonttbl" if opened => self.group().fonts = true,
            // What is no text of the message itself.
            "colortbl" | "stylesheet" | "info" | "pict" | "filetbl" | "header" | "headerl"
            | "headerr" | "headerf" | "footer" | "footerl" | "footerr" | "footerf"
                if opened =>
            {
                self.group().skipped = true;
            }
            "ansicpg" => {
                self.page = number
                    .and_then(|number| u32::try_from(number).ok())
                    .and_then(Charset::of_code_page);
            }
            "mac" => self.page = Charset::of_code_page(10_000),
            "pc" => self.page = Charset::of_code_page(437),
            "pca" => self.page = Charset::of_code_page(850),
            "deff" => self.default_font = number.unwrap_or(0),
            "f" => self.group().font = number.unwrap_or(0),
            "plain" => self.group().font = self.default_font,
            "fcharset" => self.font_charset(number.unwrap_or(0)),
            "cpg" if self.group().fonts => {
                let page = number
                    .and_then(|number| u32::try_from(number).ok())
                    .and_then(Charset::of_code_page);
                self.set_font(page);
            }
            "htmlrtf" if self.html => self.group().only_rtf = number != Some(0),
            "uc" => {
                self.group().fallback = usize::try_from(number.unwrap_or(1)).unwrap_or(0).min(100);
            }
            "u" => self.unicode(number.unwrap_or(0)),
            _ if self.left_out > 0 => self.left_out -= 1,
            "par" | "line" => self.put("\r\n"),
            "tab" => self.put("\t"),
            "sect" | "page" | "row" if !self.html => self.put("\r\n"),
            "cell" if !self.html => self.put("\t"),
            "lquote" => self.put("‘"),
            "rquote" => self.put("’"),
            "ldblquote" => self.put("“"),
            "rdblquote" => self.put("”"),
            "bullet" => self.put("•"),
            "endash" => self.put("–"),
            "emdash" => self.put("—"),
            "enspace" => self.put("\u{2002}"),
            "emspace" => self.put("\u{2003}"),
            _ => {}
        }
        Ok(())
    }

    /// `\u`: a UTF-16 unit as a signed number.
    fn unicode(&mut self, number: i32) {
        self.left_out = self.group().fallback;
        if !self.is_shown() {
            return;
        }
        let Ok(unit) = u16::try_from(number.rem_euclid(0x1_0000)) else {
            return;
        };
        match (self.high.take(), unit) {
            (_, 0xD800..=0xDBFF) => self.high = Some(unit),
            (Some(high), 0xDC00..=0xDFFF) => {
                self.out
                    .extend(char::decode_utf16([high, unit]).filter_map(Result::ok));
            }
            (_, unit) => self.out.push(
                char::from_u32(u32::from(unit))
                    .filter(|&ch| ch != '\0')
                    .unwrap_or(char::REPLACEMENT_CHARACTER),
            ),
        }
    }

    fn set_font(&mut self, charset: Option<Charset>) {
        let font = self.group().font;
        if self.fonts.len() < MAX_FONTS || self.fonts.contains_key(&font) {
            self.fonts.insert(font, charset);
        }
    }

    /// `\fcharset` in the table of fonts.
    fn font_charset(&mut self, number: i32) {
        if !self.group().fonts {
            return;
        }
        let page = match number {
            0 => 1252,
            77 => 10_000,
            128 => 932,
            129 => 949,
            134 => 936,
            136 => 950,
            161 => 1253,
            162 => 1254,
            163 => 1258,
            177 => 1255,
            178 => 1256,
            186 => 1257,
            204 => 1251,
            222 => 874,
            238 => 1250,
            255 => 437,
            // The default one, symbols, and what is unknown.
            _ => 0,
        };
        self.set_font(Charset::of_code_page(page));
    }
}

impl<R: Read> Read for RtfReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.given == self.out.len() {
            self.out.clear();
            self.given = 0;
            while !self.ended && self.out.len() < PIECE {
                self.step()?;
            }
        }
        Ok(give(self.out.as_bytes(), &mut self.given, buffer))
    }
}
