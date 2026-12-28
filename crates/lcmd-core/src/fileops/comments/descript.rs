//! The `descript.ion` format: one text file per folder with one line per
//! commented file, as 4DOS, Total Commander, FAR and Double Commander keep
//! file comments.
//!
//! * A line is `name comment`; a name with white space is quoted
//!   (`"my file.txt" comment`).
//! * A comment of several lines is written on one line with its line breaks
//!   as the two characters `\n` (a backslash as `\\`) and the two bytes
//!   `0x04 0xC2` after the text. A line without those bytes is taken as it is.
//! * Old files are in an 8-bit code page; new ones are UTF-8 with a byte order
//!   mark and CRLF line ends. A file is decoded as UTF-8 (a byte order mark, or
//!   no invalid sequence) or else with the configured legacy code page.
//! * Lines this module does not understand, and entries it does not change,
//!   stay as they are, in their order.
//!
//! The file is untrusted input: parsing never fails and never panics, whatever
//! the bytes are.

use std::collections::HashMap;

use crate::code_page::CodePage;

/// The name of the file, in lower case (matched case-insensitively).
pub const FILE_NAME: &str = "descript.ion";

/// The largest file read; a bigger one is ignored.
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// The longest comment kept, in characters; a longer one is cut.
pub const MAX_COMMENT_CHARS: usize = 32 * 1024;

/// The bytes ending a line whose comment has several lines.
const MULTILINE_MARK: [u8; 2] = [0x04, 0xC2];

const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Whether `name` is the name of a comment file (`descript.ion` in any case).
#[must_use]
pub fn is_file_name(name: &str) -> bool {
    name.eq_ignore_ascii_case(FILE_NAME)
}

/// Why a name cannot be written to the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    /// The format cannot say it: empty, with a double quote, or with a line
    /// break or another control character.
    #[error("the name cannot be written to a descript.ion file")]
    Unsupported,
}

/// A comment as it is stored: line breaks as `\n`, control characters gone,
/// no white space around it, cut at [`MAX_COMMENT_CHARS`]. Empty means none.
#[must_use]
pub fn normalize(comment: &str) -> String {
    let mut text = String::new();
    let mut characters = comment.chars().take(MAX_COMMENT_CHARS * 2).peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' => {
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                text.push('\n');
            }
            '\n' | '\u{2028}' | '\u{2029}' => text.push('\n'),
            '\t' => text.push(' '),
            other if other.is_control() => {}
            other => text.push(other),
        }
    }
    let cut: String = text.trim().chars().take(MAX_COMMENT_CHARS).collect();
    cut.trim_end().to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Line {
    /// `name comment`; the comment may be empty (a name alone).
    Entry { name: String, comment: String },
    /// Anything else: kept as it is.
    Other(String),
}

/// The lines of a `descript.ion` file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DescriptIon {
    lines: Vec<Line>,
}

impl DescriptIon {
    /// Reads a file's bytes; `legacy` decodes them when they are not UTF-8.
    #[must_use]
    pub fn parse(bytes: &[u8], legacy: CodePage) -> Self {
        let (bytes, has_bom) = match bytes.strip_prefix(&BOM) {
            Some(rest) => (rest, true),
            None => (bytes, false),
        };
        let pieces: Vec<(&[u8], bool)> = split_lines(bytes);
        let utf8 = pieces
            .iter()
            .all(|(piece, _)| std::str::from_utf8(piece).is_ok());
        let decode = |piece: &[u8]| -> String {
            if utf8 || has_bom {
                String::from_utf8_lossy(piece).into_owned()
            } else {
                legacy.decode_lossy(piece)
            }
        };
        let lines = pieces
            .into_iter()
            .map(|(piece, multiline)| parse_line(&decode(piece), multiline))
            .collect();
        Self { lines }
    }

