//! Quoted-printable (RFC 2045, section 6.7), decoded line by line.

use super::Damage;

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// Decodes quoted-printable lines. A `=` that does not start an escape is
/// kept as it is and counted.
#[derive(Clone, Debug, Default)]
pub struct QuotedPrintableDecoder {
    /// The line end of the previous line, written before the next line (the
    /// last line of a part has none: it belongs to the boundary).
    pending_end: Option<&'static [u8]>,
    bad: u64,
}

impl QuotedPrintableDecoder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes one line (without its line end, which is given as `ending`).
    pub fn line(&mut self, line: &[u8], ending: &'static [u8], out: &mut Vec<u8>) {
        if let Some(end) = self.pending_end.take() {
            out.extend_from_slice(end);
        }
        // Trailing white space was added in transport (RFC 2045).
        let line = line.trim_ascii_end();
        let (line, soft) = match line.strip_suffix(b"=") {
            Some(line) => (line, true),
            None => (line, false),
        };
        let mut index = 0;
        while index < line.len() {
            let byte = line[index];
            if byte == b'=' {
                if let (Some(high), Some(low)) = (
                    line.get(index + 1).copied().and_then(hex_value),
                    line.get(index + 2).copied().and_then(hex_value),
                ) {
                    out.push((high << 4) | low);
                    index += 3;
                    continue;
                }
                self.bad += 1;
            }
            out.push(byte);
            index += 1;
        }
        if !soft {
            self.pending_end = Some(if ending.is_empty() { b"\n" } else { ending });
        }
    }

    /// Ends the part.
    pub fn finish(&mut self) -> Vec<Damage> {
        self.pending_end = None;
        let bad = std::mem::take(&mut self.bad);
        if bad > 0 {
            vec![Damage::BadCharacters(bad)]
        } else {
            Vec::new()
        }
    }
}
