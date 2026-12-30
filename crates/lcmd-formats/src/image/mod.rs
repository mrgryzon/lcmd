//! Pictures: which format a file has, told from its first bytes, and the
//! decoders of the formats that lcmd reads itself (WebP, AVIF, JPEG XL, BMP,
//! ICO), so that they work in every package whatever picture loaders the system
//! has.
//! The other formats go to the loaders of GTK and gdk-pixbuf in the
//! application.
//!
//! Every byte is untrusted. [`decode`] checks the size of the file and of the
//! picture before anything is allocated for its pixels, decodes one large
//! picture at a time, stops when it is cancelled or takes longer than
//! [`TIME_LIMIT`] (between the steps of a decoder; one AV1 frame is one step),
//! and turns a panic of a decoder into an error.

#[cfg(avif_decoder)]
mod avif;
mod bmp;
mod colour;
pub mod heif;
mod ico;
pub mod jpeg;
mod jxl;
mod png;
mod scale;
pub mod svg;
mod webp;

#[cfg(test)]
#[path = "bmp_ico_tests.rs"]
mod bmp_ico_tests;
#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use lcmd_vfs::CancelToken;

use crate::i18n::{Fill, gettext};

/// Files longer than this are not read as pictures.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Pictures with more pixels are refused: 400 MB as RGBA, and a decoder needs
/// some of its own on top (JPEG XL the most, see `jxl`).
pub const MAX_PIXELS: u64 = 100_000_000;
/// Pictures with more pixels than this are decoded one at a time.
const LARGE_PIXELS: u64 = 16_000_000;
/// The longest a picture may take, checked where a decoder can be stopped.
const TIME_LIMIT: Duration = Duration::from_secs(60);

/// The picture formats told apart by [`recognise`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PictureFormat {
    Png,
    Jpeg,
    Gif,
    Bmp,
    Tiff,
    /// Icons and cursors (CUR), which differ in one number.
    Ico,
    WebP,
    Avif,
    /// HEIC and every other HEIF file whose pictures are not AV1.
    Heif,
    JpegXl,
    Svg,
}

impl PictureFormat {
    /// Whether [`decode`] reads the format; the others need the loaders of
    /// the system.
    #[must_use]
    pub const fn is_decoded_here(self) -> bool {
        matches!(self, Self::WebP | Self::JpegXl | Self::Bmp | Self::Ico)
            || (cfg!(avif_decoder) && matches!(self, Self::Avif))
    }

    /// The name of the format, for messages (a proper name, not translated).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Bmp => "BMP",
            Self::Tiff => "TIFF",
            Self::Ico => "ICO",
            Self::WebP => "WebP",
            Self::Avif => "AVIF",
            Self::Heif => "HEIC",
            Self::JpegXl => "JPEG XL",
            Self::Svg => "SVG",
        }
    }
}

/// Extensions of the files that are shown as pictures (lower case).
const PICTURE_EXTENSIONS: [&str; 21] = [
    "png", "jpg", "jpeg", "jpe", "jfif", "gif", "webp", "bmp", "dib", "avif", "jxl", "heic",
    "heif", "hif", "svg", "svgz", "tif", "tiff", "ico", "cur", "avifs",
];

/// Camera raw files are TIFF files whose first picture is a small preview:
/// they are not shown as pictures.
const RAW_EXTENSIONS: [&str; 14] = [
    "3fr", "arw", "cr2", "dcr", "dng", "erf", "iiq", "kdc", "mef", "nef", "nrw", "pef", "sr2",
    "srw",
];

fn has_extension(name: &OsStr, known: &[&str]) -> bool {
    Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| known.iter().any(|one| extension.eq_ignore_ascii_case(one)))
}

/// Whether the file name is that of a picture.
#[must_use]
pub fn is_picture_name(name: &OsStr) -> bool {
    has_extension(name, &PICTURE_EXTENSIONS)
}

/// Whether the bytes are the start of a JPEG XL file: the bare codestream or
/// the container.
#[must_use]
pub fn is_jpeg_xl(header: &[u8]) -> bool {
    header.starts_with(&[0xFF, 0x0A]) || header.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n")
}