    /// The file as lcmd writes it: UTF-8 with a byte order mark, CRLF.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::from(BOM);
        for line in &self.lines {
            match line {
                Line::Entry { name, comment } => {
                    let text = encode_name(name);
                    bytes.extend_from_slice(text.as_bytes());
                    if !comment.is_empty() {
                        bytes.push(b' ');
                        if comment.contains('\n') {
                            bytes.extend_from_slice(escape(comment).as_bytes());
                            bytes.extend_from_slice(&MULTILINE_MARK);
                        } else {
                            bytes.extend_from_slice(comment.as_bytes());
                        }
                    }
                }
                Line::Other(text) => bytes.extend_from_slice(text.as_bytes()),
            }
            bytes.extend_from_slice(b"\r\n");
        }
        bytes
    }

    /// Whether the file holds nothing worth keeping: no comment and no line
    /// of another program.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|line| match line {
            Line::Entry { comment, .. } => comment.is_empty(),
            Line::Other(text) => text.trim().is_empty(),
        })
    }

    /// The comment of `name`: the entry with exactly that name, else one with
    /// the same name in other case (files from DOS and Windows).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.get_among(name, &|_| false)
    }

    /// [`DescriptIon::get`] where `taken` says which names exist as files of
    /// the folder: an entry of other case is not used for `name` when its own
    /// name is such a file (on a file system that tells `A.txt` from `a.txt`
    /// the entry belongs to `A.txt`).
    #[must_use]
    pub fn get_among(&self, name: &str, taken: &dyn Fn(&str) -> bool) -> Option<&str> {
        let matched = self.matching(name, taken);
        matched.first().and_then(|&at| match &self.lines[at] {
            Line::Entry { comment, .. } if !comment.is_empty() => Some(comment.as_str()),
            _ => None,
        })
    }

    /// Whether finding or setting `name` depends on which files exist: there
    /// is no entry with exactly that name, but there are entries of other
    /// case.
    #[must_use]
    pub fn needs_siblings(&self, name: &str) -> bool {
        let folded = name.to_lowercase();
        let mut other_case = false;
        for line in &self.lines {
            if let Line::Entry { name: found, .. } = line {
                if found == name {
                    return false;
                }
                other_case |= found.to_lowercase() == folded;
            }
        }
        other_case
    }

    /// Every commented name with its comment, in file order. A name that
    /// appears twice gives its first comment.
    #[must_use]
    pub fn comments(&self) -> Vec<(&str, &str)> {
        let mut seen = std::collections::HashSet::new();
        self.lines
            .iter()
            .filter_map(|line| match line {
                Line::Entry { name, comment } if !comment.is_empty() => seen
                    .insert(name.as_str())
                    .then_some((name.as_str(), comment.as_str())),
                _ => None,
            })
            .collect()
    }

    /// The comments as a lookup table.
    #[must_use]
    pub fn to_folder_comments(&self) -> super::FolderComments {
        super::FolderComments::from_pairs(
            self.comments()
                .into_iter()
                .map(|(name, comment)| (name.to_owned(), comment.to_owned())),
        )
    }

    /// The lines of `name`: those with exactly that name, else those with the
    /// name in other case whose name is not `taken` by a file.
    fn matching(&self, name: &str, taken: &dyn Fn(&str) -> bool) -> Vec<usize> {
        let exact: Vec<usize> = self
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| matches!(line, Line::Entry { name: found, .. } if found == name))
            .map(|(at, _)| at)
            .collect();
        if !exact.is_empty() {
            return exact;
        }
        let folded = name.to_lowercase();
        self.lines
            .iter()
            .enumerate()
            .filter(|(_, line)| {
                matches!(line, Line::Entry { name: found, .. }
                    if found.to_lowercase() == folded && !taken(found))
            })
            .map(|(at, _)| at)
            .collect()
    }

    /// Sets (`Some`) or clears (`None` or an empty text) the comment of
    /// `name`. A new entry goes at the end.
    ///
    /// # Errors
    ///
    /// [`NameError::Unsupported`] for a name the format cannot hold; nothing
    /// changes then.
    pub fn set(&mut self, name: &str, comment: Option<&str>) -> Result<(), NameError> {
        self.set_among(name, comment, &|_| false)
    }

    /// [`DescriptIon::set`] where `taken` says which names exist as files of
    /// the folder (see [`DescriptIon::get_among`]): the entry of another
    /// file that differs only in case is left alone and a new entry is made.
    ///
    /// # Errors
    ///
    /// [`NameError::Unsupported`] for a name the format cannot hold; nothing
    /// changes then.
    pub fn set_among(
        &mut self,
        name: &str,
        comment: Option<&str>,
        taken: &dyn Fn(&str) -> bool,
    ) -> Result<(), NameError> {
        if !name_supported(name) {
            return Err(NameError::Unsupported);
        }
        let comment = comment.map(normalize).unwrap_or_default();
        let matched = self.matching(name, taken);
        if comment.is_empty() {
            let mut at = 0;
            self.lines.retain(|_| {
                let keep = !matched.contains(&at);
                at += 1;
                keep
            });
            return Ok(());
        }
        if let Some((&first, others)) = matched.split_first() {
            if let Line::Entry { comment: slot, .. } = &mut self.lines[first] {
                *slot = comment;
            }
            let mut at = 0;
            self.lines.retain(|_| {
                let keep = !others.contains(&at);
                at += 1;
                keep
            });
        } else {
            self.lines.push(Line::Entry {
                name: name.to_owned(),
                comment,
            });
        }
        Ok(())
    }
}

