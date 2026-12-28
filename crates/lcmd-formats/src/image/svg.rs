//! Recognising SVG pictures, plain or compressed (`.svgz`). They are drawn by
//! the application, through the loader of the system (librsvg).

use std::borrow::Cow;
use std::ffi::OsStr;
use std::io::Read;

use flate2::read::GzDecoder;

use lcmd_vfs::CancelToken;

use super::{MAX_FILE_BYTES, PictureError, has_extension};

/// How much of a compressed file is unpacked to recognise it.
const SAMPLE_BYTES: u64 = 4096;

fn is_gzip(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x1F, 0x8B, 0x08])
}

/// Whether a file starts like an SVG picture: its first element is `svg`,
/// after an XML declaration, comments and a document type. When `sample` ends
/// before the first element, the name decides (`.svg`). Compressed files are
/// looked into only when they are named `.svgz` or `.svg`.
#[must_use]
pub fn is_svg(sample: &[u8], name: &OsStr) -> bool {
    let named = has_extension(name, &["svg", "svgz"]);
    if is_gzip(sample) {
        if !named {
            return false;
        }
        // The sample is only the start of the file: what can be unpacked counts.
        let mut start = Vec::new();
        let _ = GzDecoder::new(sample)
            .take(SAMPLE_BYTES)
            .read_to_end(&mut start);
        return !is_gzip(&start) && is_svg(&start, name);
    }
    let text = text_of(sample);
    match first_element(&text) {
        Element::Named(element) => element.rsplit(':').next() == Some("svg"),
        Element::NotYet => named,
        Element::None => false,
    }
}

/// The sample as text: UTF-16 by its byte order mark, else UTF-8 (the names
/// and marks looked for are ASCII in the other encodings too).
fn text_of(sample: &[u8]) -> Cow<'_, str> {
    let wide = |unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = sample[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| unit([pair[0], pair[1]]))
            .collect();
        Cow::Owned(String::from_utf16_lossy(&units))
    };
    if sample.starts_with(&[0xFF, 0xFE]) {
        wide(u16::from_le_bytes)
    } else if sample.starts_with(&[0xFE, 0xFF]) {
        wide(u16::from_be_bytes)
    } else {
        String::from_utf8_lossy(sample.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(sample))
    }
}

enum Element<'a> {
    Named(&'a str),
    /// XML so far, but the sample ends before the first element.
    NotYet,
    /// Not XML.
    None,
}

fn first_element(text: &str) -> Element<'_> {
    let mut rest = text.trim_start();
    if !rest.starts_with('<') {
        return Element::None;
    }
    loop {
        rest = rest.trim_start();
        let after = if let Some(comment) = rest.strip_prefix("<!--") {
            comment.split_once("-->").map(|(_, after)| after)
        } else if rest.starts_with("<?") {
            rest.split_once("?>").map(|(_, after)| after)
        } else if rest.starts_with("<!") {
            after_doctype(rest)
        } else if let Some(element) = rest.strip_prefix('<') {
            let end = element.find(|c: char| c.is_whitespace() || matches!(c, '>' | '/'));
            return end.map_or(Element::NotYet, |end| Element::Named(&element[..end]));
        } else if rest.is_empty() {
            None
        } else {
            return Element::None;
        };
        match after {
            Some(after) => rest = after,
            None => return Element::NotYet,
        }
    }
}

/// The text after a document type, which may hold declarations in brackets and
/// quoted text with any character in it.
fn after_doctype(text: &str) -> Option<&str> {
    let mut quote = None;
    let mut depth = 0_usize;
    for (at, c) in text.char_indices() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '[') => depth += 1,
            (None, ']') => depth = depth.saturating_sub(1),
            (None, '>') if depth == 0 => return text.get(at + 1..),
            _ => {}
        }
    }
    None
}