/// The format of the picture that starts with `header` (a few KiB are enough;
/// SVG may need more when a long comment comes first), or `None` when it is no
/// picture. The content decides; `name` is only a hint for SVG (see
/// [`svg::is_svg`]) and for raw files of cameras, which look like TIFF.
#[must_use]
pub fn recognise(header: &[u8], name: &OsStr) -> Option<PictureFormat> {
    let at = |offset: usize, magic: &[u8]| {
        header
            .get(offset..)
            .is_some_and(|rest| rest.starts_with(magic))
    };
    if at(0, b"\x89PNG\r\n\x1a\n") {
        Some(PictureFormat::Png)
    } else if at(0, b"\xff\xd8\xff") {
        Some(PictureFormat::Jpeg)
    } else if at(0, b"GIF87a") || at(0, b"GIF89a") {
        Some(PictureFormat::Gif)
    } else if at(0, b"RIFF") && at(8, b"WEBP") {
        Some(PictureFormat::WebP)
    } else if at(0, b"BM") {
        Some(PictureFormat::Bmp)
    } else if is_jpeg_xl(header) {
        Some(PictureFormat::JpegXl)
    } else if heif::is_brand(header) {
        Some(if heif::is_avif(header) {
            PictureFormat::Avif
        } else {
            PictureFormat::Heif
        })
    } else if (at(0, b"II*\0") || at(0, b"MM\0*"))
        && !at(8, b"CR")
        && !has_extension(name, &RAW_EXTENSIONS)
    {
        Some(PictureFormat::Tiff)
    } else if is_ico(header) {
        Some(PictureFormat::Ico)
    } else if svg::is_svg(header, name) {
        Some(PictureFormat::Svg)
    } else {
        None
    }
}

/// An icon or cursor file: the signature is mostly zeros, so its first entry is checked
/// too (the reserved byte, and image data that comes after the directory).
fn is_ico(header: &[u8]) -> bool {
    let word = |offset: usize| {
        header
            .get(offset..offset + 2)
            .map(|bytes| u32::from(u16::from_le_bytes([bytes[0], bytes[1]])))
    };
    let (Some(0), Some(1 | 2), Some(count)) = (word(0), word(2), word(4)) else {
        return false;
    };
    let (Some(low), Some(high)) = (word(18), word(20)) else {
        return false;
    };
    count > 0 && header.get(9) == Some(&0) && (low | (high << 16)) >= 6 + 16 * count
}

/// Why a picture could not be decoded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PictureError {
    #[error("{}", gettext("image load cancelled"))]
    Cancelled,
    #[error("{}", gettext("the image takes too long to decode"))]
    TimedOut,
    #[error("{}", gettext("the image file is larger than 64 MiB"))]
    FileTooLarge,
    // Translators: {width} and {height} are the size of an image in pixels.
    #[error("{}", gettext("the image is too large: {width} × {height} pixels").fill(&[("width", width), ("height", height)]))]
    TooLarge { width: u64, height: u64 },
    #[error("{}", gettext("not enough memory for the image"))]
    OutOfMemory,
    /// The reason is a message marked with `n_!`.
    #[error("{}", gettext(.0))]
    Unsupported(&'static str),
    #[error("{}", gettext("the image data is damaged"))]
    Damaged,
}

/// A decoded picture: rows from the top, four bytes per pixel (red, green,
/// blue, alpha), sRGB, colours **not** multiplied by alpha.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaPicture {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes.
    pub pixels: Vec<u8>,
}

/// Turns a picture as the Exif orientation says (1 to 8; other values change
/// nothing), after scaling it down to at most `max_edge` pixels on a side. For
/// pixels that lcmd did not decode itself.
pub fn adjust(
    picture: RgbaPicture,
    exif: u8,
    max_edge: Option<u32>,
) -> Result<RgbaPicture, PictureError> {
    let mut picture = match max_edge {
        Some(edge) => scale::fit(picture, edge)?,
        None => picture,
    };
    for &turn in scale::exif_turns(exif) {
        picture = scale::turn(&picture, turn)?;
    }
    Ok(picture)
}

