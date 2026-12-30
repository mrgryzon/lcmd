//! PNG, for the pictures inside an icon file ([`super::ico`]). PNG files
//! themselves go to the loader of GTK.
//!
//! All colour types, depths and the interlacing of the standard are read; what
//! has more than 8 bits per channel is cut to 8. Gamma and colour profiles are
//! ignored.

use std::io::{self, Read};

use flate2::read::ZlibDecoder;

use super::{Control, PictureError, RgbaPicture, packed, zeroed};

pub(super) const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
/// Where the first chunk ends: length, name, 13 bytes and checksum.
const HEADER_END: usize = SIGNATURE.len() + 4 + 4 + 13 + 4;
/// How many rows go by between two looks at the clock.
const ROWS_PER_CHECK: usize = 16;

/// First column and row, and the steps from one to the next, of each pass over
/// an interlaced picture.
const PASSES: [[usize; 4]; 7] = [
    [0, 0, 8, 8],
    [4, 0, 8, 8],
    [0, 4, 4, 8],
    [2, 0, 4, 4],
    [0, 2, 2, 4],
    [1, 0, 2, 2],
    [0, 1, 1, 2],
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Colour {
    Grey,
    Rgb,
    Palette,
    GreyAlpha,
    Rgba,
}

/// The first chunk, checked.
pub(super) struct Header {
    pub width: u32,
    pub height: u32,
    /// Bits per channel: 1, 2, 4, 8 or 16.
    depth: u16,
    colour: Colour,
    interlaced: bool,
}

impl Header {
    /// Reads the header of the PNG file `file`, in the same time for any file.
    /// The size is not checked yet.
    pub fn read(file: &[u8]) -> Result<Self, PictureError> {
        // Only the bytes that this chunk has: an icon file may name the same
        // data many times, and a chunk is hashed as a whole.
        let file = file.get(..HEADER_END).ok_or(PictureError::Damaged)?;
        let mut chunks = Chunks::new(file)?;
        let Some((b"IHDR", data)) = chunks.next()? else {
            return Err(PictureError::Damaged);
        };
        let &[
            w0,
            w1,
            w2,
            w3,
            h0,
            h1,
            h2,
            h3,
            depth,
            colour,
            0,
            0,
            interlaced @ (0 | 1),
        ] = data
        else {
            return Err(PictureError::Damaged);
        };
        let colour = match (colour, depth) {
            (0, 1 | 2 | 4 | 8 | 16) => Colour::Grey,
            (2, 8 | 16) => Colour::Rgb,
            (3, 1 | 2 | 4 | 8) => Colour::Palette,
            (4, 8 | 16) => Colour::GreyAlpha,
            (6, 8 | 16) => Colour::Rgba,
            _ => return Err(PictureError::Damaged),
        };
        Ok(Self {
            width: u32::from_be_bytes([w0, w1, w2, w3]),
            height: u32::from_be_bytes([h0, h1, h2, h3]),
            depth: depth.into(),
            colour,
            interlaced: interlaced == 1,
        })
    }

    fn channels(&self) -> u16 {
        match self.colour {
            Colour::Grey | Colour::Palette => 1,
            Colour::GreyAlpha => 2,
            Colour::Rgb => 3,
            Colour::Rgba => 4,
        }
    }

    pub fn bits_per_pixel(&self) -> u16 {
        self.channels() * self.depth
    }

    /// Channel number `index` of a row, as it is stored.
    fn sample(&self, row: &[u8], index: usize) -> u16 {
        match self.depth {
            16 => u16::from_be_bytes([row[index * 2], row[index * 2 + 1]]),
            depth => packed(row, index, depth).into(),
        }
    }

    /// A stored channel as 8 bits.
    fn scaled(&self, sample: u16) -> u8 {
        let value = match self.depth {
            16 => sample >> 8,
            depth => sample * (255 / ((1 << depth) - 1)),
        };
        u8::try_from(value).unwrap_or(255)
    }

    fn pixel(&self, row: &[u8], x: usize, colours: &Colours<'_>) -> [u8; 4] {
        let first = x * usize::from(self.channels());
        let sample = |channel: usize| self.sample(row, first + channel);
        let channel = |channel: usize| self.scaled(sample(channel));
        // The one colour that is transparent.
        let opaque = |channels: usize| {
            let hidden = colours.transparent.len() >= channels * 2
                && (0..channels).all(|channel| {
                    let stored = &colours.transparent[channel * 2..];
                    u16::from_be_bytes([stored[0], stored[1]]) == sample(channel)
                });
            if hidden { 0 } else { 255 }
        };
        match self.colour {
            Colour::Grey => {
                let grey = channel(0);
                [grey, grey, grey, opaque(1)]
            }
            Colour::Rgb => [channel(0), channel(1), channel(2), opaque(3)],
            Colour::Palette => {
                let index = usize::from(sample(0));
                let colour = colours.palette.as_chunks::<3>().0.get(index);
                let [red, green, blue] = colour.copied().unwrap_or_default();
                let alpha = colours.transparent.get(index).copied().unwrap_or(255);
                [red, green, blue, alpha]
            }
            Colour::GreyAlpha => {
                let grey = channel(0);
                [grey, grey, grey, channel(1)]
            }
            Colour::Rgba => [channel(0), channel(1), channel(2), channel(3)],
        }
    }
}

/// The chunks in front of the picture data that say how it is shown.
#[derive(Default)]
struct Colours<'a> {
    palette: &'a [u8],
    transparent: &'a [u8],
}

/// The name and the content of a chunk.
type Chunk<'a> = (&'a [u8; 4], &'a [u8]);

