//! BMP: the bitmaps of Windows and OS/2, and what the pictures of an icon file
//! that are not PNG have in common with them (see [`super::ico`]).
//!
//! Read are 1, 2, 4, 8, 16, 24 and 32 bits per pixel, bit fields, RLE4 and
//! RLE8, with every header from that of OS/2 1.x to version 5. A JPEG or PNG in
//! a bitmap header (meant for printers) and the compressions of OS/2 2.x are
//! left to the system. Colour spaces and profiles are ignored.

use super::{Control, Decoded, PictureError, RgbaPicture, check_size, packed, turn};

/// The header of a BMP file, in front of that of the bitmap.
const FILE_HEADER: usize = 14;
/// How many rows, or steps of RLE, go by between two looks at the clock.
const ROWS_PER_CHECK: usize = 64;
const STEPS_PER_CHECK: u32 = 1 << 16;

pub(super) fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let bytes = bytes.get(at..)?.first_chunk()?;
    Some(u16::from_le_bytes(*bytes))
}

pub(super) fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..)?.first_chunk()?;
    Some(u32::from_le_bytes(*bytes))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compression {
    None,
    Rle,
}

/// The header of a bitmap, checked.
#[derive(Debug)]
pub(super) struct Header {
    pub width: u32,
    pub height: u32,
    /// 1, 2, 4, 8, 16, 24 or 32.
    pub bits: u16,
    top_down: bool,
    compression: Compression,
    /// Where red, green, blue and alpha are in a pixel of 16 or 32 bits; 0 for
    /// one that is not there.
    masks: [u32; 4],
    /// The colours of up to 8 bits per pixel: where they start, how many the
    /// file declares, and how many bytes each has.
    palette_at: usize,
    palette_len: usize,
    palette_entry: usize,
}

/// The pixels of a bitmap.
pub(super) struct Bitmap {
    pub picture: RgbaPicture,
    /// Some pixel is not transparent by an alpha channel of the bitmap.
    pub has_alpha: bool,
}

impl Header {
    /// Reads the header that `dib` starts with. The size of the picture is not
    /// checked yet.
    pub fn read(dib: &[u8]) -> Result<Self, PictureError> {
        const UNSUPPORTED: PictureError =
            PictureError::Unsupported(crate::n_!("this image format is not supported"));
        let size = u32_at(dib, 0).ok_or(PictureError::Damaged)?;
        let size = usize::try_from(size).map_err(|_| PictureError::Damaged)?;
        let header = dib.get(..size).ok_or(PictureError::Damaged)?;
        // OS/2 2.x leaves out fields at the end; they count as 0.
        let word = |at| u16_at(header, at).unwrap_or(0);
        let long = |at| u32_at(header, at).unwrap_or(0);
        let core = size == 12;
        let os2 = size < 40 || size == 64;
        let (width, height, bits) = match size {
            12 => (word(4).into(), word(6).into(), word(10)),
            16..=124 => (long(4), long(8), word(14)),
            0..=15 => return Err(PictureError::Damaged),
            _ => return Err(UNSUPPORTED),
        };
        // Both are signed there; a negative height means rows from the top.
        let top_down = !core && height > i32::MAX.unsigned_abs();
        let height = if top_down {
            height.wrapping_neg()
        } else {
            height
        };
        if width == 0 || height == 0 || (!core && i32::try_from(width).is_err()) {
            return Err(PictureError::Damaged);
        }
        let (compression, fields, alpha_field) = match long(16) {
            0 => (Compression::None, false, false),
            1 if bits == 8 => (Compression::Rle, false, false),
            2 if bits == 4 => (Compression::Rle, false, false),
            3 if !os2 && matches!(bits, 16 | 32) => (Compression::None, true, false),
            6 if !os2 && matches!(bits, 16 | 32) => (Compression::None, true, true),
            1..=3 if !os2 => return Err(PictureError::Damaged),
            _ => return Err(UNSUPPORTED),
        };
        if !matches!(bits, 1 | 2 | 4 | 8 | 16 | 24 | 32) {
            return Err(PictureError::Damaged);
        }
        // The bit fields are a part of the longer headers and follow the one of
        // 40 bytes: at the same place.
        let field = |index: usize| u32_at(dib, 40 + 4 * index).ok_or(PictureError::Damaged);
        let own_alpha = !os2 && size >= 56;
        let masks = if fields {
            let alpha = if own_alpha || alpha_field {
                field(3)?
            } else {
                0
            };
            [field(0)?, field(1)?, field(2)?, alpha]
        } else if bits == 16 {
            [0x7C00, 0x03E0, 0x001F, 0]
        } else {
            // Without bit fields the fourth byte has no meaning, unless the
            // header says it is alpha.
            let alpha = if own_alpha && bits == 32 && field(3)? == 0xFF00_0000 {
                0xFF00_0000
            } else {
                0
            };
            [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, alpha]
        };
        let following = match (fields && size < 52, alpha_field) {
            (false, _) => 0,
            (true, false) => 12,
            (true, true) => 16,
        };
        let palette_len = match (bits, long(32)) {
            (16.., _) => 0,
            // The field is not in the header of OS/2 1.x and may be 0.
            (_, 0) => 1 << bits,
            (_, used) => usize::try_from(used).map_err(|_| PictureError::Damaged)?,
        };
        Ok(Self {
            width,
            height,
            bits,
            top_down,
            compression,
            masks,
            palette_at: size + following,
            palette_len,
            palette_entry: if core { 3 } else { 4 },
        })
    }