impl RgbaPicture {
    /// The picture of `width * height * 4` bytes of pixels; refused when the
    /// size or the number of bytes is wrong.
    pub fn from_pixels(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, PictureError> {
        check_size(u64::from(width), u64::from(height))?;
        if u64::from(width) * u64::from(height) * 4 != pixels.len() as u64 {
            return Err(PictureError::Damaged);
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// A transparent black picture; the size is checked first.
    fn new(width: u32, height: u32) -> Result<Self, PictureError> {
        check_size(u64::from(width), u64::from(height))?;
        let bytes = usize::try_from(u64::from(width) * u64::from(height) * 4)
            .map_err(|_| PictureError::OutOfMemory)?;
        Ok(Self {
            width,
            height,
            pixels: zeroed(bytes)?,
        })
    }

    /// Bytes per row.
    #[must_use]
    pub fn stride(&self) -> usize {
        self.width as usize * 4
    }
}

/// `len` zero bytes, or an error where the memory is not there.
fn zeroed(len: usize) -> Result<Vec<u8>, PictureError> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| PictureError::OutOfMemory)?;
    bytes.resize(len, 0);
    Ok(bytes)
}

/// Pixel or channel number `index` of a row that packs them from the high bits
/// on, `bits` (1, 2, 4 or 8) for each. The row has to be long enough.
fn packed(row: &[u8], index: usize, bits: u16) -> u8 {
    let bits = usize::from(bits.min(8));
    let at = index * bits;
    let value = row[at / 8] >> (8 - bits - at % 8);
    if bits == 8 {
        value
    } else {
        value & ((1 << bits) - 1)
    }
}

fn check_size(width: u64, height: u64) -> Result<(), PictureError> {
    if width == 0 || height == 0 {
        return Err(PictureError::Damaged);
    }
    match width.checked_mul(height) {
        Some(pixels) if pixels <= MAX_PIXELS && i32::try_from(width.max(height)).is_ok() => Ok(()),
        _ => Err(PictureError::TooLarge { width, height }),
    }
}

/// What the decoders ask between their steps.
#[derive(Clone)]
struct Control {
    cancel: CancelToken,
    deadline: Instant,
}

impl Control {
    fn check(&self) -> Result<(), PictureError> {
        if self.cancel.is_cancelled() {
            Err(PictureError::Cancelled)
        } else if Instant::now() > self.deadline {
            Err(PictureError::TimedOut)
        } else {
            Ok(())
        }
    }
}

/// Held while a large picture is decoded: the thumbnail workers and the viewer
/// must not need the memory of several at the same time.
static LARGE: Mutex<()> = Mutex::new(());

/// Decodes a picture of a format that [`PictureFormat::is_decoded_here`]; of
/// an animation, the first frame. Turns and mirrorings that are part of the
/// format are applied (`irot` and `imir` of AVIF, the orientation of JPEG XL);
/// an Exif orientation is ignored (see [`decode_with_exif`]). With `max_edge`
/// the result is scaled down so that neither side is longer.
pub fn decode(
    bytes: &[u8],
    format: PictureFormat,
    max_edge: Option<u32>,
    cancel: &CancelToken,
) -> Result<RgbaPicture, PictureError> {
    decode_with_exif(bytes, format, max_edge, cancel, 1)
}

/// [`decode`], and turns the picture as the Exif orientation of the file says
/// (`exif`, 1 to 8), after it is scaled down. It does not count for a file that
/// says in its own format how it stands: AVIF with `irot` or `imir` (the HEIF
/// standard has the Exif orientation ignored then), and JPEG XL.
pub fn decode_with_exif(
    bytes: &[u8],
    format: PictureFormat,
    max_edge: Option<u32>,
    cancel: &CancelToken,
    exif: u8,
) -> Result<RgbaPicture, PictureError> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(PictureError::FileTooLarge);
    }
    let control = Control {
        cancel: cancel.clone(),
        deadline: Instant::now() + TIME_LIMIT,
    };
    control.check()?;
    let run = || {
        let decoded = match format {
            PictureFormat::WebP => webp::decode(bytes, &control)?,
            PictureFormat::JpegXl => jxl::decode(bytes, &control)?,
            PictureFormat::Bmp => bmp::decode(bytes, &control)?,
            PictureFormat::Ico => ico::decode(bytes, &control)?,
            #[cfg(avif_decoder)]
            PictureFormat::Avif => avif::decode(bytes, &control)?,
            _ => {
                return Err(PictureError::Unsupported(crate::n_!(
                    "this image format is not supported"
                )));
            }
        };
        control.check()?;
        let mut decoded = decoded;
        if !decoded.has_own_orientation {
            decoded.turns = scale::exif_turns(exif).to_vec();
        }
        decoded.finish(max_edge)
    };
    // Unit tests let a panic through, so that they see it.
    if cfg!(test) {
        return run();
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
        .unwrap_or(Err(PictureError::Damaged))
}

/// Waits for its turn when the picture is large.
fn turn(width: u64, height: u64) -> Option<std::sync::MutexGuard<'static, ()>> {
    (width.saturating_mul(height) > LARGE_PIXELS)
        .then(|| LARGE.lock().unwrap_or_else(PoisonError::into_inner))
}

/// What a decoder gives back: the pixels as they are stored, and how to turn
/// them, in this order.
struct Decoded {
    picture: RgbaPicture,
    turns: Vec<scale::Turn>,
    /// The format itself says how the picture stands, so that an Exif
    /// orientation does not count.
    has_own_orientation: bool,
    /// Kept until the picture is scaled.
    _large: Option<std::sync::MutexGuard<'static, ()>>,
}

impl Decoded {
    fn finish(self, max_edge: Option<u32>) -> Result<RgbaPicture, PictureError> {
        let mut picture = match max_edge {
            Some(edge) => scale::fit(self.picture, edge)?,
            None => self.picture,
        };
        for turn in self.turns {
            picture = scale::turn(&picture, turn)?;
        }
        Ok(picture)
    }
}
