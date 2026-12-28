//! The LVM2 text metadata format (the grammar of `lvm.conf(5)`): nested
//! sections `name { … }` of settings `key = value`, where a value is a
//! string (`"…"` or `'…'`, with `\` escapes), an integer, a decimal number
//! or an array `[v, v, …]` (commas optional, as lvm2 reads it); `#`
//! starts a comment that runs to the end of the line.
//!
//! The text is hostile input: it is parsed only up to [`MAX_TEXT`] bytes,
//! [`MAX_DEPTH`] nested sections or arrays and [`MAX_VALUES`] names and
//! values in all, and every failure is an error, never a panic.
use super::super::{DiskError, invalid};

/// Most bytes of metadata text parsed.
pub const MAX_TEXT: usize = 1 << 20;
/// Most sections and arrays nested in one another.
pub const MAX_DEPTH: usize = 64;
/// Most names and values (sections, settings, array elements) in one text.
pub const MAX_VALUES: usize = 100_000;

/// Refused: text that does not follow the grammar.
pub const DAMAGED_TEXT: &str = crate::n_!("the LVM2 metadata text is damaged");
/// Refused: text past the limits.
pub const TOO_LARGE: &str = crate::n_!("the LVM2 metadata is too large");

/// A value of a setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Int(i64),
    /// A decimal number, as written (LVM metadata has none that matter).
    Number(String),
    Str(String),
    Array(Vec<Value>),
}

impl Value {
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(values) => Some(values),
            _ => None,
        }
    }
}

/// A section or a setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Section(Section),
    Value(Value),
}

/// The settings and subsections of a section, in the order of the text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Section {
    pub entries: Vec<(String, Node)>,
}

impl Section {
    /// The first setting named `key`.
    pub fn value(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find_map(|(name, node)| match node {
            Node::Value(value) if name == key => Some(value),
            _ => None,
        })
    }

    /// The first subsection named `key`.
    pub fn section(&self, key: &str) -> Option<&Section> {
        self.entries.iter().find_map(|(name, node)| match node {
            Node::Section(section) if name == key => Some(section),
            _ => None,
        })
    }

    /// The subsections, with their names.
    pub fn sections(&self) -> impl Iterator<Item = (&str, &Section)> {
        self.entries.iter().filter_map(|(name, node)| match node {
            Node::Section(section) => Some((name.as_str(), section)),
            Node::Value(_) => None,
        })
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.value(key).and_then(Value::as_int)
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        self.value(key).and_then(Value::as_str)
    }

    /// The strings of the array `key` (other elements left out).
    pub fn strings(&self, key: &str) -> Vec<&str> {
        self.value(key)
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }
}

/// Parses `text` (up to its first NUL) into its top-level section.
pub fn parse(text: &[u8]) -> Result<Section, DiskError> {
    let end = text
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(text.len());
    if end > MAX_TEXT {
        return Err(invalid(TOO_LARGE));
    }
    let mut parser = Parser {
        text: &text[..end],
        at: 0,
        values: 0,
    };
    let section = parser.section(0, false)?;
    Ok(section)
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    values: usize,
}

fn damaged() -> DiskError {
    invalid(DAMAGED_TEXT)
}

/// Bytes that may appear in a name.
fn is_name_byte(byte: u8) -> bool {
    !byte.is_ascii_whitespace() && !b"{}[]=,#\"'".contains(&byte) && (0x20..0x7F).contains(&byte)
}

impl Parser<'_> {
    fn count(&mut self) -> Result<(), DiskError> {
        self.values += 1;
        if self.values > MAX_VALUES {
            return Err(invalid(TOO_LARGE));
        }
        Ok(())
    }

    /// Skips white space and comments; the next byte, if any.
    fn peek(&mut self) -> Option<u8> {
        while let Some(&byte) = self.text.get(self.at) {
            if byte == b'#' {
                while self.text.get(self.at).is_some_and(|byte| *byte != b'\n') {
                    self.at += 1;
                }
            } else if byte.is_ascii_whitespace() {
                self.at += 1;
            } else {
                return Some(byte);
            }
        }
        None
    }

    /// The entries up to the closing brace (`nested`) or the end of the text.
    fn section(&mut self, depth: usize, nested: bool) -> Result<Section, DiskError> {
        if depth > MAX_DEPTH {
            return Err(invalid(TOO_LARGE));
        }
        let mut section = Section::default();
        loop {
            match self.peek() {
                None if nested => return Err(damaged()),
                None => return Ok(section),
                Some(b'}') if nested => {
                    self.at += 1;
                    return Ok(section);
                }
                Some(_) => {}
            }
            let name = self.name()?;
            self.count()?;
            match self.peek() {
                Some(b'{') => {
                    self.at += 1;
                    let inner = self.section(depth + 1, true)?;
                    section.entries.push((name, Node::Section(inner)));
                }
                Some(b'=') => {
                    self.at += 1;
                    let value = self.value(depth + 1)?;
                    section.entries.push((name, Node::Value(value)));
                }
                _ => return Err(damaged()),
            }
        }
    }

    fn name(&mut self) -> Result<String, DiskError> {
        self.peek();
        let start = self.at;
        while self.text.get(self.at).copied().is_some_and(is_name_byte) {
            self.at += 1;
        }
        if self.at == start {
            return Err(damaged());
        }
        // Name bytes are printable ASCII.
        Ok(String::from_utf8_lossy(&self.text[start..self.at]).into_owned())
    }

    fn value(&mut self, depth: usize) -> Result<Value, DiskError> {
        if depth > MAX_DEPTH {
            return Err(invalid(TOO_LARGE));
        }
        self.count()?;
        match self.peek().ok_or_else(damaged)? {
            b'[' => {
                self.at += 1;
                let mut values = Vec::new();
                if self.peek() == Some(b']') {
                    self.at += 1;
                    return Ok(Value::Array(values));
                }
                // Commas between elements are optional (as for lvm2).
                loop {
                    values.push(self.value(depth + 1)?);
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            return Ok(Value::Array(values));
                        }
                        Some(_) => {}
                        None => return Err(damaged()),
                    }
                }
            }
            quote @ (b'"' | b'\'') => self.string(quote).map(Value::Str),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(damaged()),
        }
    }

    fn string(&mut self, quote: u8) -> Result<String, DiskError> {
        self.at += 1;
        let mut bytes = Vec::new();
        loop {
            let byte = *self.text.get(self.at).ok_or_else(damaged)?;
            self.at += 1;
            if byte == quote {
                break;
            }
            if byte == b'\\' {
                let escaped = *self.text.get(self.at).ok_or_else(damaged)?;
                self.at += 1;
                bytes.push(escaped);
            } else {
                bytes.push(byte);
            }
        }
        String::from_utf8(bytes).map_err(|_| damaged())
    }

    fn number(&mut self) -> Result<Value, DiskError> {
        let start = self.at;
        if self.text.get(self.at) == Some(&b'-') {
            self.at += 1;
        }
        let digits = self.at;
        while self.text.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        if self.at == digits {
            return Err(damaged());
        }
        if self.text.get(self.at) == Some(&b'.') {
            self.at += 1;
            while self.text.get(self.at).is_some_and(u8::is_ascii_digit) {
                self.at += 1;
            }
            let text = String::from_utf8_lossy(&self.text[start..self.at]).into_owned();
            return Ok(Value::Number(text));
        }
        // ASCII digits with an optional sign.
        std::str::from_utf8(&self.text[start..self.at])
            .ok()
            .and_then(|text| text.parse().ok())
            .map(Value::Int)
            .ok_or_else(damaged)
    }
}
