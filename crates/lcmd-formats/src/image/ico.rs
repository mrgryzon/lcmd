//! ICO and CUR: the icons and cursors of Windows. A file holds the same picture
//! in several sizes and depths, each a bitmap without its file header
//! ([`super::bmp`]), followed by a mask, or a PNG file. The largest is shown,
//! and of two of one size the one with more colours.

use super::bmp::{self, u16_at, u32_at};
use super::{Control, Decoded, PictureError, RgbaPicture, packed, png, turn};

/// Icons have at most 256 pixels on a side, those of some programs 1024. The
/// limit keeps the rows of the PNG decoder short.
const MAX_SIDE: u32 = 8192;
/// How many entries of the directory go by between two looks at the clock.
const ENTRIES_PER_CHECK: usize = 256;

/// A picture of the file: its header and where it is.
enum Header {
    Bitmap(bmp::Header),
    Png(png::Header),
}

struct Entry<'a> {
    header: Header,
    data: &'a [u8],
}

impl<'a> Entry<'a> {
    /// The picture of an entry of the directory; `None` when its header cannot
    /// be read. The size and depth in the directory are often wrong, and those
    /// of a cursor are not there.
    ///
    /// A file has up to 65 535 entries, which may all name the same data: this
    /// takes the same time whatever they name.
    fn read(file: &'a [u8], entry: &[u8; 16]) -> Option<Self> {
        let length = usize::try_from(u32_at(entry, 8)?).ok()?;
        let offset = usize::try_from(u32_at(entry, 12)?).ok()?;
        let data = file.get(offset..)?;
        let data = &data[..length.min(data.len())];
        let header = if data.starts_with(&png::SIGNATURE) {
            Header::Png(png::Header::read(data).ok()?)
        } else {
            let mut header = bmp::Header::read(data).ok()?;
            // The rows of the picture and of the mask.
            header.height /= 2;
            header.assume_alpha();
            Header::Bitmap(header)
        };
        let entry = Self { header, data };
        let (width, height) = entry.size();
        (width > 0 && height > 0).then_some(entry)
    }

    fn size(&self) -> (u32, u32) {
        match &self.header {
            Header::Bitmap(header) => (header.width, header.height),
            Header::Png(header) => (header.width, header.height),
        }
    }

    /// What the best picture has most of: pixels, then bits for each.
    fn rank(&self) -> (u64, u16) {
        let (width, height) = self.size();
        let bits = match &self.header {
            Header::Bitmap(header) => header.bits,
            Header::Png(header) => header.bits_per_pixel(),
        };
        (u64::from(width) * u64::from(height), bits)
    }

    fn decode(&self, control: &Control) -> Result<RgbaPicture, PictureError> {
        match &self.header {
            Header::Bitmap(header) => decode_bitmap(header, self.data, control),
            Header::Png(header) => png::decode(header, self.data, control),
        }
    }
}

pub(super) fn decode(bytes: &[u8], control: &Control) -> Result<Decoded, PictureError> {
    let count = u16_at(bytes, 4).ok_or(PictureError::Damaged)?;
    let directory = bytes.get(6..).ok_or(PictureError::Damaged)?;
    let mut best: Option<Entry<'_>> = None;
    let entries = directory.as_chunks::<16>().0.iter().take(count.into());
    for (index, entry) in entries.enumerate() {
        if index.is_multiple_of(ENTRIES_PER_CHECK) {
            control.check()?;
        }
        if let Some(entry) = Entry::read(bytes, entry)
            && best.as_ref().is_none_or(|best| entry.rank() > best.rank())
        {
            best = Some(entry);
        }
    }
    let best = best.ok_or(PictureError::Damaged)?;
    let (width, height) = best.size();
    let (wide, high) = (u64::from(width), u64::from(height));
    if width.max(height) > MAX_SIDE {
        return Err(PictureError::TooLarge {
            width: wide,
            height: high,
        });
    }
    let large = turn(wide, high);
    control.check()?;
    Ok(Decoded {
        picture: best.decode(control)?,
        turns: Vec::new(),
        has_own_orientation: false,
        _large: large,
    })
}

/// A bitmap and its mask, whose set bits are transparent. A bitmap with alpha
/// needs none.
fn decode_bitmap(
    header: &bmp::Header,
    data: &[u8],
    control: &Control,
) -> Result<RgbaPicture, PictureError> {
    if !header.is_plain() {
        // Icons are never compressed: where would the mask be?
        return Err(PictureError::Damaged);
    }
    let pixels_at = header.pixels_at();
    let bitmap = header.decode(data, pixels_at, control)?;
    let mut picture = bitmap.picture;
    if bitmap.has_alpha {
        return Ok(picture);
    }
    // Both fit: the pixels are in `data`, but for the end of the last row.
    let pixel_bytes = header.stride(header.bits) * u64::from(header.height);
    let mask = usize::try_from(pixel_bytes)
        .ok()
        .and_then(|bytes| data.get(pixels_at.checked_add(bytes)?..))
        .unwrap_or_default();
    let mask_stride = usize::try_from(header.stride(1)).map_err(|_| PictureError::Damaged)?;
    let stride = picture.stride();
    // A mask that is not there, or cut short, hides nothing.
    let rows = mask.chunks_exact(mask_stride);
    for (index, row) in rows.take(header.height as usize).enumerate() {
        let start = header.row(index) * stride;
        let pixels = &mut picture.pixels[start..start + stride];
        for (x, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if packed(row, x, 1) == 1 {
                pixel[3] = 0;
            }
        }
    }
    Ok(picture)
}