/// Whether the format can hold the name.
#[must_use]
pub fn name_supported(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('"')
        && !name
            .chars()
            .any(|character| character.is_control() || matches!(character, '\u{2028}' | '\u{2029}'))
        && name.trim() == name
}

/// A file's bytes split into lines, each with whether it ends with the mark of
/// a multi-line comment (removed). A last line without a line end counts; the
/// empty text after the final line end does not.
fn split_lines(bytes: &[u8]) -> Vec<(&[u8], bool)> {
    let mut lines: Vec<&[u8]> = bytes.split(|&byte| byte == b'\n').collect();
    if lines.last().is_some_and(|last| last.is_empty()) {
        lines.pop();
    }
    lines
        .into_iter()
        .map(|line| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            match line.strip_suffix(&MULTILINE_MARK) {
                Some(text) => (text, true),
                None => (line, false),
            }
        })
        .collect()
}

fn parse_line(text: &str, multiline: bool) -> Line {
    let (name, rest) = if let Some(quoted) = text.strip_prefix('"') {
        let Some((name, rest)) = quoted.split_once('"') else {
            return Line::Other(text.to_owned());
        };
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            return Line::Other(text.to_owned());
        }
        (name, rest)
    } else {
        match text.find([' ', '\t']) {
            Some(at) => (&text[..at], &text[at..]),
            None => (text, ""),
        }
    };
    if !name_supported(name) {
        return Line::Other(text.to_owned());
    }
    let rest = rest.trim_matches([' ', '\t']);
    let comment = if multiline {
        normalize(&unescape(rest))
    } else {
        normalize_single(rest)
    };
    Line::Entry {
        name: name.to_owned(),
        comment,
    }
}

/// A one-line comment as read: control characters gone, no white space around.
fn normalize_single(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|character| if character == '\t' { ' ' } else { character })
        .filter(|character| !character.is_control())
        .collect();
    cleaned.trim().chars().take(MAX_COMMENT_CHARS).collect()
}

fn encode_name(name: &str) -> String {
    if name.contains(char::is_whitespace) {
        format!("\"{name}\"")
    } else {
        name.to_owned()
    }
}

fn escape(comment: &str) -> String {
    let mut text = String::with_capacity(comment.len() + 4);
    for character in comment.chars() {
        match character {
            '\\' => text.push_str("\\\\"),
            '\n' => text.push_str("\\n"),
            other => text.push(other),
        }
    }
    text
}

fn unescape(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            result.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => result.push('\n'),
            Some('\\') | None => result.push('\\'),
            Some(other) => {
                result.push('\\');
                result.push(other);
            }
        }
    }
    result
}

/// Case-folded lookup of names, used by [`super::FolderComments`].
pub(super) fn fold(name: &str) -> String {
    name.to_lowercase()
}

/// Builds `exact` and `folded` indexes of names; the first of equal names wins.
pub(super) fn index(
    pairs: impl IntoIterator<Item = (String, String)>,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut exact = HashMap::new();
    let mut folded = HashMap::new();
    for (name, comment) in pairs {
        folded.entry(fold(&name)).or_insert_with(|| comment.clone());
        exact.entry(name).or_insert(comment);
    }
    (exact, folded)
}