    /// Whether the rows are stored without compression.
    pub fn is_plain(&self) -> bool {
        self.compression == Compression::None
    }

    /// Takes what is left of a pixel of 32 bits as alpha, as icons have it.
    pub fn assume_alpha(&mut self) {
        let [red, green, blue, alpha] = self.masks;
        if self.bits == 32 && alpha == 0 {
            self.masks[3] = !(red | green | blue);
        }
    }

    /// Where the pixels start when nothing else says so: after the palette.
    pub fn pixels_at(&self) -> usize {
        self.palette_len
            .saturating_mul(self.palette_entry)
            .saturating_add(self.palette_at)
    }

    /// Bytes from one row to the next with `bits` per pixel: whole groups of four.
    pub fn stride(&self, bits: u16) -> u64 {
        (u64::from(self.width) * u64::from(bits)).div_ceil(32) * 4
    }

    /// The row of the picture, from the top, that is stored as number `row`.
    pub fn row(&self, row: usize) -> usize {
        if self.top_down {
            row
        } else {
            self.height as usize - 1 - row
        }
    }

    /// Red, green, blue and alpha of each index; black for one that has no
    /// colour.
    fn palette(&self, dib: &[u8], pixels_at: usize) -> [[u8; 4]; 256] {
        let mut palette = [[0, 0, 0, 255]; 256];
        let end = self.pixels_at().min(pixels_at).min(dib.len());
        let stored = dib.get(self.palette_at..end).unwrap_or_default();
        let colours = stored.chunks_exact(self.palette_entry);
        for (colour, stored) in palette.iter_mut().zip(colours) {
            *colour = [stored[2], stored[1], stored[0], 255];
        }
        palette
    }