/// The chunks of a file. Their checksums are verified.
struct Chunks<'a> {
    rest: &'a [u8],
}

impl<'a> Chunks<'a> {
    fn new(file: &'a [u8]) -> Result<Self, PictureError> {
        let rest = file.strip_prefix(&SIGNATURE).ok_or(PictureError::Damaged)?;
        Ok(Self { rest })
    }

    /// The next chunk, or `None` at the end of the file.
    fn next(&mut self) -> Result<Option<Chunk<'a>>, PictureError> {
        if self.rest.is_empty() {
            return Ok(None);
        }
        let chunk = || {
            let (length, rest) = self.rest.split_first_chunk::<4>()?;
            let length = usize::try_from(u32::from_be_bytes(*length)).ok()?;
            let (checked, rest) = rest.split_at_checked(length.checked_add(4)?)?;
            let (checksum, rest) = rest.split_first_chunk::<4>()?;
            let (kind, data) = checked.split_first_chunk::<4>()?;
            (crc32fast::hash(checked) == u32::from_be_bytes(*checksum))
                .then_some((kind, data, rest))
        };
        let (kind, data, rest) = chunk().ok_or(PictureError::Damaged)?;
        self.rest = rest;
        Ok(Some((kind, data)))
    }
}

/// The compressed picture: the contents of the `IDAT` chunks, which follow each
/// other.
struct PictureData<'a> {
    current: &'a [u8],
    chunks: Chunks<'a>,
}

impl Read for PictureData<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.current.is_empty() {
            match self.chunks.next() {
                Ok(Some((b"IDAT", data))) => self.current = data,
                Ok(_) => return Ok(0),
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        self.current.read(buffer)
    }
}

/// Undoes the filter of a row; `before` is the row above it, `step` how many
/// bytes a pixel has (at least 1).
fn unfilter(filter: u8, row: &mut [u8], before: &[u8], step: usize) -> Result<(), PictureError> {
    match filter {
        0 => {}
        1 => {
            for at in step..row.len() {
                row[at] = row[at].wrapping_add(row[at - step]);
            }
        }
        2 => {
            for (byte, above) in row.iter_mut().zip(before) {
                *byte = byte.wrapping_add(*above);
            }
        }
        3 | 4 => {
            for at in 0..row.len() {
                let (left, corner) = match at.checked_sub(step) {
                    Some(left) => (row[left], before[left]),
                    None => (0, 0),
                };
                let guess = if filter == 3 {
                    left.midpoint(before[at])
                } else {
                    paeth(left, before[at], corner)
                };
                row[at] = row[at].wrapping_add(guess);
            }
        }
        _ => return Err(PictureError::Damaged),
    }
    Ok(())
}

/// The neighbour that is closest to `left + above - corner`.
fn paeth(left: u8, above: u8, corner: u8) -> u8 {
    let [a, b, c] = [left, above, corner].map(i16::from);
    let (to_left, to_above, to_corner) = ((b - c).abs(), (a - c).abs(), (a + b - 2 * c).abs());
    if to_left <= to_above && to_left <= to_corner {
        left
    } else if to_above <= to_corner {
        above
    } else {
        corner
    }
}

/// Decodes the PNG file `file` with this header. The caller limits its sides:
/// two whole rows are kept, of up to 8 bytes per pixel.
pub(super) fn decode(
    header: &Header,
    file: &[u8],
    control: &Control,
) -> Result<RgbaPicture, PictureError> {
    let mut chunks = Chunks::new(file)?;
    let mut colours = Colours::default();
    let first = loop {
        match chunks.next()? {
            Some((b"PLTE", data)) => colours.palette = data,
            Some((b"tRNS", data)) => colours.transparent = data,
            Some((b"IDAT", data)) => break data,
            Some((b"IEND", _)) | None => return Err(PictureError::Damaged),
            Some(_) => {}
        }
    };
    if header.colour == Colour::Palette && colours.palette.is_empty() {
        return Err(PictureError::Damaged);
    }
    let mut data = ZlibDecoder::new(PictureData {
        current: first,
        chunks,
    });
    let mut picture = RgbaPicture::new(header.width, header.height)?;
    let (width, height) = (header.width as usize, header.height as usize);
    let stride = picture.stride();
    let bits = usize::from(header.bits_per_pixel());
    let passes: &[_] = if header.interlaced {
        &PASSES
    } else {
        &[[0, 0, 1, 1]]
    };
    for &[left, top, right, down] in passes {
        let columns = width.saturating_sub(left).div_ceil(right);
        if columns == 0 {
            continue;
        }
        let row_bytes = (columns * bits).div_ceil(8);
        let (mut before, mut row) = (zeroed(row_bytes)?, zeroed(row_bytes)?);
        for (index, y) in (top..height).step_by(down).enumerate() {
            if index.is_multiple_of(ROWS_PER_CHECK) {
                control.check()?;
            }
            let mut filter = [0];
            data.read_exact(&mut filter)
                .and_then(|()| data.read_exact(&mut row))
                .map_err(|_| PictureError::Damaged)?;
            unfilter(filter[0], &mut row, &before, (bits / 8).max(1))?;
            let to = &mut picture.pixels[y * stride..(y + 1) * stride];
            let to = to.as_chunks_mut::<4>().0.iter_mut();
            for (x, pixel) in to.skip(left).step_by(right).enumerate() {
                *pixel = header.pixel(&row, x, &colours);
            }
            std::mem::swap(&mut before, &mut row);
        }
    }
    Ok(picture)
}
