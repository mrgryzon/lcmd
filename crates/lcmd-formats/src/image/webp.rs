//! WebP, by the `image-webp` crate (safe Rust).

use std::io::{self, BufRead, Cursor, Read, Seek, SeekFrom};

use image_webp::{DecodingError, WebPDecoder};

use super::{Control, Decoded, PictureError, RgbaPicture, check_size, turn, zeroed};

/// The most one chunk of the file (metadata, a frame) may take in memory.
const MEMORY_LIMIT: usize = 512 << 20;
/// How many reads go by between two looks at the clock.
const READS_PER_CHECK: u32 = 256;

/// The file in memory, for a decoder that asks for it in small pieces: once
/// the picture is not wanted any more, reading fails and the decoder stops.
struct Source<'a> {
    bytes: Cursor<&'a [u8]>,
    control: &'a Control,
    reads: u32,
}

impl Source<'_> {
    fn check(&mut self) -> io::Result<()> {
        self.reads = self.reads.wrapping_add(1);
        if self.reads.is_multiple_of(READS_PER_CHECK) {
            self.control.check().map_err(io::Error::other)?;
        }
        Ok(())
    }
}

impl Read for Source<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        self.bytes.read(buffer)
    }
}

impl BufRead for Source<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.check()?;
        // In pieces, so that the checks go on inside one long chunk.
        let rest = self.bytes.fill_buf()?;
        Ok(&rest[..rest.len().min(4096)])
    }

    fn consume(&mut self, amount: usize) {
        self.bytes.consume(amount);
    }
}

impl Seek for Source<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.bytes.seek(position)
    }
}

pub(super) fn decode(bytes: &[u8], control: &Control) -> Result<Decoded, PictureError> {
    // The reason a decoder stopped is asked again rather than dug out of its error.
    let failed = |error: DecodingError| match control.check() {
        Err(stopped) => stopped,
        Ok(()) => match error {
            DecodingError::MemoryLimitExceeded => PictureError::OutOfMemory,
            _ => PictureError::Damaged,
        },
    };
    let source = Source {
        bytes: Cursor::new(bytes),
        control,
        reads: 0,
    };
    let mut decoder = WebPDecoder::new(source).map_err(failed)?;
    decoder.set_memory_limit(MEMORY_LIMIT);
    let (width, height) = decoder.dimensions();
    check_size(u64::from(width), u64::from(height))?;
    let large = turn(u64::from(width), u64::from(height));
    control.check()?;
    let picture = if decoder.has_alpha() {
        let mut picture = RgbaPicture::new(width, height)?;
        decoder.read_image(&mut picture.pixels).map_err(failed)?;
        picture
    } else {
        let size = decoder
            .output_buffer_size()
            .ok_or(PictureError::OutOfMemory)?;
        let mut colours = zeroed(size)?;
        decoder.read_image(&mut colours).map_err(failed)?;
        control.check()?;
        let mut picture = RgbaPicture::new(width, height)?;
        for (pixel, colour) in picture
            .pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(colours.as_chunks::<3>().0.iter())
        {
            pixel[..3].copy_from_slice(colour);
            pixel[3] = 255;
        }
        picture
    };
    Ok(Decoded {
        picture,
        turns: Vec::new(),
        has_own_orientation: false,
        _large: large,
    })
}