/// The XML of an SVG file: unpacked when it is compressed, up to
/// [`MAX_FILE_BYTES`].
pub fn unpack<'a>(bytes: &'a [u8], cancel: &CancelToken) -> Result<Cow<'a, [u8]>, PictureError> {
    if !is_gzip(bytes) {
        return Ok(Cow::Borrowed(bytes));
    }
    let mut reader = GzDecoder::new(bytes);
    let mut text = Vec::new();
    let mut chunk = [0; 16 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(PictureError::Cancelled);
        }
        let read = reader.read(&mut chunk).map_err(|_| PictureError::Damaged)?;
        if read == 0 {
            return Ok(Cow::Owned(text));
        }
        if (text.len() + read) as u64 > MAX_FILE_BYTES {
            return Err(PictureError::FileTooLarge);
        }
        text.extend_from_slice(&chunk[..read]);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn svg(text: &str) -> bool {
        is_svg(text.as_bytes(), OsStr::new("file.xml"))
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn the_first_element_decides() {
        for text in [
            "<svg>",
            "<svg xmlns='http://www.w3.org/2000/svg'/>",
            "\u{feff}<?xml version=\"1.0\"?>\n<svg width='1'>",
            "<?xml version='1.0'?><!-- a > b --><!-- <html> --><svg:svg xmlns:svg='x'>",
            "<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://x/svg11.dtd\"><svg\n>",
            "<!DOCTYPE svg [ <!ENTITY a \"]>\"> <!ENTITY b 'x'> ]>\n<svg>",
        ] {
            assert!(svg(text), "{text}");
        }
        for text in [
            "",
            "svg",
            "text <svg>",
            "<html><svg></svg></html>",
            "<?xml version='1.0'?><root/>",
            "<!DOCTYPE html><html>",
            "<!-- <svg> --><note>",
            "<svgx>",
            "<?xml version='1.0'?> text",
        ] {
            assert!(!svg(text), "{text}");
        }
    }

    #[test]
    fn the_name_decides_only_when_the_sample_ends_too_early() {
        let long = format!("<?xml version='1.0'?><!-- {}", "x".repeat(5000));
        assert!(!is_svg(long.as_bytes(), OsStr::new("a.xml")));
        assert!(is_svg(long.as_bytes(), OsStr::new("a.SVG")));
        assert!(!is_svg(b"<html>", OsStr::new("a.svg")));
        assert!(!is_svg(b"plain text", OsStr::new("a.svg")));
        assert!(!is_svg(b"", OsStr::new("a.svg")));
    }

    #[test]
    fn utf_16_is_read() {
        let text = "<?xml version='1.0' encoding='UTF-16'?><svg>";
        let mut little = vec![0xFF, 0xFE];
        little.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        assert!(is_svg(&little, OsStr::new("a")));
        let mut big = vec![0xFE, 0xFF];
        big.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        assert!(is_svg(&big, OsStr::new("a")));
    }

    #[test]
    fn compressed_files_are_recognised_by_name_and_content() {
        let long = format!("<svg>{}</svg>", "<g id='abc'/>".repeat(20_000));
        let packed = gzip(long.as_bytes());
        let sample = &packed[..packed.len().min(200)];
        assert!(is_svg(sample, OsStr::new("a.svgz")));
        assert!(!is_svg(sample, OsStr::new("a.gz")));
        assert!(!is_svg(&gzip(b"<html>"), OsStr::new("a.svgz")));
        assert!(!is_svg(&gzip(&packed), OsStr::new("a.svgz")));
        let cancel = CancelToken::default();
        assert_eq!(&*unpack(&packed, &cancel).unwrap(), long.as_bytes());
        assert_eq!(&*unpack(b"<svg/>", &cancel).unwrap(), b"<svg/>");
        assert_eq!(
            unpack(&packed[..packed.len() / 2], &cancel),
            Err(PictureError::Damaged)
        );
        cancel.cancel();
        assert_eq!(unpack(&packed, &cancel), Err(PictureError::Cancelled));
    }

    #[test]
    fn a_compressed_file_cannot_grow_without_limit() {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let block = vec![b' '; 1 << 20];
        for _ in 0..65 {
            encoder.write_all(&block).unwrap();
        }
        let packed = encoder.finish().unwrap();
        assert!(packed.len() < 1 << 20);
        assert_eq!(
            unpack(&packed, &CancelToken::default()),
            Err(PictureError::FileTooLarge)
        );
    }
}
