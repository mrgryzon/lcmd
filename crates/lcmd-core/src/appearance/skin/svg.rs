//! The check of an SVG picture of a skin: it must not load or run anything,
//! and it must state a size within the limits.
//!
//! The renderers GTK uses (librsvg, and GTK's own in newer versions) restrict
//! or ignore outside references, each in its own way; this check does not
//! depend on them. It reads the XML strictly and refuses what it would have to
//! interpret to judge: a DOCTYPE and so every declared entity, processing
//! instructions, other encodings than UTF-8, `href`s and `url()`s that leave
//! the document (`data:` too: a picture inside a picture is not measured),
//! scripts and embedded pictures, and backslashes in styles (CSS escapes).

use crate::i18n::{Fill, gettext};

/// The most elements, nested elements and `use` elements of a picture: a
/// `use` draws another element again, so few of them already multiply.
const MAX_ELEMENTS: usize = 20_000;
const MAX_DEPTH: usize = 64;
const MAX_USES: usize = 32;

/// Elements that load, run or embed something.
const FORBIDDEN: [&str; 9] = [
    "script",
    "foreignobject",
    "image",
    "feimage",
    "include",
    "iframe",
    "object",
    "embed",
    "marker",
];

/// Checks the document and returns its size in pixels, rounded up.
pub fn check(data: &[u8]) -> Result<(u32, u32), String> {
    let text = std::str::from_utf8(data).map_err(|_| gettext("it is not UTF-8 text"))?;
    if text.contains('\0') {
        return Err(gettext("it is not UTF-8 text"));
    }
    let mut rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    if let Some(declaration) = rest.strip_prefix("<?xml ") {
        let (attributes, after) = declaration.split_once("?>").ok_or_else(malformed)?;
        let lower = attributes.to_ascii_lowercase();
        if let Some((_, encoding)) = lower.split_once("encoding") {
            let value = encoding.trim_start_matches(['=', ' ', '"', '\'']);
            if !value.starts_with("utf-8") && !value.starts_with("us-ascii") {
                return Err(gettext("it is not UTF-8 text"));
            }
        }
        rest = after;
    }
    let mut document = Document::default();
    while !rest.is_empty() {
        let Some(at) = rest.find('<') else {
            document.text(&decode(rest)?)?;
            break;
        };
        document.text(&decode(&rest[..at])?)?;
        rest = &rest[at..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.split_once("-->").ok_or_else(malformed)?.1;
        } else if let Some(data) = rest.strip_prefix("<![CDATA[") {
            let (inside, after) = data.split_once("]]>").ok_or_else(malformed)?;
            document.text(inside)?;
            rest = after;
        } else if rest.starts_with("<!") {
            return Err(gettext("it has a DOCTYPE or entities"));
        } else if rest.starts_with("<?") {
            return Err(gettext("it has processing instructions"));
        } else if let Some(end) = rest.strip_prefix("</") {
            rest = end.split_once('>').ok_or_else(malformed)?.1;
            document.close()?;
        } else {
            rest = document.open(&rest[1..])?;
        }
    }
    if document.depth != 0 {
        return Err(malformed());
    }
    document
        .size
        .ok_or_else(|| gettext("it is not an SVG picture"))
}

fn malformed() -> String {
    gettext("it is not well-formed XML")
}

/// The text with the predefined and numeric references resolved.
fn decode(text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        let (name, after) = after.split_once(';').ok_or_else(malformed)?;
        let c = match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let number = name.strip_prefix('#').ok_or_else(malformed)?;
                let value = match number.strip_prefix('x') {
                    Some(hex) => u32::from_str_radix(hex, 16),
                    None => number.parse(),
                };
                value
                    .ok()
                    .and_then(char::from_u32)
                    .filter(|c| *c != '\0')
                    .ok_or_else(malformed)?
            }
        };
        out.push(c);
        rest = after;
    }
    out.push_str(rest);
    Ok(out)
}

/// Refuses style text that loads something.
fn check_style(value: &str) -> Result<(), String> {
    let lower = value.to_ascii_lowercase();
    if lower.contains("@import") {
        return Err(outside());
    }
    for (at, _) in lower.match_indices("url(") {
        let target = lower[at + 4..].trim_start_matches(|c: char| c.is_whitespace());
        let target = target
            .strip_prefix(['"', '\''])
            .unwrap_or(target)
            .trim_start();
        if !target.starts_with('#') {
            return Err(outside());
        }
    }
    Ok(())
}

fn outside() -> String {
    gettext("it loads something from outside the picture")
}

#[derive(Default)]
struct Document {
    depth: usize,
    elements: usize,
    uses: usize,
    /// The depth of the `style` element being read, and its text so far.
    style: Option<(usize, String)>,
    /// The size of the root element.
    size: Option<(u32, u32)>,
}

