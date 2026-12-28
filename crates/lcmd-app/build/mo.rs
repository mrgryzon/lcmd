//! A small `.po` to `.mo` compiler (the part of GNU `msgfmt` lcmd needs), so
//! building the translations needs no gettext tools.
//!
//! The file is shared: `crates/lcmd-app/build.rs` includes it with `#[path]`
//! (the build compiles the catalogs into `OUT_DIR`) and `crates/xtask` does the
//! same for `cargo xtask i18n compile`; its tests run as part of the xtask
//! tests. It has no dependencies.
//!
//! Like `msgfmt` it skips fuzzy entries (except the header), untranslated
//! entries and obsolete (`#~`) entries, joins a context to the message with
//! EOT (`\x04`) and plural forms with NUL, and sorts the entries by their
//! original string. The `.mo` has no hash table (size 0), which GNU gettext and
//! `msgunfmt` accept. Checks beyond the syntax (placeholders, format strings)
//! are left to `msgfmt -c --check-format` in `cargo xtask i18n check`.

use std::collections::BTreeMap;
use std::fmt;

/// A syntax error in a `.po` file.
#[derive(Debug, PartialEq, Eq)]
pub struct PoError {
    /// 1-based line number.
    pub line: usize,
    pub message: String,
}

impl fmt::Display for PoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for PoError {}

fn error<T>(line: usize, message: impl Into<String>) -> Result<T, PoError> {
    Err(PoError {
        line,
        message: message.into(),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Context,
    Id,
    Plural,
    Str(usize),
}

/// One entry being read.
#[derive(Default)]
struct Entry {
    line: usize,
    fuzzy: bool,
    context: Option<Vec<u8>>,
    id: Option<Vec<u8>>,
    plural: Option<Vec<u8>>,
    forms: Vec<Vec<u8>>,
}

impl Entry {
    fn field_mut(&mut self, field: Field) -> &mut Vec<u8> {
        match field {
            Field::Context => self.context.get_or_insert_with(Vec::new),
            Field::Id => self.id.get_or_insert_with(Vec::new),
            Field::Plural => self.plural.get_or_insert_with(Vec::new),
            Field::Str(index) => {
                if self.forms.len() <= index {
                    self.forms.resize_with(index + 1, Vec::new);
                }
                &mut self.forms[index]
            }
        }
    }
}

/// Compiles the text of a `.po` file into the bytes of a `.mo` file.
///
/// # Errors
/// A syntax error (with its line) or a duplicate message.
pub fn compile(po: &str) -> Result<Vec<u8>, PoError> {
    let mut messages: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut entry = Entry::default();
    let mut current: Option<Field> = None;
    let mut fuzzy_next = false;
    for (index, raw) in po.lines().enumerate() {
        let number = index + 1;
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            // `#~` is an obsolete entry, `#,` carries flags; the rest is a comment.
            if let Some(flags) = comment.strip_prefix(',')
                && flags.split(',').any(|flag| flag.trim() == "fuzzy")
            {
                fuzzy_next = true;
            }
            continue;
        }
        if line.starts_with('"') {
            let Some(field) = current else {
                return error(number, "a string without a keyword before it");
            };
            let text = parse_string(line, number)?;
            entry.field_mut(field).extend(text);
            continue;
        }
        let (keyword, rest) = match line.find(|c: char| c.is_whitespace() || c == '"') {
            Some(at) => line.split_at(at),
            None => (line, ""),
        };
        let field = match keyword {
            "msgctxt" => Field::Context,
            "msgid" => Field::Id,
            "msgid_plural" => Field::Plural,
            "msgstr" => Field::Str(0),
            _ => match keyword
                .strip_prefix("msgstr[")
                .and_then(|tail| tail.strip_suffix(']'))
                .and_then(|digits| digits.parse::<usize>().ok())
            {
                Some(form) if form < 64 => Field::Str(form),
                _ => return error(number, format!("unknown keyword `{keyword}`")),
            },
        };
        // A msgctxt or msgid after the previous entry's msgid starts the next entry.
        let starts_entry = matches!(field, Field::Context | Field::Id) && entry.id.is_some();
        if starts_entry {
            finish(std::mem::take(&mut entry), &mut messages)?;
        }
        if entry.id.is_none() && entry.context.is_none() {
            entry.line = number;
            entry.fuzzy = std::mem::take(&mut fuzzy_next);
        }
        if field == Field::Plural && entry.id.is_none() {
            return error(number, "msgid_plural without msgid");
        }
        if matches!(field, Field::Str(_)) && entry.id.is_none() {
            return error(number, "msgstr without msgid");
        }
        let text = parse_string(rest.trim_start(), number)?;
        let target = entry.field_mut(field);
        target.clear();
        target.extend(text);
        current = Some(field);
    }
    finish(entry, &mut messages)?;
    Ok(encode(&messages))
}

/// Adds a finished entry unless `msgfmt` would skip it.
fn finish(entry: Entry, messages: &mut BTreeMap<Vec<u8>, Vec<u8>>) -> Result<(), PoError> {
    let Some(id) = entry.id else {
        return Ok(());
    };
    if entry.forms.is_empty() {
        return error(entry.line, "message without msgstr");
    }
    let header = id.is_empty() && entry.context.is_none();
    if (entry.fuzzy && !header) || entry.forms[0].is_empty() {
        return Ok(());
    }
    let mut key = Vec::new();
    if let Some(context) = entry.context {
        key.extend(context);
        key.push(4);
    }
    key.extend(id);
    if let Some(plural) = entry.plural {
        key.push(0);
        key.extend(plural);
    }
    let value = entry.forms.join(&0);
    if messages.insert(key, value).is_some() {
        return error(entry.line, "duplicate message definition");
    }
    Ok(())
}

/// The contents of a quoted string with its C escapes decoded.
fn parse_string(text: &str, line: usize) -> Result<Vec<u8>, PoError> {
    let Some(inner) = text.strip_prefix('"') else {
        return error(line, "expected a quoted string");
    };
    let bytes = inner.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => {
                let tail = inner[at + 1..].trim();
                return if tail.is_empty() || tail.starts_with('#') {
                    Ok(out)
                } else {
                    error(line, "text after the closing quote")
                };
            }
            b'\\' => {
                at += 1;
                let Some(&escape) = bytes.get(at) else {
                    break;
                };
                match escape {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'v' => out.push(11),
                    b'a' => out.push(7),
                    b'\\' | b'"' | b'\'' | b'?' => out.push(escape),
                    b'0'..=b'7' => {
                        let mut value = 0_u32;
                        let mut digits = 0;
                        while digits < 3 && matches!(bytes.get(at), Some(b'0'..=b'7')) {
                            value = value * 8 + u32::from(bytes[at] - b'0');
                            at += 1;
                            digits += 1;
                        }
                        at -= 1;
                        let Ok(byte) = u8::try_from(value) else {
                            return error(line, "octal escape out of range");
                        };
                        out.push(byte);
                    }
                    b'x' => {
                        let mut value = 0_u32;
                        let mut digits = 0;
                        while let Some(digit) = bytes
                            .get(at + 1)
                            .and_then(|&b| char::from(b).to_digit(16))
                            .filter(|_| digits < 2)
                        {
                            value = value * 16 + digit;
                            at += 1;
                            digits += 1;
                        }
                        if digits == 0 {
                            return error(line, "`\\x` without hexadecimal digits");
                        }
                        let Ok(byte) = u8::try_from(value) else {
                            return error(line, "hexadecimal escape out of range");
                        };
                        out.push(byte);
                    }
                    _ => return error(line, "unknown escape sequence"),
                }
                at += 1;
            }
            byte => {
                out.push(byte);
                at += 1;
            }
        }
    }
    error(line, "unterminated string")
}

