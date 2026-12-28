//! Text files: encoding (BOM, else `chardetng`), line count, longest line and
//! line endings, within [`MetadataLimits::max_text_scan_bytes`]; for scripts
//! the interpreter from the `#!` line.

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::Encoding;

use crate::i18n::{Fill, gettext};
use crate::n_;

use super::{
    Budget, Metadata, MetadataGroup, MetadataKind, MetadataLimits, MetadataValue, read_capped,
};

pub(super) fn extract(source: &mut Budget<'_>, limits: &MetadataLimits) -> Option<Metadata> {
    let max = limits.max_text_scan_bytes as u64;
    // One byte more tells whether the scan covered the whole file.
    let mut data = read_capped(source, max.saturating_add(1)).ok()?;
    let complete = data.len() as u64 <= max;
    if !complete {
        data.truncate(limits.max_text_scan_bytes);
    }
    if data.is_empty() {
        return None;
    }
    let bom = Encoding::for_bom(&data);
    let (encoding, bom_len) = if let Some(found) = bom {
        found
    } else {
        if !looks_like_text(&data) {
            return None;
        }
        let mut detector = EncodingDetector::new(Iso2022JpDetection::Allow);
        detector.feed(&data, complete);
        (detector.guess(None, Utf8Detection::Allow), 0)
    };
    let (decoded, _) = encoding.decode_without_bom_handling(&data[bom_len..]);
    let stats = Stats::of(&decoded);

    let mut text = MetadataGroup::new(n_!("Text"));
    let name = if bom.is_some() {
        // Translators: {encoding} is a text encoding name such as UTF-8.
        gettext("{encoding} (with byte order mark)").fill(&[("encoding", &encoding.name())])
    } else {
        encoding.name().to_owned()
    };
    text.push("text.encoding", n_!("Encoding"), MetadataValue::Text(name));
    text.push(
        "text.lines",
        n_!("Lines"),
        MetadataValue::Integer(stats.lines),
    );
    text.push(
        "text.longest_line",
        n_!("Longest line"),
        MetadataValue::Integer(stats.longest),
    );
    text.push(
        "text.line_endings",
        n_!("Line endings"),
        MetadataValue::Text(gettext(stats.endings())),
    );
    if let Some(interpreter) = shebang(&decoded) {
        text.push_text("text.interpreter", n_!("Interpreter"), interpreter);
    }
    if !complete {
        text.push(
            "text.scanned",
            n_!("Counted in the first"),
            MetadataValue::Size(data.len() as u64),
        );
    }
    Some(Metadata {
        kind: MetadataKind::Text,
        groups: vec![text],
    })
}

/// The interpreter command of a `#!` first line (at most 256 characters).
fn shebang(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("#!")?;
    let line = rest.lines().next().unwrap_or_default();
    let end = line
        .char_indices()
        .nth(256)
        .map_or(line.len(), |(index, _)| index);
    Some(line[..end].trim()).filter(|command| !command.is_empty())
}

/// No NUL bytes and few control characters (other than tab, line breaks,
/// form feed and escape).
fn looks_like_text(data: &[u8]) -> bool {
    if data.contains(&0) {
        return false;
    }
    let control = data
        .iter()
        .filter(|&&byte| byte < 0x20 && !matches!(byte, b'\t' | b'\n' | b'\r' | 0x0C | 0x1B))
        .count();
    control * 100 <= data.len()
}

#[derive(Default)]
struct Stats {
    lines: i64,
    longest: i64,
    lf: u64,
    crlf: u64,
    cr: u64,
}

impl Stats {
    fn of(text: &str) -> Self {
        let mut stats = Self::default();
        let mut current: i64 = 0;
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\n' => stats.lf += 1,
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                        stats.crlf += 1;
                    } else {
                        stats.cr += 1;
                    }
                }
                _ => {
                    current += 1;
                    continue;
                }
            }
            stats.lines += 1;
            stats.longest = stats.longest.max(current);
            current = 0;
        }
        if current > 0 {
            stats.lines += 1;
            stats.longest = stats.longest.max(current);
        }
        stats
    }

    fn endings(&self) -> &'static str {
        match (self.lf > 0, self.crlf > 0, self.cr > 0) {
            (false, false, false) => n_!("None"),
            (true, false, false) => "LF (Unix)",
            (false, true, false) => "CRLF (Windows)",
            (false, false, true) => "CR (classic Mac)",
            _ => n_!("Mixed"),
        }
    }
}
