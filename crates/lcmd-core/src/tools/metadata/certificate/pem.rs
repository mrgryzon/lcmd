//! PEM blocks (RFC 7468, and the legacy OpenSSL headers of encrypted keys):
//! `-----BEGIN LABEL-----`, optional `Name: value` headers, Base64, then
//! `-----END LABEL-----`. Text around the blocks (OpenSSL's "Bag Attributes",
//! `openssl x509 -text` output, comments) is skipped.

use base64::Engine as _;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::{DecodePaddingMode, general_purpose};

/// One block: its label, its legacy headers and the decoded bytes (`None`
/// when the Base64 is damaged or the block has no END line).
pub(super) struct Block {
    pub label: String,
    /// `Proc-Type`, `DEK-Info` … of a legacy encrypted key.
    pub headers: Vec<(String, String)>,
    pub der: Option<Vec<u8>>,
}

impl Block {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Base64 that accepts missing padding (hand-edited files).
const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Whether `text` holds a PEM BEGIN line.
pub(super) fn has_begin(text: &[u8]) -> bool {
    memchr::memmem::find(text, b"-----BEGIN ").is_some()
}

/// The blocks of `text`, at most `max` of them; the second value says
/// whether more were left out.
pub(super) fn blocks(text: &[u8], max: usize) -> (Vec<Block>, bool) {
    let text = String::from_utf8_lossy(text);
    let mut found = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let Some(label) = begin_label(line) else {
            continue;
        };
        if found.len() == max {
            return (found, true);
        }
        let end = format!("-----END {label}-----");
        let mut headers = Vec::new();
        let mut body = String::new();
        let mut closed = false;
        let mut in_headers = true;
        for line in lines.by_ref() {
            let line = line.trim();
            if line == end {
                closed = true;
                break;
            }
            if begin_label(line).is_some() {
                // A BEGIN without an END: the block is damaged.
                break;
            }
            if in_headers {
                if let Some((key, value)) = line.split_once(':') {
                    headers.push((key.trim().to_owned(), value.trim().to_owned()));
                    continue;
                }
                if line.is_empty() {
                    continue;
                }
                in_headers = false;
            }
            body.extend(line.chars().filter(|c| !c.is_whitespace()));
        }
        let der = if closed {
            general_purpose::STANDARD
                .decode(body.as_bytes())
                .or_else(|_| LENIENT.decode(body.as_bytes()))
                .ok()
                .filter(|der| !der.is_empty())
        } else {
            None
        };
        found.push(Block {
            label: label.to_owned(),
            headers,
            der,
        });
    }
    (found, false)
}

fn begin_label(line: &str) -> Option<&str> {
    let label = line
        .trim()
        .strip_prefix("-----BEGIN ")?
        .strip_suffix("-----")?;
    (!label.is_empty()
        && label.len() <= 64
        && label
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == ' ' || c == '-'))
    .then_some(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_blocks_headers_and_skips_text() {
        let text = b"Bag Attributes\n    friendlyName: x\n-----BEGIN CERTIFICATE-----\nAAEC\nAw==\n-----END CERTIFICATE-----\nnoise\n-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00\n\nAAEC\n-----END RSA PRIVATE KEY-----\n";
        let (found, more) = blocks(text, 10);
        assert!(!more);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].label, "CERTIFICATE");
        assert_eq!(found[0].der.as_deref(), Some(&[0, 1, 2, 3][..]));
        assert_eq!(found[1].header("dek-info"), Some("AES-128-CBC,00"));
        assert_eq!(found[1].der.as_deref(), Some(&[0, 1, 2][..]));
    }

    #[test]
    fn damaged_blocks_have_no_bytes_and_the_count_is_capped() {
        let text = b"-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nAAEC\n";
        let (found, _) = blocks(text, 10);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|block| block.der.is_none()));
        let many = b"-----BEGIN X-----\nAA==\n-----END X-----\n".repeat(5);
        let (found, more) = blocks(&many, 3);
        assert_eq!(found.len(), 3);
        assert!(more);
    }
}
