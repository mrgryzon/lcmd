//! A small BER/DER walker for the envelopes `x509-cert` does not read
//! (PKCS#7, PKCS#12, private keys) and for detection from a file header.
//!
//! Every read is bounds-checked against the input; lengths longer than four
//! bytes, high tag numbers and nesting deeper than [`MAX_DEPTH`] are
//! rejected. Indefinite lengths (BER, used by some PKCS#12 writers) are
//! followed to their end-of-contents marker, which costs at most one scan
//! per nesting level.

use std::borrow::Cow;
use std::fmt::Write as _;

use x509_cert::der::oid::ObjectIdentifier;

/// Deepest nesting followed (real structures need about a dozen levels).
pub(super) const MAX_DEPTH: usize = 32;

pub(super) const SEQUENCE: u8 = 0x30;
pub(super) const SET: u8 = 0x31;
pub(super) const INTEGER: u8 = 0x02;
pub(super) const OCTET_STRING: u8 = 0x04;
pub(super) const BIT_STRING: u8 = 0x03;
pub(super) const OID: u8 = 0x06;
/// `[0]` constructed (EXPLICIT tagging, or an IMPLICIT SET/SEQUENCE).
pub(super) const CONTEXT_0: u8 = 0xA0;

/// One element: its tag, its contents and all its bytes (header included).
#[derive(Clone, Copy, Debug)]
pub(super) struct Tlv<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    pub raw: &'a [u8],
    depth: usize,
}

impl<'a> Tlv<'a> {
    /// The children of a constructed element (none for a primitive one);
    /// iteration stops at the first malformed child.
    pub fn children(&self) -> Children<'a> {
        Children {
            rest: if self.tag & 0x20 == 0 {
                &[]
            } else {
                self.content
            },
            depth: self.depth + 1,
        }
    }

    /// The `index`th child.
    pub fn child(&self, index: usize) -> Option<Tlv<'a>> {
        self.children().nth(index)
    }

    /// The element as an object identifier.
    pub fn oid(&self) -> Option<ObjectIdentifier> {
        (self.tag == OID)
            .then(|| ObjectIdentifier::from_bytes(self.content).ok())
            .flatten()
    }

    /// A small non-negative integer.
    pub fn small_uint(&self) -> Option<u64> {
        if self.tag != INTEGER || self.content.is_empty() || self.content[0] & 0x80 != 0 {
            return None;
        }
        let digits = strip_zeros(self.content);
        if digits.len() > 8 {
            return None;
        }
        Some(
            digits
                .iter()
                .fold(0, |value, byte| value << 8 | u64::from(*byte)),
        )
    }

    /// The bit length of a non-negative integer (an RSA modulus, a DSA prime).
    pub fn uint_bits(&self) -> Option<u64> {
        if self.tag != INTEGER {
            return None;
        }
        let digits = strip_zeros(self.content);
        let first = *digits.first()?;
        let len = u64::try_from(digits.len()).ok()?;
        Some((len - 1) * 8 + u64::from(8 - first.leading_zeros()))
    }

    /// The bytes of an OCTET STRING, joined from its segments when it is
    /// constructed (BER). `None` for other elements.
    pub fn octets(&self) -> Option<Cow<'a, [u8]>> {
        match self.tag {
            OCTET_STRING => Some(Cow::Borrowed(self.content)),
            0x24 => {
                let mut joined = Vec::new();
                for segment in self.children() {
                    joined.extend_from_slice(&segment.octets()?);
                }
                Some(Cow::Owned(joined))
            }
            _ => None,
        }
    }

    /// The contents of a BIT STRING without its unused-bits byte.
    pub fn bits(&self) -> Option<&'a [u8]> {
        (self.tag == BIT_STRING)
            .then(|| self.content.split_first().map(|(_, bits)| bits))
            .flatten()
    }
}

fn strip_zeros(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len());
    &bytes[start..]
}

/// Iterator over the children of an element.
pub(super) struct Children<'a> {
    rest: &'a [u8],
    depth: usize,
}

impl<'a> Iterator for Children<'a> {
    type Item = Tlv<'a>;

    fn next(&mut self) -> Option<Tlv<'a>> {
        if self.rest.is_empty() {
            return None;
        }
        let Some((tlv, rest)) = read_at(self.rest, self.depth) else {
            self.rest = &[];
            return None;
        };
        self.rest = rest;
        Some(tlv)
    }
}

/// Reads the element at the start of `input`; returns it and the bytes after
/// it.
pub(super) fn read(input: &[u8]) -> Option<(Tlv<'_>, &[u8])> {
    read_at(input, 0)
}