impl Document {
    fn text(&mut self, text: &str) -> Result<(), String> {
        if let Some((_, style)) = &mut self.style {
            style.push_str(text);
        } else if self.depth == 0 && !text.trim().is_empty() {
            return Err(malformed());
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), String> {
        if self.style.as_ref().is_some_and(|(at, _)| *at == self.depth)
            && let Some((_, style)) = self.style.take()
        {
            if style.contains('\\') {
                return Err(outside());
            }
            check_style(&style)?;
        }
        self.depth = self.depth.checked_sub(1).ok_or_else(malformed)?;
        Ok(())
    }

    /// Reads a start tag after its `<`; returns what follows it.
    fn open<'a>(&mut self, tag: &'a str) -> Result<&'a str, String> {
        let end = tag
            .find(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .ok_or_else(malformed)?;
        let (name, mut rest) = tag.split_at(end);
        let local = name.rsplit(':').next().unwrap_or(name).to_ascii_lowercase();
        if local.is_empty() {
            return Err(malformed());
        }
        if FORBIDDEN.contains(&local.as_str()) {
            return Err(
                gettext("it has the element \u{201c}{name}\u{201d}").fill(&[("name", &local)])
            );
        }
        self.elements += 1;
        self.uses += usize::from(local == "use");
        if self.elements > MAX_ELEMENTS || self.depth >= MAX_DEPTH || self.uses > MAX_USES {
            return Err(gettext("it is too complex"));
        }
        let root = self.elements == 1;
        if root && local != "svg" {
            return Err(gettext("it is not an SVG picture"));
        }
        if !root && self.depth == 0 {
            return Err(malformed());
        }
        let (mut width, mut height, mut view_box) = (None, None, None);
        let empty = loop {
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix("/>") {
                rest = after;
                break true;
            }
            if let Some(after) = rest.strip_prefix('>') {
                rest = after;
                break false;
            }
            let (key, after) = rest.split_once('=').ok_or_else(malformed)?;
            let key = key.trim_end();
            if key.is_empty()
                || key.contains(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '/' | '"'))
            {
                return Err(malformed());
            }
            let after = after.trim_start();
            let quote = after
                .chars()
                .next()
                .filter(|c| matches!(c, '"' | '\''))
                .ok_or_else(malformed)?;
            let (value, after) = after[1..].split_once(quote).ok_or_else(malformed)?;
            if value.contains('<') {
                return Err(malformed());
            }
            rest = after;
            let value = decode(value)?;
            attribute(key, &value)?;
            match key {
                "width" => width = Some(value),
                "height" => height = Some(value),
                "viewBox" => view_box = Some(value),
                _ => {}
            }
        };
        if root {
            self.size = Some(size(
                width.as_deref(),
                height.as_deref(),
                view_box.as_deref(),
            )?);
        }
        self.depth += 1;
        if local == "style" && self.style.is_none() {
            self.style = Some((self.depth, String::new()));
        }
        if empty {
            self.close()?;
        }
        Ok(rest)
    }
}

fn attribute(key: &str, value: &str) -> Result<(), String> {
    // A namespace declaration names a vocabulary; nothing is loaded.
    if key == "xmlns" || key.starts_with("xmlns:") {
        return Ok(());
    }
    let local = key.rsplit(':').next().unwrap_or(key).to_ascii_lowercase();
    match local.as_str() {
        "href" | "src" if !value.trim_start().starts_with('#') => return Err(outside()),
        "base" => return Err(outside()),
        _ => {}
    }
    // Attributes of other vocabularies (an editor's) are not styles; they may
    // hold Windows paths.
    if !key.contains(':') && value.contains('\\') {
        return Err(outside());
    }
    check_style(value)
}

/// The size an SVG asks to be drawn at.
fn size(
    width: Option<&str>,
    height: Option<&str>,
    view_box: Option<&str>,
) -> Result<(u32, u32), String> {
    let none = || gettext("it states no size");
    let boxed = view_box.and_then(|text| {
        let mut parts = text
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|part| !part.is_empty())
            .map(|part| part.parse::<f64>().ok());
        let (_, _, width, height) = (
            parts.next()??,
            parts.next()??,
            parts.next()??,
            parts.next()??,
        );
        Some((width, height))
    });
    let length = |text: Option<&str>, fallback: Option<f64>| -> Result<f64, String> {
        let Some(text) = text.map(str::trim) else {
            return fallback.ok_or_else(none);
        };
        if text.ends_with('%') {
            return fallback.ok_or_else(none);
        }
        let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let factor = match &text[digits.len()..] {
            "" | "px" => 1.0,
            "pt" => 4.0 / 3.0,
            "pc" => 16.0,
            "mm" => 96.0 / 25.4,
            "cm" => 96.0 / 2.54,
            "in" => 96.0,
            _ => return Err(none()),
        };
        Ok(digits.parse::<f64>().map_err(|_| none())? * factor)
    };
    let width = length(width, boxed.map(|size| size.0))?;
    let height = length(height, boxed.map(|size| size.1))?;
    let pixels = |value: f64| {
        if value > 0.0 && value <= f64::from(u32::MAX) {
            // Checked just above.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let pixels = value.ceil() as u32;
            Ok(pixels)
        } else {
            Err(none())
        }
    };
    Ok((pixels(width)?, pixels(height)?))
}
