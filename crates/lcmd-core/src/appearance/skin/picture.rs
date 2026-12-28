//! A picture of a skin (PNG, JPEG or SVG). A skin may come from a stranger, so
//! the kind is told by the content and the bytes and pixels are limited before
//! anything decodes it.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use super::{sanitize, svg};
use crate::i18n::{Fill, gettext};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Png,
    Jpeg,
    Svg,
}

impl Kind {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Svg => "image/svg+xml",
        }
    }
}

/// What a picture of some use may cost.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub bytes: u64,
    pub svg_bytes: u64,
    /// The longest side in pixels.
    pub side: u32,
    pub pixels: u64,
}

/// Pictures behind the window, the header bar and the file lists.
pub const BACKGROUND: Limits = Limits {
    bytes: 8 * 1024 * 1024,
    svg_bytes: 512 * 1024,
    side: 8192,
    pixels: 16_000_000,
};
/// The shape of buttons.
pub const BUTTON: Limits = Limits {
    bytes: 1024 * 1024,
    svg_bytes: 256 * 1024,
    side: 512,
    pixels: 512 * 512,
};
pub const ICON: Limits = Limits {
    bytes: 256 * 1024,
    svg_bytes: 256 * 1024,
    side: 1024,
    pixels: 1024 * 1024,
};

/// A checked picture.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    pub data: Arc<[u8]>,
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
}

impl fmt::Debug for Picture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Picture({:?}, {}x{}, {} bytes)",
            self.kind,
            self.width,
            self.height,
            self.data.len()
        )
    }
}

/// Checks `data`; the error says why it is refused.
pub fn check(data: Vec<u8>, limits: Limits) -> Result<Picture, String> {
    let too_many_bytes = |limit: u64| {
        // Translators: {size} is a number of KiB.
        gettext("it is larger than {size} KiB").fill(&[("size", &(limit / 1024))])
    };
    if data.len() as u64 > limits.bytes {
        return Err(too_many_bytes(limits.bytes));
    }
    let damaged = || gettext("the picture is damaged");
    let (kind, (width, height)) = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        (Kind::Png, png_size(&data).ok_or_else(damaged)?)
    } else if data.starts_with(b"\xff\xd8\xff") {
        (Kind::Jpeg, jpeg_size(&data).ok_or_else(damaged)?)
    } else if data
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(&data)
        .trim_ascii_start()
        .starts_with(b"<")
    {
        if data.len() as u64 > limits.svg_bytes {
            return Err(too_many_bytes(limits.svg_bytes));
        }
        (Kind::Svg, svg::check(&data)?)
    } else {
        return Err(gettext("it is not a PNG, JPEG or SVG picture"));
    };
    if width == 0 || height == 0 {
        return Err(damaged());
    }
    if width > limits.side
        || height > limits.side
        || u64::from(width) * u64::from(height) > limits.pixels
    {
        return Err(
            // Translators: {width} and {height} are numbers of pixels.
            gettext("at {width} \u{00d7} {height} pixels it is too large")
                .fill(&[("width", &width), ("height", &height)]),
        );
    }
    Ok(Picture {
        data: data.into(),
        kind,
        width,
        height,
    })
}

/// The size in the `IHDR` chunk, which has to be the first one.
fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    let header = data.get(8..24)?;
    if &header[..8] != b"\0\0\0\x0dIHDR" {
        return None;
    }
    let number = |at: usize| Some(u32::from_be_bytes(header.get(at..at + 4)?.try_into().ok()?));
    Some((number(8)?, number(12)?))
}

/// The size in the frame header, found the way libjpeg reads the markers
/// (fill bytes included), so that what is measured is what is decoded.
/// Anything unusual before the header is refused, and a number of colour
/// components that GTK's own loader does not know: GTK would hand such a file,
/// also one that `skin.css` names, to gdk-pixbuf with everything in it.
fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        if *data.get(at)? != 0xff {
            return None;
        }
        while *data.get(at)? == 0xff {
            at += 1;
        }
        let marker = data[at];
        at += 1;
        match marker {
            // Without a length.
            0x01 | 0xd0..=0xd7 => {}
            // A second image, the data or the end before the header.
            0x00 | 0xd8..=0xda => return None,
            _ => {
                let length = usize::from(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]));
                if length < 2 {
                    return None;
                }
                if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
                    let frame = data.get(at + 3..at + 8)?;
                    if !matches!(frame[4], 1 | 3 | 4) {
                        return None;
                    }
                    return Some((
                        u32::from(u16::from_be_bytes([frame[2], frame[3]])),
                        u32::from(u16::from_be_bytes([frame[0], frame[1]])),
                    ));
                }
                at += length;
            }
        }
    }
}

/// The content of the file `name` of the skin in `root` (canonical), which
/// has to stay inside it once symbolic links are resolved; at most one byte
/// more than `limit`, so that the check sees an excess.
pub(super) fn read_inside(root: &Path, name: &str, limit: u64) -> Result<Vec<u8>, String> {
    let file = sanitize::inside(root, name)
        .ok_or_else(|| gettext("it is not a file inside the skin's folder"))?;
    let mut data = Vec::new();
    // Only regular files reach here: opening a pipe would wait for a writer.
    fs::File::open(file)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut data))
        .map_err(|error| error.to_string())?;
    Ok(data)
}