    /// Decodes the pixels that start at `pixels_at` in `dib`.
    pub fn decode(
        &self,
        dib: &[u8],
        pixels_at: usize,
        control: &Control,
    ) -> Result<Bitmap, PictureError> {
        check_size(u64::from(self.width), u64::from(self.height))?;
        let data = dib.get(pixels_at..).ok_or(PictureError::Damaged)?;
        let palette = self.palette(dib, pixels_at);
        if self.compression == Compression::Rle {
            return Ok(Bitmap {
                picture: self.unpack(data, &palette, control)?,
                has_alpha: false,
            });
        }
        // All rows have to be there before the memory for them is taken; only
        // the padding of the last one may be missing.
        let stride = self.stride(self.bits);
        let row_bytes = (u64::from(self.width) * u64::from(self.bits)).div_ceil(8);
        let needed = stride * u64::from(self.height - 1) + row_bytes;
        if (data.len() as u64) < needed {
            return Err(PictureError::Damaged);
        }
        let stride = usize::try_from(stride).map_err(|_| PictureError::Damaged)?;
        let mut picture = RgbaPicture::new(self.width, self.height)?;
        let mut channels = self.masks.map(Channel::new);
        if self.masks[3] == 0 {
            channels[3].values = [255; 256];
        }
        let mut alpha = 0;
        let to_stride = picture.stride();
        for (index, row) in data.chunks(stride).take(self.height as usize).enumerate() {
            if index.is_multiple_of(ROWS_PER_CHECK) {
                control.check()?;
            }
            let start = self.row(index) * to_stride;
            let pixels = picture.pixels[start..start + to_stride]
                .as_chunks_mut::<4>()
                .0
                .iter_mut();
            match self.bits {
                16 => {
                    for (pixel, stored) in pixels.zip(row.as_chunks::<2>().0) {
                        let value = u32::from(u16::from_le_bytes(*stored));
                        *pixel = channels.each_ref().map(|channel| channel.of(value));
                        alpha |= pixel[3];
                    }
                }
                24 => {
                    for (pixel, [blue, green, red]) in pixels.zip(row.as_chunks::<3>().0) {
                        *pixel = [*red, *green, *blue, 255];
                    }
                }
                32 => {
                    for (pixel, stored) in pixels.zip(row.as_chunks::<4>().0) {
                        let value = u32::from_le_bytes(*stored);
                        *pixel = channels.each_ref().map(|channel| channel.of(value));
                        alpha |= pixel[3];
                    }
                }
                bits => {
                    for (x, pixel) in pixels.enumerate() {
                        *pixel = palette[usize::from(packed(row, x, bits))];
                    }
                }
            }
        }
        let mut has_alpha = matches!(self.bits, 16 | 32) && self.masks[3] != 0;
        // Many programs declare an alpha channel and leave it empty.
        if has_alpha && alpha == 0 {
            has_alpha = false;
            for pixel in picture.pixels.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
        Ok(Bitmap { picture, has_alpha })
    }

    /// Unpacks RLE4 or RLE8. Pixels that the data skips stay transparent, those
    /// beyond the end of a row are left out.
    fn unpack(
        &self,
        data: &[u8],
        palette: &[[u8; 4]; 256],
        control: &Control,
    ) -> Result<RgbaPicture, PictureError> {
        let mut picture = RgbaPicture::new(self.width, self.height)?;
        let (width, height) = (self.width as usize, self.height as usize);
        let stride = picture.stride();
        let mut put = |x: usize, y: usize, count: usize, values: &[u8]| {
            let start = self.row(y) * stride;
            let row = picture.pixels[start..start + stride].as_chunks_mut::<4>().0;
            for (index, pixel) in row.iter_mut().skip(x).take(count).enumerate() {
                // A run repeats its one byte.
                let value = if values.len() == 1 && self.bits == 8 {
                    values[0]
                } else if values.len() == 1 {
                    packed(values, index % 2, self.bits)
                } else {
                    packed(values, index, self.bits)
                };
                *pixel = palette[usize::from(value)];
            }
        };
        let (mut x, mut y, mut at) = (0_usize, 0_usize, 0_usize);
        let mut steps = 0_u32;
        let pair = |at: usize| data.get(at..).and_then(|rest| rest.first_chunk::<2>());
        while y < height {
            steps = steps.wrapping_add(1);
            if steps.is_multiple_of(STEPS_PER_CHECK) {
                control.check()?;
            }
            let Some(&[count, value]) = pair(at) else {
                // Only the mark at the end may be missing.
                if y == height - 1 && x >= width {
                    break;
                }
                return Err(PictureError::Damaged);
            };
            at += 2;
            match (count, value) {
                (0, 0) => (x, y) = (0, y + 1),
                (0, 1) => break,
                (0, 2) => {
                    let &[right, up] = pair(at).ok_or(PictureError::Damaged)?;
                    at += 2;
                    x = (x + usize::from(right)).min(width);
                    y += usize::from(up);
                }
                (0, count) => {
                    let count = usize::from(count);
                    let bytes = (count * usize::from(self.bits)).div_ceil(8);
                    let values = data.get(at..at + bytes).ok_or(PictureError::Damaged)?;
                    put(x, y, count, values);
                    at += bytes.next_multiple_of(2);
                    x = (x + count).min(width);
                }
                (count, value) => {
                    put(x, y, count.into(), &[value]);
                    x = (x + usize::from(count)).min(width);
                }
            }
        }
        Ok(picture)
    }
}

/// How one channel is taken out of a pixel with bit fields.
struct Channel {
    mask: u32,
    shift: u32,
    /// The channel for each value of the field (its upper 8 bits when it has more).
    values: [u8; 256],
}

impl Channel {
    fn new(mask: u32) -> Self {
        let length = 32 - mask.leading_zeros();
        let shift = if mask == 0 {
            0
        } else {
            mask.trailing_zeros().max(length.saturating_sub(8))
        };
        let most = (mask >> shift).max(1);
        let mut values = [0; 256];
        for (value, channel) in (0_u32..).zip(&mut values) {
            *channel = u8::try_from((value * 255 + most / 2) / most).unwrap_or(255);
        }
        Self {
            mask,
            shift,
            values,
        }
    }

    fn of(&self, pixel: u32) -> u8 {
        // At most 255: the shift leaves 8 bits.
        self.values[((pixel & self.mask) >> self.shift) as usize & 0xFF]
    }
}

pub(super) fn decode(bytes: &[u8], control: &Control) -> Result<Decoded, PictureError> {
    let dib = bytes.get(FILE_HEADER..).ok_or(PictureError::Damaged)?;
    let header = Header::read(dib)?;
    let declared = u32_at(bytes, 10)
        .and_then(|at| usize::try_from(at).ok())
        .ok_or(PictureError::Damaged)?;
    // Some programs leave the field empty.
    let pixels_at = match declared.checked_sub(FILE_HEADER) {
        Some(at) if at >= header.palette_at => at,
        _ => header.pixels_at(),
    };
    let large = turn(u64::from(header.width), u64::from(header.height));
    control.check()?;
    let bitmap = header.decode(dib, pixels_at, control)?;
    Ok(Decoded {
        picture: bitmap.picture,
        turns: Vec::new(),
        has_own_orientation: false,
        _large: large,
    })
}