/// Reads the element at the start of `input` and requires `tag`.
pub(super) fn read_tagged(input: &[u8], tag: u8) -> Option<Tlv<'_>> {
    read(input).map(|(tlv, _)| tlv).filter(|tlv| tlv.tag == tag)
}

/// The tag, header length and (definite) content length of the element at
/// the start of `input`, without needing its contents: for detection from a
/// truncated header. `None` for an indefinite length.
pub(super) fn header(input: &[u8]) -> Option<(u8, usize, usize)> {
    let tag = *input.first()?;
    if tag & 0x1F == 0x1F {
        return None;
    }
    let first = *input.get(1)?;
    if first < 0x80 {
        return Some((tag, 2, usize::from(first)));
    }
    let count = usize::from(first & 0x7F);
    if count == 0 || count > 4 {
        return None;
    }
    let bytes = input.get(2..2 + count)?;
    let length = bytes
        .iter()
        .fold(0_usize, |length, byte| length << 8 | usize::from(*byte));
    Some((tag, 2 + count, length))
}

fn read_at(input: &[u8], depth: usize) -> Option<(Tlv<'_>, &[u8])> {
    if depth > MAX_DEPTH {
        return None;
    }
    let tag = *input.first()?;
    if tag & 0x1F == 0x1F || tag == 0 {
        return None;
    }
    if input.get(1) == Some(&0x80) {
        // Indefinite length: constructed only, ends with two zero bytes.
        if tag & 0x20 == 0 {
            return None;
        }
        let mut position = 2;
        loop {
            let rest = input.get(position..)?;
            if rest.starts_with(&[0, 0]) {
                let tlv = Tlv {
                    tag,
                    content: &input[2..position],
                    raw: &input[..position + 2],
                    depth,
                };
                return Some((tlv, &input[position + 2..]));
            }
            let (_, after) = read_at(rest, depth + 1)?;
            position = input.len() - after.len();
        }
    }
    let (_, header_len, length) = header(input)?;
    let end = header_len.checked_add(length)?;
    let content = input.get(header_len..end)?;
    let tlv = Tlv {
        tag,
        content,
        raw: &input[..end],
        depth,
    };
    Some((tlv, &input[end..]))
}

/// `bytes` as upper-case hexadecimal pairs separated by colons.
pub(super) fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 3);
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 {
            text.push(':');
        }
        let _ = write!(text, "{byte:02X}");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_definite_and_indefinite_lengths() {
        // SEQUENCE { INTEGER 5, OCTET STRING "ab" }
        let definite = [0x30, 0x07, 0x02, 0x01, 0x05, 0x04, 0x02, b'a', b'b'];
        let (tlv, rest) = read(&definite).unwrap();
        assert_eq!(rest.len(), 0);
        assert_eq!(tlv.child(0).unwrap().small_uint(), Some(5));
        assert_eq!(&*tlv.child(1).unwrap().octets().unwrap(), b"ab");

        // The same with an indefinite length and a constructed OCTET STRING.
        let indefinite = [
            0x30, 0x80, 0x02, 0x01, 0x05, 0x24, 0x80, 0x04, 0x01, b'a', 0x04, 0x01, b'b', 0, 0, 0,
            0, 0xFF,
        ];
        let (tlv, rest) = read(&indefinite).unwrap();
        assert_eq!(rest, &[0xFF]);
        assert_eq!(tlv.child(0).unwrap().small_uint(), Some(5));
        assert_eq!(&*tlv.child(1).unwrap().octets().unwrap(), b"ab");
    }

    #[test]
    fn rejects_truncation_long_lengths_and_deep_nesting() {
        assert!(read(&[0x30, 0x05, 0x02, 0x01]).is_none());
        assert!(read(&[0x30, 0x85, 1, 0, 0, 0, 0]).is_none());
        assert!(read(&[0x04, 0x80, 0, 0]).is_none());
        assert!(read(&[0x30, 0x80, 0x02, 0x01]).is_none());
        let mut deep = [0x30, 0x80].repeat(MAX_DEPTH + 4);
        deep.extend([0, 0].repeat(MAX_DEPTH + 4));
        assert!(read(&deep).is_none());
    }

    #[test]
    fn integer_sizes() {
        let modulus = [0x02, 0x03, 0x00, 0x80, 0x01];
        assert_eq!(read(&modulus).unwrap().0.uint_bits(), Some(16));
        assert_eq!(read(&[0x02, 0x01, 0x80]).unwrap().0.small_uint(), None);
        assert_eq!(hex(&[0x0A, 0xFF]), "0A:FF");
    }
}