/// Serialises the sorted messages (header of 28 bytes, two tables, no hash
/// table, the strings).
fn encode(messages: &BTreeMap<Vec<u8>, Vec<u8>>) -> Vec<u8> {
    let count = messages.len();
    let originals_at = 28;
    let translations_at = originals_at + 8 * count;
    let strings_at = translations_at + 8 * count;
    let mut originals = Vec::with_capacity(count);
    let mut translations = Vec::with_capacity(count);
    let mut blob = Vec::new();
    for key in messages.keys() {
        originals.push((key.len(), strings_at + blob.len()));
        blob.extend_from_slice(key);
        blob.push(0);
    }
    for value in messages.values() {
        translations.push((value.len(), strings_at + blob.len()));
        blob.extend_from_slice(value);
        blob.push(0);
    }
    let word = |value: usize| u32::try_from(value).unwrap_or(u32::MAX).to_le_bytes();
    let mut out = Vec::with_capacity(strings_at + blob.len());
    out.extend_from_slice(&0x9504_12de_u32.to_le_bytes());
    out.extend_from_slice(&word(0));
    out.extend_from_slice(&word(count));
    out.extend_from_slice(&word(originals_at));
    out.extend_from_slice(&word(translations_at));
    out.extend_from_slice(&word(0));
    out.extend_from_slice(&word(strings_at));
    for (length, offset) in originals.into_iter().chain(translations) {
        out.extend_from_slice(&word(length));
        out.extend_from_slice(&word(offset));
    }
    out.extend_from_slice(&blob);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn u32_at(data: &[u8], at: usize) -> usize {
        usize::try_from(u32::from_le_bytes(data[at..at + 4].try_into().unwrap())).unwrap()
    }

    /// Reads the entries of a `.mo` file (either byte order is not needed:
    /// both compilers write little-endian on the test machines).
    fn read(data: &[u8]) -> BTreeMap<Vec<u8>, Vec<u8>> {
        assert_eq!(u32_at(data, 0), 0x9504_12de);
        let count = u32_at(data, 8);
        let originals = u32_at(data, 12);
        let translations = u32_at(data, 16);
        let string = |table: usize, n: usize| {
            let length = u32_at(data, table + 8 * n);
            let offset = u32_at(data, table + 8 * n + 4);
            assert_eq!(data[offset + length], 0, "strings are NUL-terminated");
            data[offset..offset + length].to_vec()
        };
        (0..count)
            .map(|n| (string(originals, n), string(translations, n)))
            .collect()
    }

    fn entries(po: &str) -> BTreeMap<Vec<u8>, Vec<u8>> {
        read(&compile(po).unwrap())
    }

    #[test]
    fn header_message_context_and_plural() {
        let map = entries(
            r#"
# comment
msgid ""
msgstr ""
"Content-Type: text/plain; charset=UTF-8\n"
"Plural-Forms: nplurals=3; plural=(n==1 ? 0 : 1);\n"

#. extracted
#: src/a.rs:1
msgid "Open"
msgstr "Otwórz"

msgctxt "menu"
msgid "Open"
msgstr "Otwarcie"

msgid "%d file"
msgid_plural "%d files"
msgstr[0] "%d plik"
msgstr[1] "%d pliki"
msgstr[2] "%d plików"
"#,
        );
        assert_eq!(map.len(), 4);
        assert!(map[&b"".to_vec()].starts_with(b"Content-Type: text/plain; charset=UTF-8\nPlural"));
        assert_eq!(map[&b"Open".to_vec()], "Otwórz".as_bytes());
        assert_eq!(map[&b"menu\x04Open".to_vec()], "Otwarcie".as_bytes());
        assert_eq!(
            map[&b"%d file\0%d files".to_vec()],
            "%d plik\0%d pliki\0%d plików".as_bytes()
        );
        let keys: Vec<_> = map.keys().cloned().collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
    }

    #[test]
    fn escapes_and_continuation_lines() {
        let map = entries(
            "msgid \"a\\tb\\n\\\"q\\\" \\\\ \\x41\\101\\0\"\nmsgstr \"\"\n\"one \"\n\"two\\n\"\n",
        );
        assert_eq!(map[&b"a\tb\n\"q\" \\ AA\0".to_vec()], b"one two\n");
    }

    #[test]
    fn fuzzy_untranslated_and_obsolete_are_skipped() {
        let map = entries(
            "#, fuzzy\nmsgid \"Fuzzy\"\nmsgstr \"X\"\n\n\
             msgid \"Empty\"\nmsgstr \"\"\n\n\
             #~ msgid \"Old\"\n#~ msgstr \"Stare\"\n\n\
             #, c-format\nmsgid \"Kept %d\"\nmsgstr \"Zostaje %d\"\n\n\
             #, fuzzy\nmsgid \"\"\nmsgstr \"Language: pl\\n\"\n",
        );
        assert_eq!(map.len(), 2);
        assert!(map.contains_key(b"Kept %d".as_slice()));
        assert!(map.contains_key(b"".as_slice()), "a fuzzy header is kept");
    }

    #[test]
    fn errors_carry_the_line() {
        let error = compile("msgid \"a\"\nmsgstr \"b\"\nbogus \"x\"\n").unwrap_err();
        assert_eq!(error.line, 3);
        let error = compile("msgid \"a\"\nmsgstr \"b\n").unwrap_err();
        assert_eq!(error.line, 2);
        let error = compile("msgid \"a\"\nmsgstr \"\\q\"\n").unwrap_err();
        assert_eq!(error.line, 2);
        assert!(compile("msgid \"a\"\nmsgstr \"b\"\nmsgid \"a\"\nmsgstr \"c\"\n").is_err());
        assert!(compile("msgid \"a\"\n").is_err());
        assert_eq!(compile("").unwrap().len(), 28);
    }

    /// The catalogs of the repository compile to the same entries as `msgfmt`
    /// produces (skipped when `msgfmt` is not installed).
    #[test]
    fn repository_catalogs_match_msgfmt() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let out = std::env::temp_dir().join(format!("lcmd-mo-test-{}", std::process::id()));
        std::fs::create_dir_all(&out).unwrap();
        let mut compared = 0;
        for language in ["cs", "el", "fr", "lt", "lv", "pl", "ro", "sk"] {
            let po = root.join("po").join(format!("{language}.po"));
            let reference = out.join(format!("{language}.mo"));
            let status = Command::new("msgfmt")
                .arg("-o")
                .arg(&reference)
                .arg(&po)
                .status();
            let Ok(status) = status else {
                eprintln!("msgfmt is not installed: skipping the comparison");
                break;
            };
            assert!(status.success(), "msgfmt failed for {language}");
            let ours = compile(&std::fs::read_to_string(&po).unwrap()).unwrap();
            let theirs = std::fs::read(&reference).unwrap();
            assert_eq!(read(&ours), read(&theirs), "{language}");
            compared += 1;
        }
        let _ = std::fs::remove_dir_all(&out);
        eprintln!("compared {compared} catalog(s) with msgfmt");
    }
}
